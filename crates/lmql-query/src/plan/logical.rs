//! Logical query plan

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use std::collections::HashMap;

use crate::ast::{
    AggregateExpr, BinaryExpr, BinaryOp, CallExpr, Expr, FieldRef, LetBinding, LetBindingValue,
    Literal, LiteralKind, Projection, Query, SortKey, SourceKind, SpanPattern, Stage,
    StructuralPattern, UnaryExpr, WindowType,
};

/// A logical query plan
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LogicalPlan {
    /// Root node of the plan
    pub root: PlanNode,
}

impl LogicalPlan {
    pub fn new(root: PlanNode) -> Self {
        Self { root }
    }

    /// Generate an EXPLAIN representation
    pub fn explain(&self) -> String {
        let mut output = String::new();
        self.explain_node(&self.root, 0, &mut output);
        output
    }

    fn explain_node(&self, node: &PlanNode, indent: usize, output: &mut String) {
        let prefix = "  ".repeat(indent);

        match node {
            PlanNode::SpanScan { project, time_range } => {
                output.push_str(&format!("{}SpanScan", prefix));
                if let Some(p) = project {
                    output.push_str(&format!(" project={}", p));
                }
                if let Some(tr) = time_range {
                    output.push_str(&format!(" time_range=[{}, {}]", tr.start, tr.end));
                }
                output.push('\n');
            }
            PlanNode::TraceScan { project, time_range } => {
                output.push_str(&format!("{}TraceScan", prefix));
                if let Some(p) = project {
                    output.push_str(&format!(" project={}", p));
                }
                if let Some(tr) = time_range {
                    output.push_str(&format!(" time_range=[{}, {}]", tr.start, tr.end));
                }
                output.push('\n');
            }
            PlanNode::Filter { input, predicate } => {
                output.push_str(&format!("{}Filter predicate={:?}\n", prefix, predicate));
                self.explain_node(input, indent + 1, output);
            }
            PlanNode::Project { input, projections } => {
                let names: Vec<_> = projections.iter().map(|p| p.output_name()).collect();
                output.push_str(&format!("{}Project columns=[{}]\n", prefix, names.join(", ")));
                self.explain_node(input, indent + 1, output);
            }
            PlanNode::Limit { input, count } => {
                output.push_str(&format!("{}Limit count={}\n", prefix, count));
                self.explain_node(input, indent + 1, output);
            }
            PlanNode::Sort { input, keys } => {
                let key_strs: Vec<_> = keys
                    .iter()
                    .map(|k| format!("{:?} {:?}", k.expr, k.order))
                    .collect();
                output.push_str(&format!("{}Sort keys=[{}]\n", prefix, key_strs.join(", ")));
                self.explain_node(input, indent + 1, output);
            }
            PlanNode::Aggregate {
                input,
                group_by,
                aggregates,
            } => {
                let agg_strs: Vec<_> = aggregates.iter().map(|(alias, _)| alias.clone()).collect();
                output.push_str(&format!("{}Aggregate", prefix));
                if !group_by.is_empty() {
                    output.push_str(&format!(" group_by=[{}]", group_by.len()));
                }
                output.push_str(&format!(" aggregates=[{}]\n", agg_strs.join(", ")));
                self.explain_node(input, indent + 1, output);
            }
            PlanNode::ToTraces { input } => {
                output.push_str(&format!("{}ToTraces\n", prefix));
                self.explain_node(input, indent + 1, output);
            }
            PlanNode::Distinct { input } => {
                output.push_str(&format!("{}Distinct\n", prefix));
                self.explain_node(input, indent + 1, output);
            }
            PlanNode::HavingFilter { input, predicate } => {
                output.push_str(&format!("{}HavingFilter predicate={:?}\n", prefix, predicate));
                self.explain_node(input, indent + 1, output);
            }
            PlanNode::PatternMatch { input, pattern } => {
                output.push_str(&format!("{}PatternMatch pattern={:?}\n", prefix, pattern));
                self.explain_node(input, indent + 1, output);
            }
            PlanNode::Window {
                input,
                window_type,
                duration,
                slide,
                time_field,
            } => {
                output.push_str(&format!(
                    "{}Window type={} duration={}ns",
                    prefix, window_type, duration
                ));
                if let Some(s) = slide {
                    output.push_str(&format!(" slide={}ns", s));
                }
                output.push_str(&format!(" on={}\n", time_field));
                self.explain_node(input, indent + 1, output);
            }
        }
    }
}

/// A node in the logical plan tree
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum PlanNode {
    /// Scan spans from storage
    SpanScan {
        project: Option<String>,
        time_range: Option<TimeRange>,
    },
    /// Scan traces from storage
    TraceScan {
        project: Option<String>,
        time_range: Option<TimeRange>,
    },
    /// Filter rows by predicate
    Filter {
        input: Box<PlanNode>,
        predicate: Expr,
    },
    /// Project specific columns
    Project {
        input: Box<PlanNode>,
        projections: Vec<Projection>,
    },
    /// Limit output rows
    Limit {
        input: Box<PlanNode>,
        count: u64,
    },
    /// Sort by keys
    Sort {
        input: Box<PlanNode>,
        keys: Vec<SortKey>,
    },
    /// Aggregate with optional grouping
    Aggregate {
        input: Box<PlanNode>,
        /// Group by expressions
        group_by: Vec<Expr>,
        /// Aggregate expressions with aliases (alias, aggregate_expr)
        aggregates: Vec<(String, AggregateExpr)>,
    },
    /// Convert span stream to trace stream
    ToTraces {
        input: Box<PlanNode>,
    },
    /// Remove duplicate rows
    Distinct {
        input: Box<PlanNode>,
    },
    /// Filter aggregated rows (HAVING clause)
    HavingFilter {
        input: Box<PlanNode>,
        predicate: Expr,
    },
    /// Pattern match on traces
    PatternMatch {
        input: Box<PlanNode>,
        pattern: StructuralPattern,
    },
    /// Windowed aggregation for streaming
    Window {
        input: Box<PlanNode>,
        window_type: WindowType,
        duration: i64,
        slide: Option<i64>,
        time_field: FieldRef,
    },
}

/// Time range for scans
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TimeRange {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

impl TimeRange {
    pub fn new(start: DateTime<Utc>, end: DateTime<Utc>) -> Self {
        Self { start, end }
    }

    /// Create a range from a start time to far future
    pub fn from_start(start: DateTime<Utc>) -> Self {
        Self {
            start,
            end: DateTime::<Utc>::MAX_UTC,
        }
    }

    /// Create a range from far past to an end time
    pub fn until_end(end: DateTime<Utc>) -> Self {
        Self {
            start: DateTime::<Utc>::MIN_UTC,
            end,
        }
    }

    /// Merge two time ranges, taking the intersection (tightest bounds)
    pub fn merge(a: Option<TimeRange>, b: Option<TimeRange>) -> Option<TimeRange> {
        match (a, b) {
            (None, None) => None,
            (Some(r), None) | (None, Some(r)) => Some(r),
            (Some(a), Some(b)) => {
                // Take the intersection
                let start = a.start.max(b.start);
                let end = a.end.min(b.end);
                if start <= end {
                    Some(TimeRange { start, end })
                } else {
                    // Invalid range (start > end), return None
                    None
                }
            }
        }
    }
}

/// Context for let bindings during planning
pub struct LetBindingContext {
    /// Span patterns by name
    pub span_patterns: HashMap<String, SpanPattern>,
    /// Expressions by name
    pub expressions: HashMap<String, Expr>,
}

impl LetBindingContext {
    /// Create a new context from let bindings
    pub fn from_bindings(bindings: &[LetBinding]) -> Self {
        let mut span_patterns = HashMap::new();
        let mut expressions = HashMap::new();

        for binding in bindings {
            match &binding.value {
                LetBindingValue::SpanPattern(pattern) => {
                    span_patterns.insert(binding.name.clone(), pattern.clone());
                }
                LetBindingValue::Expression(expr) => {
                    expressions.insert(binding.name.clone(), expr.clone());
                }
            }
        }

        Self {
            span_patterns,
            expressions,
        }
    }

    /// Get a span pattern by name
    pub fn get_span_pattern(&self, name: &str) -> Option<&SpanPattern> {
        self.span_patterns.get(name)
    }
}

/// Query planner - translates AST to logical plan
pub struct Planner;

impl Planner {
    /// Plan a query
    pub fn plan(query: &Query) -> LogicalPlan {
        // Build let binding context
        let ctx = LetBindingContext::from_bindings(&query.let_bindings);

        // Extract time range from WHERE predicates
        let time_range = Self::extract_time_range_from_stages(&query.stages);

        // Start with a scan node
        let mut root = match query.source.kind {
            SourceKind::Spans => PlanNode::SpanScan {
                project: query.source.project.clone(),
                time_range,
            },
            SourceKind::Traces => PlanNode::TraceScan {
                project: query.source.project.clone(),
                time_range,
            },
        };

        // Build up the plan tree from stages
        for stage in &query.stages {
            root = Self::plan_stage(root, stage, &ctx);
        }

        // Apply optimizations
        let optimized = Self::optimize(root);

        LogicalPlan::new(optimized)
    }

    /// Apply optimizations to the plan tree
    fn optimize(plan: PlanNode) -> PlanNode {
        let plan = Self::push_filters_down(plan);
        Self::combine_consecutive_filters(plan)
    }

    /// Push filters down through operators where safe
    fn push_filters_down(plan: PlanNode) -> PlanNode {
        match plan {
            // Filter -> Sort: push filter below sort
            PlanNode::Filter { input, predicate } => {
                let optimized_input = Self::push_filters_down(*input);
                match optimized_input {
                    // Filter above Sort: push filter below sort
                    PlanNode::Sort { input: sort_input, keys } => {
                        PlanNode::Sort {
                            input: Box::new(PlanNode::Filter {
                                input: sort_input,
                                predicate,
                            }),
                            keys,
                        }
                    }
                    // Filter above Limit: push filter below limit
                    PlanNode::Limit { input: limit_input, count } => {
                        PlanNode::Limit {
                            input: Box::new(PlanNode::Filter {
                                input: limit_input,
                                predicate,
                            }),
                            count,
                        }
                    }
                    // Filter above Project: push down if predicate doesn't use projected aliases
                    PlanNode::Project { input: proj_input, projections } => {
                        if Self::can_push_filter_below_project(&predicate, &projections) {
                            PlanNode::Project {
                                input: Box::new(PlanNode::Filter {
                                    input: proj_input,
                                    predicate,
                                }),
                                projections,
                            }
                        } else {
                            PlanNode::Filter {
                                input: Box::new(PlanNode::Project {
                                    input: proj_input,
                                    projections,
                                }),
                                predicate,
                            }
                        }
                    }
                    other => PlanNode::Filter {
                        input: Box::new(other),
                        predicate,
                    },
                }
            }
            // Recursively optimize children for non-Filter nodes
            PlanNode::Sort { input, keys } => PlanNode::Sort {
                input: Box::new(Self::push_filters_down(*input)),
                keys,
            },
            PlanNode::Limit { input, count } => PlanNode::Limit {
                input: Box::new(Self::push_filters_down(*input)),
                count,
            },
            PlanNode::Project { input, projections } => PlanNode::Project {
                input: Box::new(Self::push_filters_down(*input)),
                projections,
            },
            PlanNode::Distinct { input } => PlanNode::Distinct {
                input: Box::new(Self::push_filters_down(*input)),
            },
            PlanNode::Aggregate { input, group_by, aggregates } => PlanNode::Aggregate {
                input: Box::new(Self::push_filters_down(*input)),
                group_by,
                aggregates,
            },
            PlanNode::ToTraces { input } => PlanNode::ToTraces {
                input: Box::new(Self::push_filters_down(*input)),
            },
            PlanNode::HavingFilter { input, predicate } => PlanNode::HavingFilter {
                input: Box::new(Self::push_filters_down(*input)),
                predicate,
            },
            PlanNode::PatternMatch { input, pattern } => PlanNode::PatternMatch {
                input: Box::new(Self::push_filters_down(*input)),
                pattern,
            },
            PlanNode::Window { input, window_type, duration, slide, time_field } => PlanNode::Window {
                input: Box::new(Self::push_filters_down(*input)),
                window_type,
                duration,
                slide,
                time_field,
            },
            // Leaf nodes (scans) remain unchanged
            other => other,
        }
    }

    /// Check if a filter predicate can be pushed below a projection
    fn can_push_filter_below_project(predicate: &Expr, projections: &[Projection]) -> bool {
        // Get all field references in the predicate
        let predicate_fields = Self::collect_field_refs(predicate);

        // Get all aliases created by the projection
        let projection_aliases: std::collections::HashSet<String> = projections
            .iter()
            .filter_map(|p| p.alias.clone())
            .collect();

        // Can push down if predicate doesn't reference any projected aliases
        !predicate_fields.iter().any(|f| {
            // Check if the first part of the field ref matches a projection alias
            f.parts.first().map(|first| projection_aliases.contains(first)).unwrap_or(false)
        })
    }

    /// Collect all field references from an expression
    fn collect_field_refs(expr: &Expr) -> Vec<&FieldRef> {
        let mut refs = Vec::new();
        Self::collect_field_refs_recursive(expr, &mut refs);
        refs
    }

    fn collect_field_refs_recursive<'a>(expr: &'a Expr, refs: &mut Vec<&'a FieldRef>) {
        match expr {
            Expr::FieldRef(field) => refs.push(field),
            Expr::Binary(bin) => {
                Self::collect_field_refs_recursive(&bin.left, refs);
                Self::collect_field_refs_recursive(&bin.right, refs);
            }
            Expr::Unary(un) => {
                Self::collect_field_refs_recursive(&un.operand, refs);
            }
            Expr::Call(call) => {
                for arg in &call.args {
                    Self::collect_field_refs_recursive(arg, refs);
                }
            }
            Expr::In(in_expr) => {
                Self::collect_field_refs_recursive(&in_expr.expr, refs);
                for val in &in_expr.values {
                    Self::collect_field_refs_recursive(val, refs);
                }
            }
            Expr::IsNull(is_null) => {
                Self::collect_field_refs_recursive(&is_null.expr, refs);
            }
            Expr::Between(between) => {
                Self::collect_field_refs_recursive(&between.expr, refs);
                Self::collect_field_refs_recursive(&between.low, refs);
                Self::collect_field_refs_recursive(&between.high, refs);
            }
            Expr::Case(case) => {
                for (cond, result) in &case.branches {
                    Self::collect_field_refs_recursive(cond, refs);
                    Self::collect_field_refs_recursive(result, refs);
                }
                if let Some(else_branch) = &case.else_branch {
                    Self::collect_field_refs_recursive(else_branch, refs);
                }
            }
            Expr::Exists(_) | Expr::Literal(_) => {}
        }
    }

    /// Combine consecutive Filter nodes into one
    fn combine_consecutive_filters(plan: PlanNode) -> PlanNode {
        match plan {
            PlanNode::Filter { input, predicate } => {
                let optimized_input = Self::combine_consecutive_filters(*input);
                match optimized_input {
                    // Consecutive filters: combine predicates with AND
                    PlanNode::Filter { input: inner_input, predicate: inner_predicate } => {
                        let combined = Expr::Binary(Box::new(BinaryExpr::new(
                            inner_predicate,
                            BinaryOp::And,
                            predicate,
                            crate::lexer::Span::default(),
                        )));
                        PlanNode::Filter {
                            input: inner_input,
                            predicate: combined,
                        }
                    }
                    other => PlanNode::Filter {
                        input: Box::new(other),
                        predicate,
                    },
                }
            }
            // Recursively optimize children
            PlanNode::Sort { input, keys } => PlanNode::Sort {
                input: Box::new(Self::combine_consecutive_filters(*input)),
                keys,
            },
            PlanNode::Limit { input, count } => PlanNode::Limit {
                input: Box::new(Self::combine_consecutive_filters(*input)),
                count,
            },
            PlanNode::Project { input, projections } => PlanNode::Project {
                input: Box::new(Self::combine_consecutive_filters(*input)),
                projections,
            },
            PlanNode::Distinct { input } => PlanNode::Distinct {
                input: Box::new(Self::combine_consecutive_filters(*input)),
            },
            PlanNode::Aggregate { input, group_by, aggregates } => PlanNode::Aggregate {
                input: Box::new(Self::combine_consecutive_filters(*input)),
                group_by,
                aggregates,
            },
            PlanNode::ToTraces { input } => PlanNode::ToTraces {
                input: Box::new(Self::combine_consecutive_filters(*input)),
            },
            PlanNode::HavingFilter { input, predicate } => PlanNode::HavingFilter {
                input: Box::new(Self::combine_consecutive_filters(*input)),
                predicate,
            },
            PlanNode::PatternMatch { input, pattern } => PlanNode::PatternMatch {
                input: Box::new(Self::combine_consecutive_filters(*input)),
                pattern,
            },
            PlanNode::Window { input, window_type, duration, slide, time_field } => PlanNode::Window {
                input: Box::new(Self::combine_consecutive_filters(*input)),
                window_type,
                duration,
                slide,
                time_field,
            },
            other => other,
        }
    }

    /// Extract time range from WHERE stages
    fn extract_time_range_from_stages(stages: &[Stage]) -> Option<TimeRange> {
        let mut result: Option<TimeRange> = None;

        for stage in stages {
            if let Stage::Where(where_stage) = stage {
                if let Some(tr) = Self::extract_time_range(&where_stage.predicate) {
                    result = TimeRange::merge(result, Some(tr));
                }
            }
        }

        result
    }

    /// Extract time range from a predicate expression
    fn extract_time_range(predicate: &Expr) -> Option<TimeRange> {
        match predicate {
            Expr::Binary(bin) => {
                // Handle AND of multiple predicates
                if bin.op == BinaryOp::And {
                    let left = Self::extract_time_range(&bin.left);
                    let right = Self::extract_time_range(&bin.right);
                    return TimeRange::merge(left, right);
                }

                // Handle time comparisons
                Self::extract_time_bound(&bin.left, bin.op, &bin.right)
            }
            _ => None,
        }
    }

    /// Extract time bound from a comparison expression
    fn extract_time_bound(left: &Expr, op: BinaryOp, right: &Expr) -> Option<TimeRange> {
        // Handle: span.start_time > ago(1h)
        if Self::is_time_field(left) {
            if let Some(ts) = Self::evaluate_constant_time(right) {
                return match op {
                    BinaryOp::Gt | BinaryOp::Gte => Some(TimeRange::from_start(ts)),
                    BinaryOp::Lt | BinaryOp::Lte => Some(TimeRange::until_end(ts)),
                    BinaryOp::Eq => Some(TimeRange::new(ts, ts)),
                    _ => None,
                };
            }
        }

        // Handle reversed: ago(1h) < span.start_time
        if Self::is_time_field(right) {
            if let Some(ts) = Self::evaluate_constant_time(left) {
                return match op {
                    BinaryOp::Lt | BinaryOp::Lte => Some(TimeRange::from_start(ts)),
                    BinaryOp::Gt | BinaryOp::Gte => Some(TimeRange::until_end(ts)),
                    _ => None,
                };
            }
        }

        None
    }

    /// Check if an expression is a time field reference
    fn is_time_field(expr: &Expr) -> bool {
        if let Expr::FieldRef(field) = expr {
            let parts: Vec<&str> = field.parts.iter().map(|s| s.as_str()).collect();
            matches!(
                parts.as_slice(),
                ["span", "start_time"] | ["span", "end_time"] | ["trace", "start_time"]
            )
        } else {
            false
        }
    }

    /// Evaluate a constant time expression (now(), ago(duration))
    fn evaluate_constant_time(expr: &Expr) -> Option<DateTime<Utc>> {
        match expr {
            Expr::Call(call) => {
                match call.name.as_str() {
                    "now" if call.args.is_empty() => Some(Utc::now()),
                    "ago" if call.args.len() == 1 => {
                        // Extract duration from first argument
                        if let Expr::Literal(lit) = &call.args[0] {
                            if let LiteralKind::Duration(nanos) = &lit.kind {
                                let duration = Duration::nanoseconds(*nanos);
                                return Some(Utc::now() - duration);
                            }
                        }
                        None
                    }
                    _ => None,
                }
            }
            // Handle arithmetic: now() - 1h
            Expr::Binary(bin) if bin.op == BinaryOp::Sub => {
                if let Some(ts) = Self::evaluate_constant_time(&bin.left) {
                    if let Expr::Literal(lit) = &bin.right {
                        if let LiteralKind::Duration(nanos) = &lit.kind {
                            let duration = Duration::nanoseconds(*nanos);
                            return Some(ts - duration);
                        }
                    }
                }
                None
            }
            Expr::Binary(bin) if bin.op == BinaryOp::Add => {
                if let Some(ts) = Self::evaluate_constant_time(&bin.left) {
                    if let Expr::Literal(lit) = &bin.right {
                        if let LiteralKind::Duration(nanos) = &lit.kind {
                            let duration = Duration::nanoseconds(*nanos);
                            return Some(ts + duration);
                        }
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn plan_stage(input: PlanNode, stage: &Stage, ctx: &LetBindingContext) -> PlanNode {
        match stage {
            Stage::Where(where_stage) => {
                // Expand exists expressions in the predicate
                let predicate = Self::expand_exists(&where_stage.predicate, ctx);
                PlanNode::Filter {
                    input: Box::new(input),
                    predicate,
                }
            }
            Stage::Select(select_stage) => {
                let project = PlanNode::Project {
                    input: Box::new(input),
                    projections: select_stage.projections.clone(),
                };
                if select_stage.distinct {
                    PlanNode::Distinct {
                        input: Box::new(project),
                    }
                } else {
                    project
                }
            }
            Stage::Limit(limit_stage) => PlanNode::Limit {
                input: Box::new(input),
                count: limit_stage.count,
            },
            Stage::Sort(sort_stage) => PlanNode::Sort {
                input: Box::new(input),
                keys: sort_stage.keys.clone(),
            },
            Stage::Summarize(summarize_stage) => PlanNode::Aggregate {
                input: Box::new(input),
                group_by: summarize_stage.group_by.clone(),
                aggregates: summarize_stage
                    .aggregates
                    .iter()
                    .map(|ap| (ap.alias.clone(), ap.expr.clone()))
                    .collect(),
            },
            Stage::ToTraces(_) => PlanNode::ToTraces {
                input: Box::new(input),
            },
            Stage::Having(having_stage) => PlanNode::HavingFilter {
                input: Box::new(input),
                predicate: having_stage.predicate.clone(),
            },
            Stage::Match(match_stage) => PlanNode::PatternMatch {
                input: Box::new(input),
                pattern: match_stage.pattern.clone(),
            },
            Stage::Window(window_stage) => PlanNode::Window {
                input: Box::new(input),
                window_type: window_stage.window_type,
                duration: window_stage.duration,
                slide: window_stage.slide,
                time_field: window_stage.time_field.clone(),
            },
        }
    }

    /// Expand exists expressions in a predicate
    ///
    /// Transforms `exists binding_name` into `__exists_pattern(predicate)`
    /// where predicate is the span pattern from the let binding.
    fn expand_exists(expr: &Expr, ctx: &LetBindingContext) -> Expr {
        match expr {
            Expr::Exists(exists_expr) => {
                // Look up the binding
                if let Some(pattern) = ctx.get_span_pattern(&exists_expr.binding_name) {
                    // Create __exists_pattern call with the pattern's predicate
                    if let Some(pred) = &pattern.predicate {
                        Expr::Call(CallExpr::new(
                            "__exists_pattern",
                            vec![pred.clone()],
                            exists_expr.span,
                        ))
                    } else {
                        // Empty pattern - exists any span = true
                        Expr::Literal(Literal::bool(true, exists_expr.span))
                    }
                } else {
                    // Unknown binding - return false
                    Expr::Literal(Literal::bool(false, exists_expr.span))
                }
            }
            Expr::Binary(bin) => {
                let left = Self::expand_exists(&bin.left, ctx);
                let right = Self::expand_exists(&bin.right, ctx);
                Expr::Binary(Box::new(BinaryExpr::new(left, bin.op, right, bin.span)))
            }
            Expr::Unary(un) => {
                let operand = Self::expand_exists(&un.operand, ctx);
                Expr::Unary(Box::new(UnaryExpr::new(un.op, operand, un.span)))
            }
            // Other expressions don't contain exists, return as-is
            _ => expr.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::Parser;

    #[test]
    fn test_plan_simple_scan() {
        let query = Parser::parse("from spans()").unwrap();
        let plan = Planner::plan(&query);

        assert!(matches!(plan.root, PlanNode::SpanScan { .. }));
    }

    #[test]
    fn test_plan_with_filter() {
        let query = Parser::parse("from spans() | where span.name = \"test\"").unwrap();
        let plan = Planner::plan(&query);

        assert!(matches!(plan.root, PlanNode::Filter { .. }));
    }

    #[test]
    fn test_plan_with_project() {
        let query = Parser::parse("from spans() | select span.name, span.duration_ms").unwrap();
        let plan = Planner::plan(&query);

        if let PlanNode::Project { projections, .. } = &plan.root {
            assert_eq!(projections.len(), 2);
        } else {
            panic!("expected Project node");
        }
    }

    #[test]
    fn test_plan_complex() {
        let query = Parser::parse(
            "from spans() | where span.name = \"test\" | select span.name | limit 10",
        )
        .unwrap();
        let plan = Planner::plan(&query);

        // Should be: Limit -> Project -> Filter -> SpanScan
        if let PlanNode::Limit { input, count } = &plan.root {
            assert_eq!(*count, 10);
            if let PlanNode::Project { input, .. } = input.as_ref() {
                if let PlanNode::Filter { input, .. } = input.as_ref() {
                    assert!(matches!(input.as_ref(), PlanNode::SpanScan { .. }));
                } else {
                    panic!("expected Filter node");
                }
            } else {
                panic!("expected Project node");
            }
        } else {
            panic!("expected Limit node");
        }
    }

    #[test]
    fn test_explain() {
        let query = Parser::parse("from spans() | where span.name = \"test\" | limit 10").unwrap();
        let plan = Planner::plan(&query);
        let explain = plan.explain();

        assert!(explain.contains("Limit"));
        assert!(explain.contains("Filter"));
        assert!(explain.contains("SpanScan"));
    }

    #[test]
    fn test_plan_aggregate() {
        let query = Parser::parse("from spans() | summarize cnt=count()").unwrap();
        let plan = Planner::plan(&query);

        if let PlanNode::Aggregate {
            group_by,
            aggregates,
            ..
        } = &plan.root
        {
            assert!(group_by.is_empty());
            assert_eq!(aggregates.len(), 1);
            assert_eq!(aggregates[0].0, "cnt");
        } else {
            panic!("expected Aggregate node");
        }
    }

    #[test]
    fn test_plan_aggregate_with_group_by() {
        let query =
            Parser::parse("from spans() | summarize cnt=count() by span.resource.service_name")
                .unwrap();
        let plan = Planner::plan(&query);

        if let PlanNode::Aggregate {
            group_by,
            aggregates,
            ..
        } = &plan.root
        {
            assert_eq!(group_by.len(), 1);
            assert_eq!(aggregates.len(), 1);
        } else {
            panic!("expected Aggregate node");
        }
    }

    #[test]
    fn test_plan_aggregate_with_filter() {
        let query = Parser::parse(
            "from spans() | where span.status = \"error\" | summarize cnt=count()",
        )
        .unwrap();
        let plan = Planner::plan(&query);

        if let PlanNode::Aggregate { input, .. } = &plan.root {
            assert!(matches!(input.as_ref(), PlanNode::Filter { .. }));
        } else {
            panic!("expected Aggregate node");
        }
    }

    #[test]
    fn test_explain_aggregate() {
        let query =
            Parser::parse("from spans() | summarize cnt=count() by span.service").unwrap();
        let plan = Planner::plan(&query);
        let explain = plan.explain();

        assert!(explain.contains("Aggregate"));
        assert!(explain.contains("group_by="));
        assert!(explain.contains("cnt"));
    }

    // ============ Time Range Extraction Tests ============

    #[test]
    fn test_time_range_extraction_ago_gt() {
        let query = Parser::parse("from spans() | where span.start_time > ago(1h)").unwrap();
        let plan = Planner::plan(&query);

        // Should extract time range from WHERE
        if let PlanNode::Filter { input, .. } = &plan.root {
            if let PlanNode::SpanScan { time_range, .. } = input.as_ref() {
                assert!(time_range.is_some(), "time_range should be extracted");
                let tr = time_range.as_ref().unwrap();
                // Start should be roughly now - 1h (within a few seconds)
                let now = Utc::now();
                let one_hour_ago = now - Duration::hours(1);
                let diff = (tr.start - one_hour_ago).num_seconds().abs();
                assert!(diff < 5, "start time should be ~1 hour ago, diff={}", diff);
            } else {
                panic!("expected SpanScan");
            }
        } else {
            panic!("expected Filter");
        }
    }

    #[test]
    fn test_time_range_extraction_ago_lt() {
        let query = Parser::parse("from spans() | where span.start_time < ago(24h)").unwrap();
        let plan = Planner::plan(&query);

        if let PlanNode::Filter { input, .. } = &plan.root {
            if let PlanNode::SpanScan { time_range, .. } = input.as_ref() {
                assert!(time_range.is_some());
                let tr = time_range.as_ref().unwrap();
                // End should be roughly now - 24h
                let now = Utc::now();
                let day_ago = now - Duration::hours(24);
                let diff = (tr.end - day_ago).num_seconds().abs();
                assert!(diff < 5, "end time should be ~24 hours ago");
            } else {
                panic!("expected SpanScan");
            }
        } else {
            panic!("expected Filter");
        }
    }

    #[test]
    fn test_time_range_extraction_combined_and() {
        let query = Parser::parse(
            "from spans() | where span.start_time > ago(2h) AND span.start_time < ago(1h)",
        )
        .unwrap();
        let plan = Planner::plan(&query);

        if let PlanNode::Filter { input, .. } = &plan.root {
            if let PlanNode::SpanScan { time_range, .. } = input.as_ref() {
                assert!(time_range.is_some());
                let tr = time_range.as_ref().unwrap();
                // Should have both bounds set
                let now = Utc::now();
                let start_diff = (tr.start - (now - Duration::hours(2))).num_seconds().abs();
                let end_diff = (tr.end - (now - Duration::hours(1))).num_seconds().abs();
                assert!(start_diff < 5, "start should be ~2 hours ago");
                assert!(end_diff < 5, "end should be ~1 hour ago");
            } else {
                panic!("expected SpanScan");
            }
        } else {
            panic!("expected Filter");
        }
    }

    #[test]
    fn test_time_range_no_extraction_without_time_predicate() {
        let query = Parser::parse("from spans() | where span.name = \"test\"").unwrap();
        let plan = Planner::plan(&query);

        if let PlanNode::Filter { input, .. } = &plan.root {
            if let PlanNode::SpanScan { time_range, .. } = input.as_ref() {
                assert!(time_range.is_none(), "should not extract time range from non-time predicate");
            } else {
                panic!("expected SpanScan");
            }
        } else {
            panic!("expected Filter");
        }
    }

    #[test]
    fn test_time_range_extraction_with_other_predicates() {
        let query = Parser::parse(
            "from spans() | where span.start_time > ago(1h) AND span.name = \"test\"",
        )
        .unwrap();
        let plan = Planner::plan(&query);

        if let PlanNode::Filter { input, .. } = &plan.root {
            if let PlanNode::SpanScan { time_range, .. } = input.as_ref() {
                // Should still extract time range even with other predicates
                assert!(time_range.is_some(), "should extract time range from mixed predicate");
            } else {
                panic!("expected SpanScan");
            }
        } else {
            panic!("expected Filter");
        }
    }

    #[test]
    fn test_time_range_explain_shows_range() {
        let query = Parser::parse("from spans() | where span.start_time > ago(1h)").unwrap();
        let plan = Planner::plan(&query);
        let explain = plan.explain();

        assert!(explain.contains("time_range="), "explain should show time_range");
    }

    #[test]
    fn test_time_range_merge() {
        // Test TimeRange::merge
        let now = Utc::now();
        let a = TimeRange::from_start(now - Duration::hours(2));
        let b = TimeRange::until_end(now - Duration::hours(1));

        let merged = TimeRange::merge(Some(a), Some(b));
        assert!(merged.is_some());
        let m = merged.unwrap();

        // Should have start from 'a' and end from 'b'
        let start_diff = (m.start - (now - Duration::hours(2))).num_seconds().abs();
        let end_diff = (m.end - (now - Duration::hours(1))).num_seconds().abs();
        assert!(start_diff < 1);
        assert!(end_diff < 1);
    }

    #[test]
    fn test_time_range_traces() {
        let query = Parser::parse("from traces() | where trace.start_time > ago(1h)").unwrap();
        let plan = Planner::plan(&query);

        if let PlanNode::Filter { input, .. } = &plan.root {
            if let PlanNode::TraceScan { time_range, .. } = input.as_ref() {
                assert!(time_range.is_some(), "should extract time range for traces");
            } else {
                panic!("expected TraceScan");
            }
        } else {
            panic!("expected Filter");
        }
    }

    // ============ Let Binding Tests ============

    #[test]
    fn test_plan_let_binding_exists_expansion() {
        // Test that exists expressions are expanded to __exists_pattern calls
        let query = Parser::parse(
            "let slow = span(span.duration_ms > 1000); from traces() | where exists slow"
        ).unwrap();
        let plan = Planner::plan(&query);

        // The plan should have a Filter with an expanded predicate
        if let PlanNode::Filter { predicate, .. } = &plan.root {
            // Should be expanded to __exists_pattern call
            if let Expr::Call(call) = predicate {
                assert_eq!(call.name, "__exists_pattern");
                assert_eq!(call.args.len(), 1);
            } else {
                panic!("expected __exists_pattern call, got {:?}", predicate);
            }
        } else {
            panic!("expected Filter node");
        }
    }

    #[test]
    fn test_plan_let_binding_multiple_exists() {
        // Test expansion of multiple exists in complex predicate
        let query = Parser::parse(
            "let slow = span(span.duration_ms > 1000); \
             let error = span(span.status = \"error\"); \
             from traces() | where exists slow and exists error"
        ).unwrap();
        let plan = Planner::plan(&query);

        // The plan should have a Filter with expanded predicates
        if let PlanNode::Filter { predicate, .. } = &plan.root {
            if let Expr::Binary(bin) = predicate {
                // Both sides should be __exists_pattern calls
                assert!(matches!(bin.left, Expr::Call(_)));
                assert!(matches!(bin.right, Expr::Call(_)));
            } else {
                panic!("expected binary expression");
            }
        } else {
            panic!("expected Filter node");
        }
    }

    #[test]
    fn test_plan_let_binding_unknown_binding() {
        // Test that unknown binding results in false
        let query = Parser::parse(
            "from traces() | where exists unknown_binding"
        ).unwrap();
        let plan = Planner::plan(&query);

        if let PlanNode::Filter { predicate, .. } = &plan.root {
            // Should be expanded to false literal
            if let Expr::Literal(lit) = predicate {
                assert!(matches!(lit.kind, LiteralKind::Bool(false)));
            } else {
                panic!("expected false literal for unknown binding, got {:?}", predicate);
            }
        } else {
            panic!("expected Filter node");
        }
    }

    #[test]
    fn test_plan_let_binding_empty_pattern() {
        // Test that empty span pattern expands to true
        let query = Parser::parse(
            "let any = span(); from traces() | where exists any"
        ).unwrap();
        let plan = Planner::plan(&query);

        if let PlanNode::Filter { predicate, .. } = &plan.root {
            // Should be expanded to true literal (any span exists)
            if let Expr::Literal(lit) = predicate {
                assert!(matches!(lit.kind, LiteralKind::Bool(true)));
            } else {
                panic!("expected true literal for empty pattern, got {:?}", predicate);
            }
        } else {
            panic!("expected Filter node");
        }
    }
}
