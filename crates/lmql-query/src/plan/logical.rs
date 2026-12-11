//! Logical query plan

use chrono::{DateTime, Duration, Utc};
use lmql_storage::segment_reader::{
    intersect_set, AttrLiteral, AttrMatch, AttrPredicate, CmpOp, I64Range, ScanFilter, StringField,
    StringMatch, StringPattern,
};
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
    /// The query's `now()`: constant times in the plan (pushed-down bounds,
    /// time ranges) were computed with it, and execution pins `now()` to it.
    #[serde(default = "Utc::now")]
    pub now: DateTime<Utc>,
}

impl LogicalPlan {
    pub fn new(root: PlanNode) -> Self {
        Self {
            root,
            inlined_ctes: HashSet::new(),
            now: crate::exec::eval::planning_now(),
        }
    }

    /// Create a new plan with inlined CTEs tracked
    pub fn with_inlined_ctes(root: PlanNode, inlined_ctes: HashSet<String>) -> Self {
        Self {
            root,
            inlined_ctes,
            now: crate::exec::eval::planning_now(),
        }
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
            PlanNode::RecordScan {
                kind,
                project,
                time_range,
            } => {
                output.push_str(&format!("{}RecordScan kind={}", prefix, kind));
                if let Some(p) = project {
                    output.push_str(&format!(" project={}", p));
                }
                if let Some(tr) = time_range {
                    output.push_str(&format!(" time_range=[{}, {}]", tr.start, tr.end));
                }
                output.push('\n');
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
        pushdown: Box<ScanPushdown>,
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
    /// Scan stored records of a kind (`events()`, `metrics()`)
    RecordScan {
        kind: lmql_storage::RecordKind,
        project: Option<String>,
        time_range: Option<TimeRange>,
    },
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
/// aggregation). Time bounds from `now()`/`ago()` are exact because the plan
/// and the evaluator share the query's pinned `now` ([`LogicalPlan::now`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ScanPushdown {
    /// `span.start_time` bounds (inclusive ns)
    #[serde(default)]
    pub start_time: I64Range,
    /// `span.end_time` bounds (inclusive ns)
    #[serde(default)]
    pub end_time: I64Range,
    /// `span.duration_ns` / `span.duration_ms` bounds (inclusive ns)
    #[serde(default)]
    pub duration_ns: I64Range,
    /// `span.project = '...'`
    pub project: Option<String>,
    /// `span.name` IN
    #[serde(default)]
    pub names: Option<Vec<String>>,
    /// Service name IN (every spelling of `service.name`)
    #[serde(default)]
    pub service_names: Option<Vec<String>>,
    /// OTLP status codes the rows may have (0 unset, 1 ok, 2 error)
    #[serde(default)]
    pub status_codes: Option<Vec<u8>>,
    /// `span.attributes.gen_ai.request.model` IN
    #[serde(default)]
    pub request_models: Option<Vec<String>>,
    /// `span.attributes.gen_ai.response.model` IN
    #[serde(default)]
    pub response_models: Option<Vec<String>>,
    /// `span.attributes.gen_ai.usage.input_tokens` bounds
    #[serde(default)]
    pub input_tokens: I64Range,
    /// `span.attributes.gen_ai.usage.output_tokens` bounds
    #[serde(default)]
    pub output_tokens: I64Range,
    /// `span.trace_id` IN (lowercase hex; an empty list matches nothing)
    #[serde(default)]
    pub trace_ids: Option<Vec<String>>,
    /// `span.kind` IN, as OTLP numbers (1 internal .. 5 consumer)
    #[serde(default)]
    pub kinds: Option<Vec<u8>>,
    /// `contains` / `starts_with` / `ends_with` / regex on string columns
    #[serde(default)]
    pub string_matches: Vec<StringMatch>,
    /// Predicates on `span.attributes.<key>`
    #[serde(default)]
    pub attributes: Vec<AttrMatch>,
    /// `or` groups: one alternative of each group must hold
    #[serde(default)]
    pub any_of: Vec<Vec<ScanPushdown>>,
    /// Negations (`!=`, `not in`, `not between`, `not (...)`): rows matching
    /// any of these are dropped. Each inner pushdown matches only rows where
    /// the negated predicate is true, so no row the query keeps is dropped.
    #[serde(default)]
    pub none_of: Vec<ScanPushdown>,
    /// Only the core span columns are needed (no attribute lists, events,
    /// links or media): the query projects or aggregates, and never reads
    /// attributes, resource attributes, events, links or whole spans.
    pub core_columns_only: bool,
}

impl ScanPushdown {
    /// Whether any row predicate is pushed.
    pub fn has_row_filter(&self) -> bool {
        let mut rows_only = self.clone();
        rows_only.core_columns_only = false;
        rows_only != ScanPushdown::default()
    }

    /// The storage-level filter for these predicates.
    pub fn to_scan_filter(&self) -> ScanFilter {
        ScanFilter {
            start_time: self.start_time,
            end_time: self.end_time,
            duration: self.duration_ns,
            project: self.project.clone(),
            service_names: self.service_names.clone(),
            status_codes: self.status_codes.clone(),
            names: self.names.clone(),
            request_models: self.request_models.clone(),
            response_models: self.response_models.clone(),
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            trace_ids: self
                .trace_ids
                .as_ref()
                .map(|ids| ids.iter().filter_map(|h| parse_trace_id_hex(h)).collect()),
            modality: None,
            kinds: self.kinds.clone(),
            string_matches: self.string_matches.clone(),
            attributes: self.attributes.clone(),
            any_of: self
                .any_of
                .iter()
                .map(|group| group.iter().map(ScanPushdown::to_scan_filter).collect())
                .collect(),
            none_of: self
                .none_of
                .iter()
                .map(ScanPushdown::to_scan_filter)
                .collect(),
        }
    }

    /// Human-readable summary for EXPLAIN.
    pub fn describe(&self) -> String {
        let ts = |ns: i64| {
            let t = chrono::TimeZone::timestamp_nanos(&Utc, ns);
            t.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
        };
        let mut parts = Vec::new();
        for (name, r) in [
            ("start_time", &self.start_time),
            ("end_time", &self.end_time),
        ] {
            if let Some(v) = r.min {
                parts.push(format!("{}>={}", name, ts(v)));
            }
            if let Some(v) = r.max {
                parts.push(format!("{}<={}", name, ts(v)));
            }
        }
        for (name, r) in [
            ("duration_ns", &self.duration_ns),
            ("input_tokens", &self.input_tokens),
            ("output_tokens", &self.output_tokens),
        ] {
            if let Some(v) = r.min {
                parts.push(format!("{}>={}", name, v));
            }
            if let Some(v) = r.max {
                parts.push(format!("{}<={}", name, v));
            }
        }
        if let Some(p) = &self.project {
            parts.push(format!("project={}", p));
        }
        let set = |name: &str, values: &Option<Vec<String>>, parts: &mut Vec<String>| {
            if let Some(v) = values {
                parts.push(format!("{} in ({})", name, v.join(", ")));
            }
        };
        set("name", &self.names, &mut parts);
        set("service", &self.service_names, &mut parts);
        if let Some(c) = &self.status_codes {
            let c: Vec<String> = c.iter().map(|c| c.to_string()).collect();
            parts.push(format!("status_code in ({})", c.join(", ")));
        }
        set("request_model", &self.request_models, &mut parts);
        set("response_model", &self.response_models, &mut parts);
        set("trace_id", &self.trace_ids, &mut parts);
        if let Some(k) = &self.kinds {
            let k: Vec<String> = k.iter().map(|k| k.to_string()).collect();
            parts.push(format!("kind in ({})", k.join(", ")));
        }
        parts.extend(self.string_matches.iter().map(StringMatch::describe));
        parts.extend(self.attributes.iter().map(AttrMatch::describe));
        for group in &self.any_of {
            let alts: Vec<String> = group
                .iter()
                .map(|alt| format!("({})", alt.describe().replace(", ", " and ")))
                .collect();
            parts.push(format!("any{{{}}}", alts.join(" or ")));
        }
        for inner in &self.none_of {
            parts.push(format!("not({})", inner.describe().replace(", ", " and ")));
        }
        if self.core_columns_only {
            parts.push("columns=core".to_string());
        }
        parts.join(", ")
    }
}

/// Parse a lowercase 32-digit hex trace id (the form `span.trace_id` takes).
pub fn parse_trace_id_hex(hex: &str) -> Option<lmql_core::TraceId> {
    if hex.len() != 32
        || !hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let mut bytes = [0u8; 16];
    for (i, chunk) in hex.as_bytes().chunks(2).enumerate() {
        let s = std::str::from_utf8(chunk).ok()?;
        bytes[i] = u8::from_str_radix(s, 16).ok()?;
    }
    Some(lmql_core::TraceId::from_bytes(bytes))
}

/// Span fields with a pushdown column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PushField {
    StartTime,
    EndTime,
    DurationNs,
    DurationMs,
    Name,
    Project,
    Service,
    Status,
    TraceId,
    RequestModel,
    ResponseModel,
    InputTokens,
    OutputTokens,
    Kind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusMatch {
    Never,
    Maybe,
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
    "service",
    "service_name",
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

        // Every now()/ago() folded during planning uses one instant, which the
        // plan records so execution evaluates now() identically.
        let now = crate::exec::eval::planning_now();
        crate::exec::eval::with_query_now_sync(now, || {
            let mut plan = Self::plan_with_ctes(query, &cte_names);
            plan.now = now;
            plan
        })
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
                pushdown: Box::new(pushdown),
            },
            SourceKind::Traces => PlanNode::TraceScan {
                project,
                time_range,
            },
            SourceKind::Events | SourceKind::Metrics => PlanNode::RecordScan {
                kind: kind.record_kind().expect("record source"),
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
                } else if let Some(kind) = Self::record_table(name) {
                    // SQL: SELECT ... FROM events / metrics
                    PlanNode::RecordScan {
                        kind,
                        project: None,
                        time_range: None,
                    }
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
                pushdown: Box::default(),
            },
            SourceKind::Traces => PlanNode::TraceScan {
                project: None,
                time_range: None,
            },
            SourceKind::Events | SourceKind::Metrics => PlanNode::RecordScan {
                kind: kind.record_kind().expect("record source"),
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
                } else if let Some(kind) = Self::record_table(name) {
                    // SQL: SELECT ... FROM events / metrics
                    PlanNode::RecordScan {
                        kind,
                        project: None,
                        time_range: None,
                    }
                } else {
                    PlanNode::TableScan { name: name.clone() }
                }
            }
        }
    }

    /// The record kind a built-in table name refers to (`events`, `metrics`)
    fn record_table(name: &str) -> Option<lmql_storage::RecordKind> {
        lmql_storage::RecordKind::ALL
            .into_iter()
            .find(|k| k.as_str().eq_ignore_ascii_case(name))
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
            | PlanNode::TableScan { .. }
            | PlanNode::RecordScan { .. } => {}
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

    fn int_literal(expr: &Expr) -> Option<i64> {
        match expr {
            Expr::Literal(lit) => match &lit.kind {
                LiteralKind::Int(v) => Some(*v),
                _ => None,
            },
            Expr::Unary(un) if un.op == crate::ast::UnaryOp::Neg => {
                Self::int_literal(&un.operand).and_then(|v| v.checked_neg())
            }
            _ => None,
        }
    }

    fn duration_literal(expr: &Expr) -> Option<i64> {
        match expr {
            Expr::Literal(lit) => match &lit.kind {
                LiteralKind::Duration(v) => Some(*v),
                _ => None,
            },
            _ => None,
        }
    }

    /// Which pushdown column a span field path refers to.
    fn pushdown_field(field: &[&str]) -> Option<PushField> {
        Some(match field {
            ["start_time"] => PushField::StartTime,
            ["end_time"] => PushField::EndTime,
            ["duration_ns"] => PushField::DurationNs,
            ["duration_ms"] => PushField::DurationMs,
            ["name"] => PushField::Name,
            ["project"] => PushField::Project,
            ["service"]
            | ["service_name"]
            | ["resource", "service_name"]
            | ["resource", "service", "name"] => PushField::Service,
            ["status"] => PushField::Status,
            ["kind"] => PushField::Kind,
            ["trace_id"] => PushField::TraceId,
            ["attributes", "gen_ai", "request", "model"] => PushField::RequestModel,
            ["attributes", "gen_ai", "response", "model"] => PushField::ResponseModel,
            ["attributes", "gen_ai", "usage", "input_tokens"] => PushField::InputTokens,
            ["attributes", "gen_ai", "usage", "output_tokens"] => PushField::OutputTokens,
            _ => return None,
        })
    }

    /// Status codes whose rendered status (`unset`, `ok`, `error: <msg>`)
    /// can satisfy `pred`. Errors are kept unless `pred` rules out every
    /// error message.
    fn status_codes_where(pred: impl Fn(&str) -> StatusMatch) -> Vec<u8> {
        let mut codes = Vec::new();
        if pred("unset") != StatusMatch::Never {
            codes.push(0);
        }
        if pred("ok") != StatusMatch::Never {
            codes.push(1);
        }
        if pred("error: ") != StatusMatch::Never {
            codes.push(2);
        }
        codes
    }

    /// Status codes a `span.status = lit` comparison can match.
    fn status_eq_codes(lit: &str) -> Vec<u8> {
        match lit {
            "unset" => vec![0],
            "ok" => vec![1],
            s if s.starts_with("error: ") => vec![2],
            _ => vec![],
        }
    }

    /// Status codes a `span.status != lit` comparison can match.
    fn status_neq_codes(lit: &str) -> Vec<u8> {
        match lit {
            "unset" => vec![1, 2],
            "ok" => vec![0, 2],
            _ => vec![0, 1, 2],
        }
    }

    fn push_range(range: &mut I64Range, op: BinaryOp, v: i64) {
        match op {
            BinaryOp::Gt => range.at_least(v.saturating_add(1)),
            BinaryOp::Gte => range.at_least(v),
            BinaryOp::Lt => range.at_most(v.saturating_sub(1)),
            BinaryOp::Lte => range.at_most(v),
            BinaryOp::Eq => {
                range.at_least(v);
                range.at_most(v);
            }
            _ => {}
        }
    }

    /// `duration_ms` is `trunc(duration_ns / 1e6)`: widen each bound to every
    /// nanosecond duration that truncates into range.
    fn push_duration_ms(range: &mut I64Range, op: BinaryOp, ms: i64) {
        const MS: i64 = 1_000_000;
        let lower = |m: i64| m.saturating_sub(1).saturating_mul(MS).saturating_add(1);
        let upper = |m: i64| m.saturating_add(1).saturating_mul(MS).saturating_sub(1);
        match op {
            BinaryOp::Gt => range.at_least(lower(ms.saturating_add(1))),
            BinaryOp::Gte => range.at_least(lower(ms)),
            BinaryOp::Lt => range.at_most(upper(ms.saturating_sub(1))),
            BinaryOp::Lte => range.at_most(upper(ms)),
            BinaryOp::Eq => {
                range.at_least(lower(ms));
                range.at_most(upper(ms));
            }
            _ => {}
        }
    }

    /// Push `field op value` (the field on the left).
    fn push_comparison(field: PushField, op: BinaryOp, value: &Expr, pd: &mut ScanPushdown) {
        let ns = |t: DateTime<Utc>| t.timestamp_nanos_opt();
        match field {
            PushField::StartTime | PushField::EndTime => {
                if let Some(t) = Self::evaluate_constant_time(value).and_then(ns) {
                    let range = if field == PushField::StartTime {
                        &mut pd.start_time
                    } else {
                        &mut pd.end_time
                    };
                    Self::push_range(range, op, t);
                }
            }
            PushField::DurationNs => {
                if let Some(v) = Self::duration_literal(value).or_else(|| Self::int_literal(value))
                {
                    Self::push_range(&mut pd.duration_ns, op, v);
                }
            }
            PushField::DurationMs => {
                if let Some(v) = Self::int_literal(value) {
                    Self::push_duration_ms(&mut pd.duration_ns, op, v);
                }
            }
            PushField::InputTokens | PushField::OutputTokens => {
                if let Some(v) = Self::int_literal(value) {
                    let range = if field == PushField::InputTokens {
                        &mut pd.input_tokens
                    } else {
                        &mut pd.output_tokens
                    };
                    Self::push_range(range, op, v);
                } else if let (BinaryOp::Eq, Some(predicate)) = (op, Self::attribute_eq(value)) {
                    // A float (or other) literal: test the attribute list
                    // and the integer column like any attribute.
                    let key = if field == PushField::InputTokens {
                        "gen_ai.usage.input_tokens"
                    } else {
                        "gen_ai.usage.output_tokens"
                    };
                    pd.attributes.push(AttrMatch::new(key, predicate));
                }
            }
            PushField::Kind => {
                let Some(lit) = Self::string_literal(value) else {
                    return;
                };
                let kinds: Vec<u8> = match op {
                    BinaryOp::Eq => Self::kind_number(lit).into_iter().collect(),
                    BinaryOp::Neq => (1..=5)
                        .filter(|k| Self::kind_number(lit) != Some(*k))
                        .collect(),
                    _ => return,
                };
                intersect_set(&mut pd.kinds, &kinds);
            }
            PushField::Status => {
                let Some(lit) = Self::string_literal(value) else {
                    return;
                };
                let codes = match op {
                    BinaryOp::Eq => Self::status_eq_codes(lit),
                    BinaryOp::Neq => Self::status_neq_codes(lit),
                    _ => return,
                };
                intersect_set(&mut pd.status_codes, &codes);
            }
            _ => {
                if op == BinaryOp::Eq {
                    if let Some(lit) = Self::string_literal(value) {
                        Self::push_in(field, &[lit], pd);
                    }
                }
            }
        }
    }

    /// Push `field IN (values)` for string-valued fields.
    fn push_in(field: PushField, values: &[&str], pd: &mut ScanPushdown) {
        let owned: Vec<String> = values.iter().map(|v| v.to_string()).collect();
        match field {
            PushField::Name => intersect_set(&mut pd.names, &owned),
            PushField::Service => intersect_set(&mut pd.service_names, &owned),
            PushField::RequestModel => intersect_set(&mut pd.request_models, &owned),
            PushField::ResponseModel => intersect_set(&mut pd.response_models, &owned),
            PushField::TraceId => {
                // Ids render as lowercase hex; other literals never match.
                let valid: Vec<String> = owned
                    .into_iter()
                    .filter(|h| parse_trace_id_hex(h).is_some())
                    .collect();
                intersect_set(&mut pd.trace_ids, &valid);
            }
            PushField::Project => {
                // A single project is pushed; IN lists stay in the filter.
                if let [p] = values {
                    pd.project.get_or_insert_with(|| p.to_string());
                }
            }
            PushField::Status => {
                let mut codes = Vec::new();
                for v in values {
                    for c in Self::status_eq_codes(v) {
                        if !codes.contains(&c) {
                            codes.push(c);
                        }
                    }
                }
                intersect_set(&mut pd.status_codes, &codes);
            }
            PushField::Kind => {
                let kinds: Vec<u8> = values.iter().filter_map(|v| Self::kind_number(v)).collect();
                intersect_set(&mut pd.kinds, &kinds);
            }
            _ => {}
        }
    }

    /// OTLP number of a rendered span kind (`span.kind` renders lowercase).
    fn kind_number(rendered: &str) -> Option<u8> {
        Some(match rendered {
            "internal" => 1,
            "server" => 2,
            "client" => 3,
            "producer" => 4,
            "consumer" => 5,
            _ => return None,
        })
    }

    /// The string column a span field path refers to.
    fn string_field(field: &[&str]) -> Option<StringField> {
        Some(match Self::pushdown_field(field)? {
            PushField::Name => StringField::Name,
            PushField::Project => StringField::Project,
            PushField::Service => StringField::Service,
            PushField::RequestModel => StringField::RequestModel,
            PushField::ResponseModel => StringField::ResponseModel,
            _ => return None,
        })
    }

    /// `span.attributes.<key>` without a dedicated pushdown field.
    fn attribute_key(field: &[&str]) -> Option<String> {
        match field {
            ["attributes", rest @ ..]
                if !rest.is_empty() && Self::pushdown_field(field).is_none() =>
            {
                Some(rest.join("."))
            }
            _ => None,
        }
    }

    /// `= literal` on an attribute.
    fn attribute_eq(value: &Expr) -> Option<AttrPredicate> {
        if let Some(v) = Self::int_literal(value) {
            return Some(AttrPredicate::EqInt(v));
        }
        match value {
            Expr::Literal(lit) => match &lit.kind {
                LiteralKind::String(s) => Some(AttrPredicate::EqStr(s.clone())),
                LiteralKind::Float(f) if f.is_finite() => Some(AttrPredicate::EqFloat(*f)),
                LiteralKind::Bool(b) => Some(AttrPredicate::EqBool(*b)),
                _ => None,
            },
            _ => None,
        }
    }

    /// Push a string predicate (`contains`, `starts_with`, `ends_with`,
    /// regex) on a span field, or on `lower(<span field>)`.
    fn push_string_pattern(target: &Expr, pattern: StringPattern, pd: &mut ScanPushdown) {
        if let Some(p) = Self::string_pattern_pushdown(target, pattern) {
            Self::merge_into(pd, p);
        }
    }

    /// A pushdown matching exactly the rows where the string predicate
    /// `pattern` holds on `target` (a string span field or attribute,
    /// possibly under `lower(...)`).
    fn string_pattern_pushdown(target: &Expr, pattern: StringPattern) -> Option<ScanPushdown> {
        let (field, lower) = Self::target_field(target)?;
        let pattern = if lower {
            StringPattern::Lower(Box::new(pattern))
        } else {
            pattern
        };
        let mut pd = ScanPushdown::default();
        match Self::string_field(&field) {
            // Model fields go through the attribute path when an array value
            // (which the engine reads rendered as a string) could match.
            Some(StringField::RequestModel | StringField::ResponseModel)
                if pattern.may_match_rendered_array() =>
            {
                let key = Self::any_attribute_key(&field)?;
                pd.attributes
                    .push(AttrMatch::new(key, AttrPredicate::Pattern(pattern)));
            }
            None => {
                let key = Self::any_attribute_key(&field)?;
                pd.attributes
                    .push(AttrMatch::new(key, AttrPredicate::Pattern(pattern)));
            }
            Some(f) => pd.string_matches.push(StringMatch::new(f, pattern)),
        }
        Some(pd)
    }

    /// Whether a string could be the engine's rendering of an array value.
    fn looks_like_array(s: &str) -> bool {
        s.starts_with('[') && s.ends_with(']')
    }

    /// `span.<field>` or `lower(span.<field>)` (`true` when lowered).
    fn target_field(expr: &Expr) -> Option<(Vec<&str>, bool)> {
        if let Some(f) = Self::span_field(expr) {
            return Some((f, false));
        }
        match expr {
            Expr::Call(call)
                if call.args.len() == 1 && matches!(call.name.as_str(), "lower" | "lowercase") =>
            {
                Self::span_field(&call.args[0]).map(|f| (f, true))
            }
            _ => None,
        }
    }

    /// The attribute key of any `span.attributes.<key>` path (including the
    /// ones with dedicated pushdown columns).
    fn any_attribute_key(field: &[&str]) -> Option<String> {
        match field {
            ["attributes", rest @ ..] if !rest.is_empty() => Some(rest.join(".")),
            _ => None,
        }
    }

    /// An ordering literal for attribute comparisons.
    fn attr_literal(value: &Expr) -> Option<AttrLiteral> {
        if let Some(v) = Self::int_literal(value) {
            return Some(AttrLiteral::Int(v));
        }
        match value {
            Expr::Literal(lit) => match &lit.kind {
                LiteralKind::String(s) => Some(AttrLiteral::Str(s.clone())),
                LiteralKind::Float(f) if f.is_finite() => Some(AttrLiteral::Float(*f)),
                _ => None,
            },
            _ => None,
        }
    }

    fn cmp_op(op: BinaryOp) -> Option<CmpOp> {
        Some(match op {
            BinaryOp::Lt => CmpOp::Lt,
            BinaryOp::Lte => CmpOp::Lte,
            BinaryOp::Gt => CmpOp::Gt,
            BinaryOp::Gte => CmpOp::Gte,
            _ => return None,
        })
    }

    /// AND `other` into `pd`.
    fn merge_into(pd: &mut ScanPushdown, other: ScanPushdown) {
        pd.any_of.push(vec![other]);
    }

    fn and_pushdown(a: ScanPushdown, b: ScanPushdown) -> ScanPushdown {
        ScanPushdown {
            any_of: vec![vec![a], vec![b]],
            ..Default::default()
        }
    }

    fn negation(inner: ScanPushdown) -> Option<ScanPushdown> {
        inner.has_row_filter().then(|| ScanPushdown {
            none_of: vec![inner],
            ..Default::default()
        })
    }

    /// `(field, lowered, op, value)` of a comparison with a span field (or
    /// `lower(span field)`) on one side, the field moved to the left.
    fn split_comparison(bin: &BinaryExpr) -> Option<(Vec<&str>, bool, BinaryOp, &Expr)> {
        match (
            Self::target_field(&bin.left),
            Self::target_field(&bin.right),
        ) {
            (Some((f, lower)), None) => Some((f, lower, bin.op, &bin.right)),
            (None, Some((f, lower))) => {
                let flipped = match bin.op {
                    BinaryOp::Lt => BinaryOp::Gt,
                    BinaryOp::Lte => BinaryOp::Gte,
                    BinaryOp::Gt => BinaryOp::Lt,
                    BinaryOp::Gte => BinaryOp::Lte,
                    other => other,
                };
                Some((f, lower, flipped, &bin.left))
            }
            _ => None,
        }
    }

    /// A pushdown matching exactly the rows where `field = value` is true
    /// (`None` when that is not expressible).
    fn exact_eq(field: &[&str], lower: bool, value: &Expr) -> Option<ScanPushdown> {
        if lower {
            let lit = Self::string_literal(value)?;
            let target_pd = Self::string_pattern_pushdown_for_field(
                field,
                StringPattern::Lower(Box::new(StringPattern::Equals(lit.to_string()))),
            )?;
            return Some(target_pd);
        }
        let mut pd = ScanPushdown::default();
        if let Some(key) = Self::any_attribute_key(field) {
            pd.attributes
                .push(AttrMatch::new(key, Self::attribute_eq(value)?));
            return Some(pd);
        }
        const MS: i64 = 1_000_000;
        match Self::pushdown_field(field)? {
            f
            @ (PushField::Name | PushField::Project | PushField::Service | PushField::TraceId) => {
                let lit = Self::string_literal(value)?;
                Self::push_in(f, &[lit], &mut pd);
            }
            PushField::Kind => {
                let lit = Self::string_literal(value)?;
                pd.kinds = Some(Self::kind_number(lit).into_iter().collect());
            }
            PushField::Status => match Self::string_literal(value)? {
                "unset" => pd.status_codes = Some(vec![0]),
                "ok" => pd.status_codes = Some(vec![1]),
                _ => return None,
            },
            PushField::StartTime | PushField::EndTime => {
                let t = Self::evaluate_constant_time(value)?.timestamp_nanos_opt()?;
                let range = I64Range {
                    min: Some(t),
                    max: Some(t),
                };
                if Self::pushdown_field(field)? == PushField::StartTime {
                    pd.start_time = range;
                } else {
                    pd.end_time = range;
                }
            }
            PushField::DurationNs => {
                let v = Self::duration_literal(value).or_else(|| Self::int_literal(value))?;
                pd.duration_ns = I64Range {
                    min: Some(v),
                    max: Some(v),
                };
            }
            PushField::DurationMs => {
                // Whole milliseconds of a non-negative duration.
                let m = Self::int_literal(value).filter(|m| *m >= 1)?;
                pd.duration_ns = I64Range {
                    min: Some(m.checked_mul(MS)?),
                    max: Some(m.checked_add(1)?.checked_mul(MS)? - 1),
                };
            }
            // Attribute-backed fields are handled above.
            _ => return None,
        }
        Some(pd)
    }

    fn string_pattern_pushdown_for_field(
        field: &[&str],
        pattern: StringPattern,
    ) -> Option<ScanPushdown> {
        let mut pd = ScanPushdown::default();
        match Self::string_field(field) {
            Some(StringField::RequestModel | StringField::ResponseModel)
                if pattern.may_match_rendered_array() =>
            {
                let key = Self::any_attribute_key(field)?;
                pd.attributes
                    .push(AttrMatch::new(key, AttrPredicate::Pattern(pattern)));
            }
            None => {
                let key = Self::any_attribute_key(field)?;
                pd.attributes
                    .push(AttrMatch::new(key, AttrPredicate::Pattern(pattern)));
            }
            Some(f) => pd.string_matches.push(StringMatch::new(f, pattern)),
        }
        Some(pd)
    }

    /// A pushdown matching exactly the rows where `field op value` is true
    /// for an ordering `op`.
    fn exact_cmp(field: &[&str], op: BinaryOp, value: &Expr) -> Option<ScanPushdown> {
        let mut pd = ScanPushdown::default();
        if let Some(key) = Self::any_attribute_key(field) {
            let lit = Self::attr_literal(value)?;
            pd.attributes.push(AttrMatch::new(
                key,
                AttrPredicate::Cmp(Self::cmp_op(op)?, lit),
            ));
            return Some(pd);
        }
        Self::cmp_op(op)?;
        match Self::pushdown_field(field)? {
            f @ (PushField::StartTime | PushField::EndTime) => {
                Self::evaluate_constant_time(value)?.timestamp_nanos_opt()?;
                Self::push_comparison(f, op, value, &mut pd);
            }
            PushField::DurationNs => {
                Self::duration_literal(value).or_else(|| Self::int_literal(value))?;
                Self::push_comparison(PushField::DurationNs, op, value, &mut pd);
            }
            _ => return None,
        }
        Some(pd)
    }

    /// Whether `expr` always evaluates to a boolean (never null), so that
    /// "not true" means "false".
    fn never_null(expr: &Expr) -> bool {
        match expr {
            Expr::Binary(bin) => matches!(
                bin.op,
                BinaryOp::Eq
                    | BinaryOp::Neq
                    | BinaryOp::Lt
                    | BinaryOp::Lte
                    | BinaryOp::Gt
                    | BinaryOp::Gte
                    | BinaryOp::Matches
                    | BinaryOp::And
                    | BinaryOp::Or
            ),
            Expr::In(_) | Expr::Between(_) => true,
            Expr::Unary(un) => un.op == crate::ast::UnaryOp::Not && Self::never_null(&un.operand),
            Expr::Call(call) => {
                call.args.len() == 2
                    && matches!(
                        call.name.as_str(),
                        "contains" | "starts_with" | "ends_with" | "regex_match"
                    )
            }
            _ => false,
        }
    }

    /// The superset pushdown of a single predicate.
    fn superset_pushdown(expr: &Expr) -> ScanPushdown {
        let mut pd = ScanPushdown::default();
        let mut conjuncts = Vec::new();
        Self::collect_conjuncts(expr, &mut conjuncts);
        for c in conjuncts {
            Self::apply_pushdown_conjunct(c, &mut pd);
        }
        pd
    }

    /// A pushdown matching only rows where `expr` is true (a subset of
    /// them; `None` when nothing useful is expressible). Negations push
    /// "none of" such a subset.
    fn subset_pushdown(expr: &Expr) -> Option<ScanPushdown> {
        let pd = match expr {
            Expr::Binary(bin) if bin.op == BinaryOp::And => Self::and_pushdown(
                Self::subset_pushdown(&bin.left)?,
                Self::subset_pushdown(&bin.right)?,
            ),
            Expr::Binary(bin) if bin.op == BinaryOp::Or => {
                let mut disjuncts = Vec::new();
                Self::collect_disjuncts(expr, &mut disjuncts);
                let alternatives = disjuncts
                    .into_iter()
                    .map(Self::subset_pushdown)
                    .collect::<Option<Vec<_>>>()?;
                ScanPushdown {
                    any_of: vec![alternatives],
                    ..Default::default()
                }
            }
            Expr::Binary(bin) if bin.op == BinaryOp::Matches => {
                let re = Self::string_literal(&bin.right)?;
                Self::string_pattern_pushdown(&bin.left, StringPattern::Regex(re.to_string()))?
            }
            Expr::Binary(bin) => {
                let (field, lower, op, value) = Self::split_comparison(bin)?;
                match op {
                    BinaryOp::Eq => Self::exact_eq(&field, lower, value)?,
                    // `!=` is `not (=)`, and `=` is never null.
                    BinaryOp::Neq => {
                        let mut eq = ScanPushdown::default();
                        Self::push_field_comparison(&field, lower, BinaryOp::Eq, value, &mut eq);
                        Self::negation(eq)?
                    }
                    _ if lower => return None,
                    _ => Self::exact_cmp(&field, op, value)?,
                }
            }
            Expr::In(in_expr) => {
                let (field, lower) = Self::target_field(&in_expr.expr)?;
                if in_expr.negated {
                    // Rows where every `=` is provably false.
                    let mut pd = ScanPushdown::default();
                    for v in &in_expr.values {
                        let mut eq = ScanPushdown::default();
                        Self::push_field_comparison(&field, lower, BinaryOp::Eq, v, &mut eq);
                        pd.none_of.push(eq.has_row_filter().then_some(eq)?);
                    }
                    pd
                } else {
                    let alternatives = in_expr
                        .values
                        .iter()
                        .map(|v| Self::exact_eq(&field, lower, v))
                        .collect::<Option<Vec<_>>>()?;
                    ScanPushdown {
                        any_of: vec![alternatives],
                        ..Default::default()
                    }
                }
            }
            Expr::Between(between) => {
                let field = Self::span_field(&between.expr)?;
                if between.negated {
                    let mut range = ScanPushdown::default();
                    Self::push_field_comparison(
                        &field,
                        false,
                        BinaryOp::Gte,
                        &between.low,
                        &mut range,
                    );
                    Self::push_field_comparison(
                        &field,
                        false,
                        BinaryOp::Lte,
                        &between.high,
                        &mut range,
                    );
                    Self::negation(range)?
                } else {
                    Self::and_pushdown(
                        Self::exact_cmp(&field, BinaryOp::Gte, &between.low)?,
                        Self::exact_cmp(&field, BinaryOp::Lte, &between.high)?,
                    )
                }
            }
            Expr::Unary(un) if un.op == crate::ast::UnaryOp::Not => {
                if !Self::never_null(&un.operand) {
                    return None;
                }
                Self::negation(Self::superset_pushdown(&un.operand))?
            }
            Expr::Call(call) if call.args.len() == 2 => {
                let arg = Self::string_literal(&call.args[1])?.to_string();
                let pattern = match call.name.as_str() {
                    "contains" => StringPattern::Contains(arg),
                    "starts_with" => StringPattern::StartsWith(arg),
                    "ends_with" => StringPattern::EndsWith(arg),
                    "regex_match" => StringPattern::Regex(arg),
                    _ => return None,
                };
                if Self::target_field(&call.args[0]).and_then(|(f, _)| Self::pushdown_field(&f))
                    == Some(PushField::Status)
                {
                    return None;
                }
                Self::string_pattern_pushdown(&call.args[0], pattern)?
            }
            _ => return None,
        };
        pd.has_row_filter().then_some(pd)
    }

    /// Push `field op value` (superset), for any span field or attribute.
    fn push_field_comparison(
        field: &[&str],
        lower: bool,
        op: BinaryOp,
        value: &Expr,
        pd: &mut ScanPushdown,
    ) {
        if lower {
            // lower(x) = 'v' and lower(x) != 'v' are exact string tests.
            let Some(lit) = Self::string_literal(value) else {
                return;
            };
            let Some(eq) = Self::string_pattern_pushdown_for_field(
                field,
                StringPattern::Lower(Box::new(StringPattern::Equals(lit.to_string()))),
            ) else {
                return;
            };
            match op {
                BinaryOp::Eq => Self::merge_into(pd, eq),
                BinaryOp::Neq => pd.none_of.push(eq),
                _ => {}
            }
            return;
        }
        let pushed = Self::pushdown_field(field);
        // `!=`: drop the rows where `=` provably holds (status and kind use
        // their code sets below).
        if op == BinaryOp::Neq && !matches!(pushed, Some(PushField::Status | PushField::Kind)) {
            if let Some(eq) = Self::exact_eq(field, false, value) {
                pd.none_of.push(eq);
            }
            return;
        }
        if let Some(pf) = pushed {
            let attr_backed = matches!(
                pf,
                PushField::RequestModel
                    | PushField::ResponseModel
                    | PushField::InputTokens
                    | PushField::OutputTokens
            );
            if attr_backed && Self::cmp_op(op).is_some() && Self::int_literal(value).is_none() {
                // Ordering against a string or float literal: an attribute
                // comparison (the token columns only hold integers).
                if let Some(p) = Self::exact_cmp(field, op, value) {
                    Self::merge_into(pd, p);
                }
                return;
            }
            if matches!(pf, PushField::RequestModel | PushField::ResponseModel)
                && op == BinaryOp::Eq
                && Self::string_literal(value).is_none_or(Self::looks_like_array)
            {
                if let Some(p) = Self::exact_eq(field, false, value) {
                    Self::merge_into(pd, p);
                }
                return;
            }
            Self::push_comparison(pf, op, value, pd);
        } else if let Some(key) = Self::attribute_key(field) {
            match op {
                BinaryOp::Eq => {
                    if let Some(predicate) = Self::attribute_eq(value) {
                        pd.attributes.push(AttrMatch::new(key, predicate));
                    }
                }
                _ => {
                    if let Some(p) = Self::exact_cmp(field, op, value) {
                        Self::merge_into(pd, p);
                    }
                }
            }
        }
    }

    fn collect_disjuncts<'a>(expr: &'a Expr, out: &mut Vec<&'a Expr>) {
        match expr {
            Expr::Binary(bin) if bin.op == BinaryOp::Or => {
                Self::collect_disjuncts(&bin.left, out);
                Self::collect_disjuncts(&bin.right, out);
            }
            other => out.push(other),
        }
    }

    /// Push an `or` as a group of alternatives. Every alternative must push
    /// something; otherwise the disjunction constrains nothing the scan can
    /// use.
    fn push_disjunction(expr: &Expr, pd: &mut ScanPushdown) {
        let mut disjuncts = Vec::new();
        Self::collect_disjuncts(expr, &mut disjuncts);
        let mut alternatives = Vec::with_capacity(disjuncts.len());
        for d in disjuncts {
            let mut alt = ScanPushdown::default();
            let mut conjuncts = Vec::new();
            Self::collect_conjuncts(d, &mut conjuncts);
            for c in conjuncts {
                Self::apply_pushdown_conjunct(c, &mut alt);
            }
            if !alt.has_row_filter() {
                return;
            }
            alternatives.push(alt);
        }
        pd.any_of.push(alternatives);
    }

    fn apply_pushdown_conjunct(expr: &Expr, pd: &mut ScanPushdown) {
        match expr {
            Expr::Binary(bin) if bin.op == BinaryOp::Or => Self::push_disjunction(expr, pd),
            Expr::Binary(bin) if bin.op == BinaryOp::Matches => {
                if let Some(re) = Self::string_literal(&bin.right) {
                    Self::push_string_pattern(&bin.left, StringPattern::Regex(re.to_string()), pd);
                }
            }
            Expr::Binary(bin) => {
                // Normalise to (field, op, value) with the field on the left.
                if let Some((field, lower, op, value)) = Self::split_comparison(bin) {
                    Self::push_field_comparison(&field, lower, op, value, pd);
                }
            }
            Expr::In(in_expr) if Self::span_field(&in_expr.expr).is_none() => {
                // lower(x) in (...) / not in (...): exact string tests.
                let Some((field, true)) = Self::target_field(&in_expr.expr) else {
                    return;
                };
                if in_expr.negated {
                    for v in &in_expr.values {
                        if let Some(eq) = Self::exact_eq(&field, true, v) {
                            pd.none_of.push(eq);
                        }
                    }
                } else {
                    let alternatives = in_expr
                        .values
                        .iter()
                        .map(|v| Self::exact_eq(&field, true, v))
                        .collect::<Option<Vec<_>>>();
                    if let Some(alternatives) = alternatives.filter(|a| !a.is_empty()) {
                        pd.any_of.push(alternatives);
                    }
                }
            }
            Expr::In(in_expr) => {
                let span_field = Self::span_field(&in_expr.expr);
                if let (Some(key), false) = (
                    span_field.as_deref().and_then(Self::attribute_key),
                    in_expr.negated,
                ) {
                    // attributes.k IN (a, b): one alternative per value.
                    let alternatives: Option<Vec<ScanPushdown>> = in_expr
                        .values
                        .iter()
                        .map(|v| {
                            Self::attribute_eq(v).map(|p| ScanPushdown {
                                attributes: vec![AttrMatch::new(key.clone(), p)],
                                ..Default::default()
                            })
                        })
                        .collect();
                    if let Some(alternatives) = alternatives.filter(|a| !a.is_empty()) {
                        pd.any_of.push(alternatives);
                    }
                    return;
                }
                if in_expr.negated
                    && !matches!(
                        span_field.as_deref().and_then(Self::pushdown_field),
                        Some(PushField::Kind | PushField::Status)
                    )
                {
                    // NOT IN holds when no `=` does (also for nulls): drop the
                    // rows where one provably holds.
                    let Some(field) = span_field else {
                        return;
                    };
                    for v in &in_expr.values {
                        if let Some(eq) = Self::exact_eq(&field, false, v) {
                            pd.none_of.push(eq);
                        }
                    }
                    return;
                }
                if !in_expr.negated
                    && matches!(
                        span_field.as_deref().and_then(Self::pushdown_field),
                        Some(PushField::RequestModel | PushField::ResponseModel)
                    )
                    && !in_expr.values.iter().all(|v| {
                        Self::string_literal(v).is_some_and(|v| !Self::looks_like_array(v))
                    })
                {
                    // Through the attribute path (arrays render as strings).
                    let Some(field) = span_field else {
                        return;
                    };
                    let alternatives = in_expr
                        .values
                        .iter()
                        .map(|v| Self::exact_eq(&field, false, v))
                        .collect::<Option<Vec<_>>>();
                    if let Some(alternatives) = alternatives.filter(|a| !a.is_empty()) {
                        pd.any_of.push(alternatives);
                    }
                    return;
                }
                let Some(field) = span_field.and_then(|f| Self::pushdown_field(&f)) else {
                    return;
                };
                let values: Option<Vec<&str>> =
                    in_expr.values.iter().map(Self::string_literal).collect();
                let Some(values) = values else {
                    return;
                };
                if !in_expr.negated {
                    Self::push_in(field, &values, pd);
                } else if field == PushField::Kind {
                    let kinds: Vec<u8> = (1..=5)
                        .filter(|k| !values.iter().any(|v| Self::kind_number(v) == Some(*k)))
                        .collect();
                    intersect_set(&mut pd.kinds, &kinds);
                } else if field == PushField::Status {
                    // NOT IN removes a code only when every rendering of
                    // it is listed (`unset`, `ok`); errors always remain.
                    let codes: Vec<u8> = [0u8, 1, 2]
                        .into_iter()
                        .filter(|c| match c {
                            0 => !values.contains(&"unset"),
                            1 => !values.contains(&"ok"),
                            _ => true,
                        })
                        .collect();
                    intersect_set(&mut pd.status_codes, &codes);
                }
            }
            Expr::Between(between) if !between.negated => {
                let Some(field) = Self::span_field(&between.expr) else {
                    return;
                };
                Self::push_field_comparison(&field, false, BinaryOp::Gte, &between.low, pd);
                Self::push_field_comparison(&field, false, BinaryOp::Lte, &between.high, pd);
            }
            Expr::Between(between) => {
                // not between: drop the rows provably in range.
                let Some(field) = Self::span_field(&between.expr) else {
                    return;
                };
                if let (Some(low), Some(high)) = (
                    Self::exact_cmp(&field, BinaryOp::Gte, &between.low),
                    Self::exact_cmp(&field, BinaryOp::Lte, &between.high),
                ) {
                    pd.none_of.push(Self::and_pushdown(low, high));
                }
            }
            Expr::Unary(un) if un.op == crate::ast::UnaryOp::Not => {
                // not (span.status = 'x')  ==  span.status != 'x'
                if let Expr::Binary(bin) = &un.operand {
                    if bin.op == BinaryOp::Eq {
                        if let Some((f, false, _, v)) = Self::split_comparison(bin) {
                            if let Some(f @ (PushField::Status | PushField::Kind)) =
                                Self::pushdown_field(&f)
                            {
                                Self::push_comparison(f, BinaryOp::Neq, v, pd);
                                return;
                            }
                        }
                    }
                }
                // not E: drop the rows where E provably holds.
                if Self::never_null(&un.operand) {
                    if let Some(inner) = Self::subset_pushdown(&un.operand) {
                        pd.none_of.push(inner);
                    }
                }
            }
            Expr::Call(call) if call.name == "starts_with" && call.args.len() == 2 => {
                // starts_with(span.status, 'error') keeps only matching codes.
                let is_status = Self::span_field(&call.args[0])
                    .and_then(|f| Self::pushdown_field(&f))
                    == Some(PushField::Status);
                if let (true, Some(prefix)) = (is_status, Self::string_literal(&call.args[1])) {
                    let codes = Self::status_codes_where(|rendered| {
                        if rendered == "error: " {
                            // "error: <msg>" starts with `prefix` for some message
                            // iff one is a prefix of the other.
                            if rendered.starts_with(prefix) || prefix.starts_with(rendered) {
                                StatusMatch::Maybe
                            } else {
                                StatusMatch::Never
                            }
                        } else if rendered.starts_with(prefix) {
                            StatusMatch::Maybe
                        } else {
                            StatusMatch::Never
                        }
                    });
                    intersect_set(&mut pd.status_codes, &codes);
                } else if let Some(prefix) = Self::string_literal(&call.args[1]) {
                    Self::push_string_pattern(
                        &call.args[0],
                        StringPattern::StartsWith(prefix.to_string()),
                        pd,
                    );
                }
            }
            Expr::Call(call)
                if call.args.len() == 2
                    && matches!(call.name.as_str(), "contains" | "ends_with" | "regex_match") =>
            {
                let Some(arg) = Self::string_literal(&call.args[1]) else {
                    return;
                };
                let pattern = match call.name.as_str() {
                    "contains" => StringPattern::Contains(arg.to_string()),
                    "ends_with" => StringPattern::EndsWith(arg.to_string()),
                    _ => StringPattern::Regex(arg.to_string()),
                };
                Self::push_string_pattern(&call.args[0], pattern, pd);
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
                            ["span", "resource", "service_name"]
                            | ["span", "resource", "service", "name"] => true,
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
                ["span", "start_time"]
                    | ["span", "end_time"]
                    | ["trace", "start_time"]
                    | ["event", "time"]
                    | ["metric", "time"]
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
                    "now" if call.args.is_empty() => Some(crate::exec::eval::planning_now()),
                    "ago" if call.args.len() == 1 => {
                        // Extract duration from first argument
                        if let Expr::Literal(lit) = &call.args[0] {
                            if let LiteralKind::Duration(nanos) = &lit.kind {
                                let duration = Duration::nanoseconds(*nanos);
                                return Some(crate::exec::eval::planning_now() - duration);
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
