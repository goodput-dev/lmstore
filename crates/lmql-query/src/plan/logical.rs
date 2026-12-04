//! Logical query plan

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use std::collections::{HashMap, HashSet};

use crate::ast::{
    AggregateExpr, BinaryExpr, BinaryOp, CallExpr, Expr, FieldRef, JoinCondition, JoinType,
    LetBinding, LetBindingValue, Literal, LiteralKind, Projection, Query, SortKey, SourceKind,
    SpanPattern, Stage, StructuralPattern, UnaryExpr, WindowType,
};

/// A logical query plan
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LogicalPlan {
    /// Root node of the plan
    pub root: PlanNode,
    /// CTEs that were inlined (don't need materialization)
    #[serde(default)]
    pub inlined_ctes: HashSet<String>,
}

impl LogicalPlan {
    pub fn new(root: PlanNode) -> Self {
        Self {
            root,
            inlined_ctes: HashSet::new(),
        }
    }

    /// Create a new plan with inlined CTEs tracked
    pub fn with_inlined_ctes(root: PlanNode, inlined_ctes: HashSet<String>) -> Self {
        Self { root, inlined_ctes }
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
            PlanNode::SpanScan {
                project,
                time_range,
                pushdown,
            } => {
                output.push_str(&format!("{}SpanScan", prefix));
                if let Some(p) = project {
                    output.push_str(&format!(" project={}", p));
                }
                if let Some(tr) = time_range {
                    output.push_str(&format!(" time_range=[{}, {}]", tr.start, tr.end));
                }
                let pd = pushdown.describe();
                if !pd.is_empty() {
                    output.push_str(&format!(" pushdown=[{}]", pd));
                }
                output.push('\n');
            }
            PlanNode::TraceScan {
                project,
                time_range,
            } => {
                output.push_str(&format!("{}TraceScan", prefix));
                if let Some(p) = project {
                    output.push_str(&format!(" project={}", p));
                }
                if let Some(tr) = time_range {
                    output.push_str(&format!(" time_range=[{}, {}]", tr.start, tr.end));
                }
                output.push('\n');
            }
            PlanNode::CsvScan { path } => {
                output.push_str(&format!("{}CsvScan path=\"{}\"\n", prefix, path));
            }
            PlanNode::ParquetScan { path } => {
                output.push_str(&format!("{}ParquetScan path=\"{}\"\n", prefix, path));
            }
            PlanNode::VortexScan { path } => {
                output.push_str(&format!("{}VortexScan path=\"{}\"\n", prefix, path));
            }
            PlanNode::TableScan { name } => {
                output.push_str(&format!("{}TableScan table=\"{}\"\n", prefix, name));
            }
            PlanNode::Join {
                left,
                right,
                join_type,
                condition,
            } => {
                let cond_str = match condition {
                    Some(JoinCondition::On(expr)) => format!(" ON {:?}", expr),
                    Some(JoinCondition::Using(cols)) => format!(" USING ({})", cols.join(", ")),
                    Some(JoinCondition::Natural) => " NATURAL".to_string(),
                    None => String::new(),
                };
                output.push_str(&format!("{}{}{}\n", prefix, join_type, cond_str));
                self.explain_node(left, indent + 1, output);
                self.explain_node(right, indent + 1, output);
            }
            PlanNode::Filter { input, predicate } => {
                output.push_str(&format!("{}Filter predicate={:?}\n", prefix, predicate));
                self.explain_node(input, indent + 1, output);
            }
            PlanNode::Project { input, projections } => {
                let names: Vec<_> = projections.iter().map(|p| p.output_name()).collect();
                output.push_str(&format!(
                    "{}Project columns=[{}]\n",
                    prefix,
                    names.join(", ")
                ));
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
                output.push_str(&format!(
                    "{}HavingFilter predicate={:?}\n",
                    prefix, predicate
                ));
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
            PlanNode::Anomaly {
                input,
                field,
                threshold,
            } => {
                output.push_str(&format!(
                    "{}Anomaly field={:?} threshold={}\n",
                    prefix, field, threshold
                ));
                self.explain_node(input, indent + 1, output);
            }
            PlanNode::Union { left, right, all } => {
                output.push_str(&format!(
                    "{}Union{}\n",
                    prefix,
                    if *all { " ALL" } else { "" }
                ));
                self.explain_node(left, indent + 1, output);
                self.explain_node(right, indent + 1, output);
            }
            PlanNode::Intersect { left, right, all } => {
                output.push_str(&format!(
                    "{}Intersect{}\n",
                    prefix,
                    if *all { " ALL" } else { "" }
                ));
                self.explain_node(left, indent + 1, output);
                self.explain_node(right, indent + 1, output);
            }
            PlanNode::Except { left, right, all } => {
                output.push_str(&format!(
                    "{}Except{}\n",
                    prefix,
                    if *all { " ALL" } else { "" }
                ));
                self.explain_node(left, indent + 1, output);
                self.explain_node(right, indent + 1, output);
            }
            PlanNode::CTEScan { name } => {
                output.push_str(&format!("{}CTEScan cte=\"{}\"\n", prefix, name));
            }
            PlanNode::WindowFunction { input, projections } => {
                let wf_count = projections
                    .iter()
                    .filter(|p| matches!(p.expr, Expr::WindowFunction(_)))
                    .count();
                output.push_str(&format!("{}WindowFunction count={}\n", prefix, wf_count));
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
        /// Row filters and column projection pushed into the segment scan
        #[serde(default)]
        pushdown: ScanPushdown,
    },
    /// Scan traces from storage
    TraceScan {
        project: Option<String>,
        time_range: Option<TimeRange>,
    },
    /// Scan a CSV file
    CsvScan { path: String },
    /// Scan a Parquet file
    ParquetScan { path: String },
    /// Scan a Vortex file
    VortexScan { path: String },
    /// Scan a named table from the registry
    TableScan { name: String },
    /// Join two inputs
    Join {
        left: Box<PlanNode>,
        right: Box<PlanNode>,
        join_type: JoinType,
        /// Join condition (None for CROSS JOIN)
        condition: Option<JoinCondition>,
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
    Limit { input: Box<PlanNode>, count: u64 },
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
    ToTraces { input: Box<PlanNode> },
    /// Remove duplicate rows
    Distinct { input: Box<PlanNode> },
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
    /// Anomaly detection
    Anomaly {
        input: Box<PlanNode>,
        /// Field to analyze for anomalies
        field: Expr,
        /// Z-score threshold for flagging anomalies
        threshold: f64,
    },
    /// UNION of two inputs
    Union {
        left: Box<PlanNode>,
        right: Box<PlanNode>,
        /// Whether to keep all rows (UNION ALL) or remove duplicates (UNION)
        all: bool,
    },
    /// INTERSECT of two inputs
    Intersect {
        left: Box<PlanNode>,
        right: Box<PlanNode>,
        /// Whether to preserve duplicates (INTERSECT ALL)
        all: bool,
    },
    /// EXCEPT (set difference) of two inputs
    Except {
        left: Box<PlanNode>,
        right: Box<PlanNode>,
        /// Whether to handle duplicates (EXCEPT ALL)
        all: bool,
    },
    /// Scan from a Common Table Expression (CTE)
    CTEScan {
        /// The CTE name to read from
        name: String,
    },
    /// Window function computation
    WindowFunction {
        input: Box<PlanNode>,
        /// Projections that may contain window functions
        projections: Vec<Projection>,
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

/// Filters and projection the planner proves safe to push into a span scan.
///
/// Pushdown only ever *narrows* what the scan returns to a superset of what
/// the query keeps: the original `Filter` node stays in the plan and is still
/// evaluated on every row. Conditions are taken only from top-level `AND`
/// conjuncts of the leading `WHERE` stages (before any limit, sort, select or
/// aggregation), and time bounds only as lower bounds, because `now()`/`ago()`
/// are re-evaluated later at execution time and move forward.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ScanPushdown {
    /// Lower bound on `span.start_time` (inclusive)
    pub start_time_min: Option<DateTime<Utc>>,
    /// Lower bound on `span.end_time` (inclusive)
    pub end_time_min: Option<DateTime<Utc>>,
    /// `span.project = '...'`
    pub project: Option<String>,
    /// `span.name = '...'`
    pub name: Option<String>,
    /// `span.resource.service.name = '...'`
    pub service_name: Option<String>,
    /// `span.status = 'ok'` (1) or `'unset'` (0)
    pub status_code: Option<u8>,
    /// Only the core span columns are needed (no attribute lists, events,
    /// links or media): the query projects or aggregates, and never reads
    /// attributes, resource attributes, events, links or whole spans.
    pub core_columns_only: bool,
}

impl ScanPushdown {
    /// Human-readable summary for EXPLAIN.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(t) = &self.start_time_min {
            parts.push(format!("start_time>={}", t));
        }
        if let Some(t) = &self.end_time_min {
            parts.push(format!("end_time>={}", t));
        }
        if let Some(p) = &self.project {
            parts.push(format!("project={}", p));
        }
        if let Some(n) = &self.name {
            parts.push(format!("name={}", n));
        }
        if let Some(s) = &self.service_name {
            parts.push(format!("service={}", s));
        }
        if let Some(c) = self.status_code {
            parts.push(format!("status_code={}", c));
        }
        if self.core_columns_only {
            parts.push("columns=core".to_string());
        }
        parts.join(", ")
    }
}

/// Core span fields readable without attribute/event/link columns.
const CORE_SPAN_FIELDS: &[&str] = &[
    "name",
    "project",
    "trace_id",
    "span_id",
    "parent_id",
    "start_time",
    "end_time",
    "duration_ms",
    "duration_ns",
    "status",
    "kind",
];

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
        // Collect CTE names so we can recognize CTE references
        let cte_names: HashSet<String> = query.ctes.iter().map(|c| c.name.clone()).collect();

        Self::plan_with_ctes(query, &cte_names)
    }

    /// Plan a query with a known set of CTE names
    fn plan_with_ctes(query: &Query, cte_names: &HashSet<String>) -> LogicalPlan {
        // Build let binding context
        let ctx = LetBindingContext::from_bindings(&query.let_bindings);

        // Plan each non-recursive CTE so we can inline them if only used once
        let mut cte_plans: HashMap<String, PlanNode> = HashMap::new();
        let mut recursive_ctes: HashSet<String> = HashSet::new();

        for cte in &query.ctes {
            if cte.recursive {
                // Recursive CTEs cannot be inlined
                recursive_ctes.insert(cte.name.clone());
            } else {
                // Plan the CTE query
                let cte_query: Query = serde_json::from_value(cte.query_json.clone())
                    .expect("valid query JSON in CTE");
                let cte_plan = Self::plan_with_ctes(&cte_query, cte_names);
                cte_plans.insert(cte.name.clone(), cte_plan.root);
            }
        }

        // Extract time range from WHERE predicates
        let time_range = Self::extract_time_range_from_stages(&query.stages);

        // Start with a scan node for the primary source
        let pushdown = Self::extract_scan_pushdown(query);
        let mut root = Self::plan_source(
            &query.source.kind,
            query.source.project.clone(),
            time_range.clone(),
            pushdown,
            cte_names,
        );

        // Plan any JOINs
        for join in &query.joins {
            let right = Self::plan_join_source(&join.right.source.kind, cte_names);
            root = PlanNode::Join {
                left: Box::new(root),
                right: Box::new(right),
                join_type: join.join_type,
                condition: join.condition.clone(),
            };
        }

        // Build up the plan tree from stages
        for stage in &query.stages {
            root = Self::plan_stage(root, stage, &ctx);
        }

        // Apply optimizations
        let optimized = Self::optimize(root);

        // Handle set operations (UNION, INTERSECT, EXCEPT)
        let after_set_ops = if let Some(set_op) = &query.set_operation {
            Self::plan_set_operation(optimized, set_op, cte_names)
        } else {
            optimized
        };

        // Count CTE usage in the final plan
        let usage_counts = Self::count_cte_usage(&after_set_ops);

        // Identify which non-recursive CTEs can be inlined (used exactly once)
        let mut inlined_ctes: HashSet<String> = HashSet::new();
        for cte in &query.ctes {
            if !cte.recursive && usage_counts.get(&cte.name) == Some(&1) {
                inlined_ctes.insert(cte.name.clone());
            }
        }

        // Apply CTE inlining
        let final_plan = if !inlined_ctes.is_empty() {
            Self::inline_ctes(after_set_ops, &cte_plans, &usage_counts)
        } else {
            after_set_ops
        };

        LogicalPlan::with_inlined_ctes(final_plan, inlined_ctes)
    }

    /// Plan a set operation (UNION, INTERSECT, EXCEPT)
    fn plan_set_operation(
        left: PlanNode,
        set_op: &crate::ast::SetOperation,
        cte_names: &HashSet<String>,
    ) -> PlanNode {
        // Parse the right query from JSON
        let right_query: Query = serde_json::from_value(set_op.right_query_json.clone())
            .expect("valid query JSON in set operation");

        // Plan the right side recursively, passing CTE names
        let right_plan = Self::plan_with_ctes(&right_query, cte_names).root;

        // Create the appropriate set operation node
        match set_op.op_type {
            crate::ast::SetOperationType::Union => PlanNode::Union {
                left: Box::new(left),
                right: Box::new(right_plan),
                all: set_op.all,
            },
            crate::ast::SetOperationType::Intersect => PlanNode::Intersect {
                left: Box::new(left),
                right: Box::new(right_plan),
                all: set_op.all,
            },
            crate::ast::SetOperationType::Except => PlanNode::Except {
                left: Box::new(left),
                right: Box::new(right_plan),
                all: set_op.all,
            },
        }
    }

    /// Plan a source node with optional project and time range
    fn plan_source(
        kind: &SourceKind,
        project: Option<String>,
        time_range: Option<TimeRange>,
        pushdown: ScanPushdown,
        cte_names: &HashSet<String>,
    ) -> PlanNode {
        match kind {
            SourceKind::Spans => PlanNode::SpanScan {
                project,
                time_range,
                pushdown,
            },
            SourceKind::Traces => PlanNode::TraceScan {
                project,
                time_range,
            },
            SourceKind::CsvFile { path } => PlanNode::CsvScan { path: path.clone() },
            SourceKind::ParquetFile { path } => PlanNode::ParquetScan { path: path.clone() },
            SourceKind::VortexFile { path } => PlanNode::VortexScan { path: path.clone() },
            SourceKind::Table { name } => {
                // Check if this is a CTE reference
                if cte_names.contains(name) {
                    PlanNode::CTEScan { name: name.clone() }
                } else {
                    PlanNode::TableScan { name: name.clone() }
                }
            }
        }
    }

    /// Plan a source node for JOIN (no project/time_range support for JOIN sources)
    fn plan_join_source(kind: &SourceKind, cte_names: &HashSet<String>) -> PlanNode {
        match kind {
            SourceKind::Spans => PlanNode::SpanScan {
                project: None,
                time_range: None,
                pushdown: ScanPushdown::default(),
            },
            SourceKind::Traces => PlanNode::TraceScan {
                project: None,
                time_range: None,
            },
            SourceKind::CsvFile { path } => PlanNode::CsvScan { path: path.clone() },
            SourceKind::ParquetFile { path } => PlanNode::ParquetScan { path: path.clone() },
            SourceKind::VortexFile { path } => PlanNode::VortexScan { path: path.clone() },
            SourceKind::Table { name } => {
                // Check if this is a CTE reference
                if cte_names.contains(name) {
                    PlanNode::CTEScan { name: name.clone() }
                } else {
                    PlanNode::TableScan { name: name.clone() }
                }
            }
        }
    }

    /// Apply optimizations to the plan tree
    fn optimize(plan: PlanNode) -> PlanNode {
        let plan = Self::push_filters_down(plan);
        Self::combine_consecutive_filters(plan)
    }

    /// Count CTE references in the plan tree
    fn count_cte_usage(plan: &PlanNode) -> HashMap<String, usize> {
        let mut counts = HashMap::new();
        Self::count_cte_refs_recursive(plan, &mut counts);
        counts
    }

    fn count_cte_refs_recursive(plan: &PlanNode, counts: &mut HashMap<String, usize>) {
        match plan {
            PlanNode::CTEScan { name } => {
                *counts.entry(name.clone()).or_insert(0) += 1;
            }
            PlanNode::Join { left, right, .. } => {
                Self::count_cte_refs_recursive(left, counts);
                Self::count_cte_refs_recursive(right, counts);
            }
            PlanNode::Union { left, right, .. }
            | PlanNode::Intersect { left, right, .. }
            | PlanNode::Except { left, right, .. } => {
                Self::count_cte_refs_recursive(left, counts);
                Self::count_cte_refs_recursive(right, counts);
            }
            PlanNode::Filter { input, .. }
            | PlanNode::Project { input, .. }
            | PlanNode::Limit { input, .. }
            | PlanNode::Sort { input, .. }
            | PlanNode::Aggregate { input, .. }
            | PlanNode::ToTraces { input }
            | PlanNode::Distinct { input }
            | PlanNode::HavingFilter { input, .. }
            | PlanNode::PatternMatch { input, .. }
            | PlanNode::Window { input, .. }
            | PlanNode::Anomaly { input, .. }
            | PlanNode::WindowFunction { input, .. } => {
                Self::count_cte_refs_recursive(input, counts);
            }
            // Leaf nodes (scans) have no children to recurse into
            PlanNode::SpanScan { .. }
            | PlanNode::TraceScan { .. }
            | PlanNode::CsvScan { .. }
            | PlanNode::ParquetScan { .. }
            | PlanNode::VortexScan { .. }
            | PlanNode::TableScan { .. } => {}
        }
    }

    /// Replace CTEScan nodes with inlined CTE plans for single-use CTEs
    fn inline_ctes(
        plan: PlanNode,
        cte_plans: &HashMap<String, PlanNode>,
        usage_counts: &HashMap<String, usize>,
    ) -> PlanNode {
        match plan {
            PlanNode::CTEScan { ref name } => {
                // Inline if used exactly once
                if usage_counts.get(name) == Some(&1) {
                    if let Some(cte_plan) = cte_plans.get(name) {
                        return cte_plan.clone();
                    }
                }
                plan
            }
            PlanNode::Join {
                left,
                right,
                join_type,
                condition,
            } => PlanNode::Join {
                left: Box::new(Self::inline_ctes(*left, cte_plans, usage_counts)),
                right: Box::new(Self::inline_ctes(*right, cte_plans, usage_counts)),
                join_type,
                condition,
            },
            PlanNode::Union { left, right, all } => PlanNode::Union {
                left: Box::new(Self::inline_ctes(*left, cte_plans, usage_counts)),
                right: Box::new(Self::inline_ctes(*right, cte_plans, usage_counts)),
                all,
            },
            PlanNode::Intersect { left, right, all } => PlanNode::Intersect {
                left: Box::new(Self::inline_ctes(*left, cte_plans, usage_counts)),
                right: Box::new(Self::inline_ctes(*right, cte_plans, usage_counts)),
                all,
            },
            PlanNode::Except { left, right, all } => PlanNode::Except {
                left: Box::new(Self::inline_ctes(*left, cte_plans, usage_counts)),
                right: Box::new(Self::inline_ctes(*right, cte_plans, usage_counts)),
                all,
            },
            PlanNode::Filter { input, predicate } => PlanNode::Filter {
                input: Box::new(Self::inline_ctes(*input, cte_plans, usage_counts)),
                predicate,
            },
            PlanNode::Project { input, projections } => PlanNode::Project {
                input: Box::new(Self::inline_ctes(*input, cte_plans, usage_counts)),
                projections,
            },
            PlanNode::Limit { input, count } => PlanNode::Limit {
                input: Box::new(Self::inline_ctes(*input, cte_plans, usage_counts)),
                count,
            },
            PlanNode::Sort { input, keys } => PlanNode::Sort {
                input: Box::new(Self::inline_ctes(*input, cte_plans, usage_counts)),
                keys,
            },
            PlanNode::Aggregate {
                input,
                group_by,
                aggregates,
            } => PlanNode::Aggregate {
                input: Box::new(Self::inline_ctes(*input, cte_plans, usage_counts)),
                group_by,
                aggregates,
            },
            PlanNode::ToTraces { input } => PlanNode::ToTraces {
                input: Box::new(Self::inline_ctes(*input, cte_plans, usage_counts)),
            },
            PlanNode::Distinct { input } => PlanNode::Distinct {
                input: Box::new(Self::inline_ctes(*input, cte_plans, usage_counts)),
            },
            PlanNode::HavingFilter { input, predicate } => PlanNode::HavingFilter {
                input: Box::new(Self::inline_ctes(*input, cte_plans, usage_counts)),
                predicate,
            },
            PlanNode::PatternMatch { input, pattern } => PlanNode::PatternMatch {
                input: Box::new(Self::inline_ctes(*input, cte_plans, usage_counts)),
                pattern,
            },
            PlanNode::Window {
                input,
                window_type,
                duration,
                slide,
                time_field,
            } => PlanNode::Window {
                input: Box::new(Self::inline_ctes(*input, cte_plans, usage_counts)),
                window_type,
                duration,
                slide,
                time_field,
            },
            PlanNode::Anomaly {
                input,
                field,
                threshold,
            } => PlanNode::Anomaly {
                input: Box::new(Self::inline_ctes(*input, cte_plans, usage_counts)),
                field,
                threshold,
            },
            PlanNode::WindowFunction { input, projections } => PlanNode::WindowFunction {
                input: Box::new(Self::inline_ctes(*input, cte_plans, usage_counts)),
                projections,
            },
            // Leaf nodes remain unchanged
            other => other,
        }
    }

    /// Push filters down through operators where safe
    fn push_filters_down(plan: PlanNode) -> PlanNode {
        match plan {
            // Filter -> Sort: push filter below sort
            PlanNode::Filter { input, predicate } => {
                let optimized_input = Self::push_filters_down(*input);
                match optimized_input {
                    // Filter above Sort: push filter below sort
                    PlanNode::Sort {
                        input: sort_input,
                        keys,
                    } => PlanNode::Sort {
                        input: Box::new(PlanNode::Filter {
                            input: sort_input,
                            predicate,
                        }),
                        keys,
                    },
                    // Filter above Limit: push filter below limit
                    PlanNode::Limit {
                        input: limit_input,
                        count,
                    } => PlanNode::Limit {
                        input: Box::new(PlanNode::Filter {
                            input: limit_input,
                            predicate,
                        }),
                        count,
                    },
                    // Filter above Project: push down if predicate doesn't use projected aliases
                    PlanNode::Project {
                        input: proj_input,
                        projections,
                    } => {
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
            PlanNode::Aggregate {
                input,
                group_by,
                aggregates,
            } => PlanNode::Aggregate {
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
            PlanNode::Window {
                input,
                window_type,
                duration,
                slide,
                time_field,
            } => PlanNode::Window {
                input: Box::new(Self::push_filters_down(*input)),
                window_type,
                duration,
                slide,
                time_field,
            },
            PlanNode::Union { left, right, all } => PlanNode::Union {
                left: Box::new(Self::push_filters_down(*left)),
                right: Box::new(Self::push_filters_down(*right)),
                all,
            },
            PlanNode::Intersect { left, right, all } => PlanNode::Intersect {
                left: Box::new(Self::push_filters_down(*left)),
                right: Box::new(Self::push_filters_down(*right)),
                all,
            },
            PlanNode::Except { left, right, all } => PlanNode::Except {
                left: Box::new(Self::push_filters_down(*left)),
                right: Box::new(Self::push_filters_down(*right)),
                all,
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
        let projection_aliases: std::collections::HashSet<String> =
            projections.iter().filter_map(|p| p.alias.clone()).collect();

        // Can push down if predicate doesn't reference any projected aliases
        !predicate_fields.iter().any(|f| {
            // Check if the first part of the field ref matches a projection alias
            f.parts
                .first()
                .map(|first| projection_aliases.contains(first))
                .unwrap_or(false)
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
            // For subqueries, collect field refs from the expression part (for IN subquery)
            // The subquery itself is serialized and won't be traversed here
            Expr::ScalarSubquery(_) | Expr::ExistsSubquery(_) => {}
            Expr::InSubquery(in_sq) => {
                Self::collect_field_refs_recursive(&in_sq.expr, refs);
            }
            // For quantified comparisons, collect field refs from the expression
            Expr::QuantifiedComparison(qc) => {
                Self::collect_field_refs_recursive(&qc.expr, refs);
            }
            // For window functions, collect field refs from args and partition_by
            Expr::WindowFunction(wf) => {
                for arg in &wf.args {
                    Self::collect_field_refs_recursive(arg, refs);
                }
                for partition_expr in &wf.partition_by {
                    Self::collect_field_refs_recursive(partition_expr, refs);
                }
            }
        }
    }

    /// Combine consecutive Filter nodes into one
    fn combine_consecutive_filters(plan: PlanNode) -> PlanNode {
        match plan {
            PlanNode::Filter { input, predicate } => {
                let optimized_input = Self::combine_consecutive_filters(*input);
                match optimized_input {
                    // Consecutive filters: combine predicates with AND
                    PlanNode::Filter {
                        input: inner_input,
                        predicate: inner_predicate,
                    } => {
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
            PlanNode::Aggregate {
                input,
                group_by,
                aggregates,
            } => PlanNode::Aggregate {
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
            PlanNode::Window {
                input,
                window_type,
                duration,
                slide,
                time_field,
            } => PlanNode::Window {
                input: Box::new(Self::combine_consecutive_filters(*input)),
                window_type,
                duration,
                slide,
                time_field,
            },
            PlanNode::Union { left, right, all } => PlanNode::Union {
                left: Box::new(Self::combine_consecutive_filters(*left)),
                right: Box::new(Self::combine_consecutive_filters(*right)),
                all,
            },
            PlanNode::Intersect { left, right, all } => PlanNode::Intersect {
                left: Box::new(Self::combine_consecutive_filters(*left)),
                right: Box::new(Self::combine_consecutive_filters(*right)),
                all,
            },
            PlanNode::Except { left, right, all } => PlanNode::Except {
                left: Box::new(Self::combine_consecutive_filters(*left)),
                right: Box::new(Self::combine_consecutive_filters(*right)),
                all,
            },
            other => other,
        }
    }

    /// Derive scan pushdown (row filters + column projection) for a query.
    pub fn extract_scan_pushdown(query: &Query) -> ScanPushdown {
        let mut pd = ScanPushdown::default();
        if !query.joins.is_empty() {
            return pd;
        }

        // Row filters: top-level AND conjuncts of the leading WHERE stages.
        for stage in &query.stages {
            let Stage::Where(where_stage) = stage else {
                break;
            };
            let mut conjuncts = Vec::new();
            Self::collect_conjuncts(&where_stage.predicate, &mut conjuncts);
            for c in conjuncts {
                Self::apply_pushdown_conjunct(c, &mut pd);
            }
        }

        pd.core_columns_only = Self::needs_only_core_columns(query);
        pd
    }

    fn collect_conjuncts<'a>(expr: &'a Expr, out: &mut Vec<&'a Expr>) {
        match expr {
            Expr::Binary(bin) if bin.op == BinaryOp::And => {
                Self::collect_conjuncts(&bin.left, out);
                Self::collect_conjuncts(&bin.right, out);
            }
            other => out.push(other),
        }
    }

    fn span_field(expr: &Expr) -> Option<Vec<&str>> {
        match expr {
            Expr::FieldRef(f) if f.parts.first().map(|p| p.as_str()) == Some("span") => {
                Some(f.parts.iter().skip(1).map(|s| s.as_str()).collect())
            }
            _ => None,
        }
    }

    fn string_literal(expr: &Expr) -> Option<&str> {
        match expr {
            Expr::Literal(lit) => match &lit.kind {
                LiteralKind::String(s) => Some(s.as_str()),
                _ => None,
            },
            _ => None,
        }
    }

    fn apply_pushdown_conjunct(expr: &Expr, pd: &mut ScanPushdown) {
        let Expr::Binary(bin) = expr else {
            return;
        };
        // Normalise to (field, op, value) with the field on the left.
        let (field, op, value) = match (Self::span_field(&bin.left), Self::span_field(&bin.right)) {
            (Some(f), None) => (f, bin.op, &bin.right),
            (None, Some(f)) => {
                let flipped = match bin.op {
                    BinaryOp::Lt => BinaryOp::Gt,
                    BinaryOp::Lte => BinaryOp::Gte,
                    BinaryOp::Gt => BinaryOp::Lt,
                    BinaryOp::Gte => BinaryOp::Lte,
                    other => other,
                };
                (f, flipped, &bin.left)
            }
            _ => return,
        };

        match (field.as_slice(), op) {
            (["start_time"], BinaryOp::Gt | BinaryOp::Gte) => {
                if let Some(ts) = Self::evaluate_constant_time(value) {
                    pd.start_time_min = Some(pd.start_time_min.map_or(ts, |t| t.max(ts)));
                }
            }
            (["end_time"], BinaryOp::Gt | BinaryOp::Gte) => {
                if let Some(ts) = Self::evaluate_constant_time(value) {
                    pd.end_time_min = Some(pd.end_time_min.map_or(ts, |t| t.max(ts)));
                }
            }
            (["name"], BinaryOp::Eq) => {
                if let Some(v) = Self::string_literal(value) {
                    pd.name.get_or_insert_with(|| v.to_string());
                }
            }
            (["project"], BinaryOp::Eq) => {
                if let Some(v) = Self::string_literal(value) {
                    pd.project.get_or_insert_with(|| v.to_string());
                }
            }
            (["resource", "service", "name"], BinaryOp::Eq) => {
                if let Some(v) = Self::string_literal(value) {
                    pd.service_name.get_or_insert_with(|| v.to_string());
                }
            }
            (["status"], BinaryOp::Eq) => {
                // span.status renders as "unset", "ok" or "error: <message>";
                // only the first two compare exactly to a status code.
                let code = match Self::string_literal(value) {
                    Some("ok") => Some(1),
                    Some("unset") => Some(0),
                    _ => None,
                };
                if let Some(code) = code {
                    pd.status_code.get_or_insert(code);
                }
            }
            _ => {}
        }
    }

    /// Whether the query can be answered from the core span columns.
    fn needs_only_core_columns(query: &Query) -> bool {
        if !query.ctes.is_empty()
            || !query.let_bindings.is_empty()
            || !query.joins.is_empty()
            || query.set_operation.is_some()
        {
            return false;
        }
        // Rows leave the scan carrying every attribute as a column; only a
        // projection or an aggregation guarantees those columns are dropped.
        let mut shaped = false;
        for stage in &query.stages {
            match stage {
                Stage::Select(_) | Stage::Summarize(_) => shaped = true,
                Stage::Where(_) | Stage::Limit(_) | Stage::Sort(_) | Stage::Having(_) => {}
                _ => return false,
            }
        }
        if !shaped {
            return false;
        }
        // Every field reference anywhere in the query must be a core span
        // field, or not refer to spans at all (aliases of computed columns).
        let Ok(json) = serde_json::to_value(&query.stages) else {
            return false;
        };
        fn walk(v: &serde_json::Value, ok: &mut bool) {
            match v {
                serde_json::Value::Object(map) => {
                    if let Some(serde_json::Value::Array(parts)) = map.get("parts") {
                        let parts: Vec<&str> = parts.iter().filter_map(|p| p.as_str()).collect();
                        let allowed = match parts.as_slice() {
                            ["*", ..] => false,
                            ["span"] => false,
                            ["span", field] => CORE_SPAN_FIELDS.contains(field),
                            ["span", ..] => false,
                            _ => true,
                        };
                        *ok &= allowed;
                    }
                    map.values().for_each(|v| walk(v, ok));
                }
                serde_json::Value::Array(items) => items.iter().for_each(|v| walk(v, ok)),
                _ => {}
            }
        }
        let mut ok = true;
        walk(&json, &mut ok);
        ok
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
                // Check if any projection contains a window function
                let has_window_fn = select_stage
                    .projections
                    .iter()
                    .any(|p| Self::contains_window_function(&p.expr));

                let base_input = if has_window_fn {
                    // Insert WindowFunction node to compute window values
                    PlanNode::WindowFunction {
                        input: Box::new(input),
                        projections: select_stage.projections.clone(),
                    }
                } else {
                    input
                };

                let project = PlanNode::Project {
                    input: Box::new(base_input),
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
            Stage::Anomaly(anomaly_stage) => PlanNode::Anomaly {
                input: Box::new(input),
                field: anomaly_stage.field.clone(),
                threshold: anomaly_stage.threshold,
            },
        }
    }

    /// Check if an expression contains a window function
    fn contains_window_function(expr: &Expr) -> bool {
        match expr {
            Expr::WindowFunction(_) => true,
            Expr::Binary(bin) => {
                Self::contains_window_function(&bin.left)
                    || Self::contains_window_function(&bin.right)
            }
            Expr::Unary(un) => Self::contains_window_function(&un.operand),
            Expr::Call(call) => call.args.iter().any(Self::contains_window_function),
            Expr::Case(case) => {
                case.branches.iter().any(|(c, r)| {
                    Self::contains_window_function(c) || Self::contains_window_function(r)
                }) || case
                    .else_branch
                    .as_ref()
                    .map(|e| Self::contains_window_function(e))
                    .unwrap_or(false)
            }
            Expr::In(in_expr) => {
                Self::contains_window_function(&in_expr.expr)
                    || in_expr.values.iter().any(Self::contains_window_function)
            }
            Expr::IsNull(is_null) => Self::contains_window_function(&is_null.expr),
            Expr::Between(between) => {
                Self::contains_window_function(&between.expr)
                    || Self::contains_window_function(&between.low)
                    || Self::contains_window_function(&between.high)
            }
            Expr::InSubquery(iq) => Self::contains_window_function(&iq.expr),
            _ => false,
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
        let query =
            Parser::parse("from spans() | where span.status = \"error\" | summarize cnt=count()")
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
        let query = Parser::parse("from spans() | summarize cnt=count() by span.service").unwrap();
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
                assert!(
                    time_range.is_none(),
                    "should not extract time range from non-time predicate"
                );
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
                assert!(
                    time_range.is_some(),
                    "should extract time range from mixed predicate"
                );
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

        assert!(
            explain.contains("time_range="),
            "explain should show time_range"
        );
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
            "let slow = span(span.duration_ms > 1000); from traces() | where exists slow",
        )
        .unwrap();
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
             from traces() | where exists slow and exists error",
        )
        .unwrap();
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
        let query = Parser::parse("from traces() | where exists unknown_binding").unwrap();
        let plan = Planner::plan(&query);

        if let PlanNode::Filter { predicate, .. } = &plan.root {
            // Should be expanded to false literal
            if let Expr::Literal(lit) = predicate {
                assert!(matches!(lit.kind, LiteralKind::Bool(false)));
            } else {
                panic!(
                    "expected false literal for unknown binding, got {:?}",
                    predicate
                );
            }
        } else {
            panic!("expected Filter node");
        }
    }

    #[test]
    fn test_plan_let_binding_empty_pattern() {
        // Test that empty span pattern expands to true
        // Note: using 'anyspan' instead of 'any' since 'any' is now a reserved keyword
        let query =
            Parser::parse("let anyspan = span(); from traces() | where exists anyspan").unwrap();
        let plan = Planner::plan(&query);

        if let PlanNode::Filter { predicate, .. } = &plan.root {
            // Should be expanded to true literal (any span exists)
            if let Expr::Literal(lit) = predicate {
                assert!(matches!(lit.kind, LiteralKind::Bool(true)));
            } else {
                panic!(
                    "expected true literal for empty pattern, got {:?}",
                    predicate
                );
            }
        } else {
            panic!("expected Filter node");
        }
    }

    // ============ CTE Inlining Tests ============

    #[test]
    fn test_cte_usage_counting() {
        // Test that we can count CTE references
        let single_use_plan = PlanNode::Filter {
            input: Box::new(PlanNode::CTEScan {
                name: "my_cte".to_string(),
            }),
            predicate: Expr::Literal(Literal::bool(true, crate::lexer::Span::default())),
        };
        let counts = Planner::count_cte_usage(&single_use_plan);
        assert_eq!(counts.get("my_cte"), Some(&1));

        // Test multiple uses
        let multi_use_plan = PlanNode::Join {
            left: Box::new(PlanNode::CTEScan {
                name: "my_cte".to_string(),
            }),
            right: Box::new(PlanNode::CTEScan {
                name: "my_cte".to_string(),
            }),
            join_type: JoinType::Inner,
            condition: None,
        };
        let counts = Planner::count_cte_usage(&multi_use_plan);
        assert_eq!(counts.get("my_cte"), Some(&2));
    }

    #[test]
    fn test_single_use_cte_is_inlined() {
        // Single-use CTE should be inlined
        let query = Parser::parse(
            "WITH error_spans AS (SELECT span.name FROM spans() WHERE span.status = 'error') \
             SELECT * FROM error_spans",
        )
        .unwrap();
        let plan = Planner::plan(&query);

        // The CTE should be marked as inlined
        assert!(
            plan.inlined_ctes.contains("error_spans"),
            "single-use CTE should be inlined, got inlined_ctes={:?}",
            plan.inlined_ctes
        );

        // The plan should NOT contain CTEScan for the inlined CTE
        fn check_no_cte_scan(node: &PlanNode, name: &str) -> bool {
            match node {
                PlanNode::CTEScan { name: cte_name } => cte_name != name,
                PlanNode::Filter { input, .. }
                | PlanNode::Project { input, .. }
                | PlanNode::Limit { input, .. }
                | PlanNode::Sort { input, .. }
                | PlanNode::Distinct { input }
                | PlanNode::Aggregate { input, .. }
                | PlanNode::ToTraces { input }
                | PlanNode::HavingFilter { input, .. }
                | PlanNode::PatternMatch { input, .. }
                | PlanNode::Window { input, .. }
                | PlanNode::Anomaly { input, .. }
                | PlanNode::WindowFunction { input, .. } => check_no_cte_scan(input, name),
                PlanNode::Join { left, right, .. }
                | PlanNode::Union { left, right, .. }
                | PlanNode::Intersect { left, right, .. }
                | PlanNode::Except { left, right, .. } => {
                    check_no_cte_scan(left, name) && check_no_cte_scan(right, name)
                }
                _ => true,
            }
        }

        assert!(
            check_no_cte_scan(&plan.root, "error_spans"),
            "inlined CTE should not appear as CTEScan in plan"
        );
    }

    #[test]
    fn test_multi_use_cte_not_inlined() {
        // Multi-use CTE should NOT be inlined
        let query = Parser::parse(
            "WITH my_cte AS (SELECT span.name FROM spans()) \
             SELECT * FROM my_cte c1 JOIN my_cte c2 ON c1.name = c2.name",
        )
        .unwrap();
        let plan = Planner::plan(&query);

        // The CTE should NOT be marked as inlined
        assert!(
            !plan.inlined_ctes.contains("my_cte"),
            "multi-use CTE should NOT be inlined, got inlined_ctes={:?}",
            plan.inlined_ctes
        );
    }

    #[test]
    fn test_unused_cte_not_inlined() {
        // Unused CTE (0 references) should not be inlined
        let query = Parser::parse(
            "WITH unused_cte AS (SELECT span.name FROM spans()) \
             SELECT * FROM spans()",
        )
        .unwrap();
        let plan = Planner::plan(&query);

        // The unused CTE should NOT be marked as inlined (used 0 times, not 1)
        assert!(
            !plan.inlined_ctes.contains("unused_cte"),
            "unused CTE should NOT be marked as inlined"
        );
    }
}
