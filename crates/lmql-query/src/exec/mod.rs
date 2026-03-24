//! Query execution engine

pub mod context;
pub mod eval;
pub mod operators;
pub mod regex_cache;

pub use context::ExecutionContext;
pub use eval::{reset_eval_cache, Evaluator};
pub use operators::{DistinctOperator, FilterOperator, HashAggregateOperator, HavingFilterOperator, LimitOperator, Operator, PatternMatchOperator, ProjectOperator, SpanScanOperator, ToTracesOperator, TraceScanOperator, WindowOperator};

use lmql_core::{Result, Span, SpanStatus, TraceId};
use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;
use crate::parser::Parser;
use crate::plan::{LogicalPlan, PlanNode, Planner};
use crate::types::TypeChecker;

/// Standard span field names as static strings to avoid repeated allocations.
/// Using Cow<'static, str> allows zero-copy for these common fields.
pub mod fields {
    pub const SPAN_NAME: &str = "span.name";
    pub const SPAN_PROJECT: &str = "span.project";
    pub const SPAN_TRACE_ID: &str = "span.trace_id";
    pub const SPAN_SPAN_ID: &str = "span.span_id";
    pub const SPAN_PARENT_ID: &str = "span.parent_id";
    pub const SPAN_START_TIME: &str = "span.start_time";
    pub const SPAN_END_TIME: &str = "span.end_time";
    pub const SPAN_DURATION_MS: &str = "span.duration_ms";
    pub const SPAN_DURATION_NS: &str = "span.duration_ns";
    pub const SPAN_STATUS: &str = "span.status";
    pub const SPAN_KIND: &str = "span.kind";
    pub const SPAN_SERVICE_NAME: &str = "span.resource.service_name";
    pub const TRACE_TRACE_ID: &str = "trace.trace_id";
    pub const TRACE_SPAN_COUNT: &str = "trace.span_count";
    pub const TRACE_DURATION_MS: &str = "trace.duration_ms";
    pub const TRACE_SERVICE_COUNT: &str = "trace.service_count";
    pub const TRACE_ERROR_COUNT: &str = "trace.error_count";
    pub const TRACE_ROOT_SPAN_NAME: &str = "trace.root_span_name";
    pub const TRACE_ROOT_SERVICE: &str = "trace.root_service";
    pub const INTERNAL_SPAN: &str = "_span";
    pub const INTERNAL_TRACE: &str = "_trace";
}

/// Query result containing output rows
#[derive(Debug)]
pub struct QueryResult {
    /// Output rows (as maps of field name -> value)
    pub rows: Vec<Row>,
    /// Statistics about execution
    pub stats: ExecutionStats,
}

/// A row in the query result.
/// Uses Cow<'static, str> for keys to allow zero-copy for standard field names.
pub type Row = std::collections::HashMap<Cow<'static, str>, Value>;

/// A trace is a collection of spans with the same trace_id
#[derive(Clone, Debug, PartialEq)]
pub struct Trace {
    pub trace_id: TraceId,
    pub spans: Vec<Span>,
    pub root_span: Option<Box<Span>>,
}

impl Trace {
    /// Create a new trace from a collection of spans
    pub fn new(trace_id: TraceId, spans: Vec<Span>) -> Self {
        let root_span = spans
            .iter()
            .find(|s| s.parent_span_id.is_none())
            .cloned()
            .map(Box::new);
        Self {
            trace_id,
            spans,
            root_span,
        }
    }

    /// Get the number of spans in this trace
    pub fn span_count(&self) -> usize {
        self.spans.len()
    }

    /// Get the total duration in milliseconds (from first start to last end)
    pub fn duration_ms(&self) -> i64 {
        let min_start = self.spans.iter().map(|s| s.start_time).min();
        let max_end = self.spans.iter().map(|s| s.end_time).max();
        match (min_start, max_end) {
            (Some(start), Some(end)) => (end - start).num_milliseconds(),
            _ => 0,
        }
    }

    /// Get the number of unique services in this trace
    pub fn service_count(&self) -> usize {
        self.spans
            .iter()
            .filter_map(|s| s.resource.service_name())
            .collect::<HashSet<_>>()
            .len()
    }

    /// Get the number of error spans in this trace
    pub fn error_count(&self) -> usize {
        self.spans
            .iter()
            .filter(|s| matches!(s.status, SpanStatus::Error { .. }))
            .count()
    }

    // ============ Structural Operators Support ============

    /// Find a span by its span_id
    pub fn find_span_by_id(&self, span_id: &lmql_core::SpanId) -> Option<&Span> {
        self.spans.iter().find(|s| &s.context.span_id == span_id)
    }

    /// Check if span_a is the direct parent of span_b
    pub fn is_parent_of(&self, span_a: &Span, span_b: &Span) -> bool {
        if let Some(parent_id) = &span_b.parent_span_id {
            parent_id == &span_a.context.span_id
        } else {
            false
        }
    }

    /// Check if span_a is the direct child of span_b
    pub fn is_child_of(&self, span_a: &Span, span_b: &Span) -> bool {
        self.is_parent_of(span_b, span_a)
    }

    /// Check if span_a is an ancestor (direct or indirect parent) of span_b
    pub fn is_ancestor_of(&self, span_a: &Span, span_b: &Span) -> bool {
        let ancestor_id = &span_a.context.span_id;
        let mut current_id = span_b.parent_span_id.clone();

        // Walk up the tree looking for ancestor
        while let Some(parent_id) = current_id {
            if &parent_id == ancestor_id {
                return true;
            }
            // Find the parent span and get its parent
            if let Some(parent_span) = self.find_span_by_id(&parent_id) {
                current_id = parent_span.parent_span_id.clone();
            } else {
                break;
            }
        }

        false
    }

    /// Check if span_a is a descendant (direct or indirect child) of span_b
    pub fn is_descendant_of(&self, span_a: &Span, span_b: &Span) -> bool {
        self.is_ancestor_of(span_b, span_a)
    }

    /// Get all ancestors of a span (from immediate parent to root)
    pub fn get_ancestors(&self, span: &Span) -> Vec<&Span> {
        let mut ancestors = Vec::new();
        let mut current_id = span.parent_span_id.clone();

        while let Some(parent_id) = current_id {
            if let Some(parent_span) = self.find_span_by_id(&parent_id) {
                ancestors.push(parent_span);
                current_id = parent_span.parent_span_id.clone();
            } else {
                break;
            }
        }

        ancestors
    }

    /// Get all descendants of a span (children, grandchildren, etc.)
    pub fn get_descendants(&self, span: &Span) -> Vec<&Span> {
        let mut descendants = Vec::new();
        let mut to_visit = vec![&span.context.span_id];

        while let Some(parent_id) = to_visit.pop() {
            for child in &self.spans {
                if let Some(child_parent_id) = &child.parent_span_id {
                    if child_parent_id == parent_id {
                        descendants.push(child);
                        to_visit.push(&child.context.span_id);
                    }
                }
            }
        }

        descendants
    }

    /// Get direct children of a span
    pub fn get_children(&self, span: &Span) -> Vec<&Span> {
        self.spans
            .iter()
            .filter(|s| {
                s.parent_span_id
                    .as_ref()
                    .map(|pid| pid == &span.context.span_id)
                    .unwrap_or(false)
            })
            .collect()
    }

    /// Get the parent of a span (if any)
    pub fn get_parent(&self, span: &Span) -> Option<&Span> {
        span.parent_span_id
            .as_ref()
            .and_then(|pid| self.find_span_by_id(pid))
    }
}

/// A value in a row
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    Duration(i64),
    Timestamp(chrono::DateTime<chrono::Utc>),
    /// Full span data
    Span(Box<Span>),
    /// Full trace data (collection of spans)
    Trace(Box<Trace>),
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_string(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Null => write!(f, "null"),
            Value::Bool(b) => write!(f, "{}", b),
            Value::Int(n) => write!(f, "{}", n),
            Value::Float(n) => write!(f, "{}", n),
            Value::String(s) => write!(f, "{}", s),
            Value::Duration(ns) => write!(f, "{}ns", ns),
            Value::Timestamp(ts) => write!(f, "{}", ts),
            Value::Span(span) => write!(f, "<span:{}>", span.name),
            Value::Trace(trace) => write!(f, "<trace:{}>", trace.trace_id),
        }
    }
}

/// Execution statistics
#[derive(Debug, Default)]
pub struct ExecutionStats {
    /// Number of segments scanned
    pub segments_scanned: usize,
    /// Number of segments skipped due to time/project filtering
    pub segments_skipped: usize,
    /// Number of spans processed
    pub spans_processed: usize,
    /// Number of rows output
    pub rows_output: usize,
    /// Execution time in milliseconds
    pub execution_time_ms: u64,
    /// Per-operator profile statistics (when profiling is enabled)
    pub profile: Option<ProfileStats>,
}

/// Profile statistics for detailed query analysis
#[derive(Debug, Clone, Default)]
pub struct ProfileStats {
    /// Per-operator statistics
    pub operators: Vec<OperatorProfile>,
    /// Total rows scanned from storage
    pub total_rows_scanned: usize,
    /// Index hit ratio (0.0 - 1.0)
    pub index_hit_ratio: f64,
}

/// Per-operator profile information
#[derive(Debug, Clone)]
pub struct OperatorProfile {
    /// Operator name
    pub name: String,
    /// Operator type (e.g., "Filter", "Project", "Scan")
    pub operator_type: String,
    /// Number of rows input to this operator
    pub rows_in: usize,
    /// Number of rows output from this operator
    pub rows_out: usize,
    /// Time spent in this operator (milliseconds)
    pub time_ms: f64,
    /// Additional details (e.g., predicate for filters)
    pub details: Option<String>,
}

/// Query executor
pub struct QueryExecutor {
    ctx: Arc<ExecutionContext>,
}

impl QueryExecutor {
    /// Create a new query executor
    pub fn new(ctx: Arc<ExecutionContext>) -> Self {
        Self { ctx }
    }

    /// Execute a query string
    pub async fn execute(&self, query_str: &str) -> Result<QueryResult> {
        self.execute_inner(query_str, false).await
    }

    /// Execute a query string with profiling enabled
    pub async fn execute_with_profile(&self, query_str: &str) -> Result<QueryResult> {
        self.execute_inner(query_str, true).await
    }

    /// Inner execute implementation
    async fn execute_inner(&self, query_str: &str, profile: bool) -> Result<QueryResult> {
        // Reset expression cache for consistent now() values within this query
        reset_eval_cache();

        let start = std::time::Instant::now();

        // Parse the query
        let query = Parser::parse(query_str).map_err(|e| lmql_core::Error::Query {
            reason: e.to_string(),
        })?;

        // Type check
        TypeChecker::check(&query).map_err(|e| lmql_core::Error::Query {
            reason: e.to_string(),
        })?;

        // Plan the query
        let plan = Planner::plan(&query);

        // Execute the plan (with or without profiling)
        let result = if profile {
            self.execute_plan_with_profile(&plan).await?
        } else {
            self.execute_plan(&plan).await?
        };

        let elapsed = start.elapsed();
        let mut stats = result.stats;
        stats.execution_time_ms = elapsed.as_millis() as u64;

        Ok(QueryResult {
            rows: result.rows,
            stats,
        })
    }

    /// Execute a logical plan
    pub async fn execute_plan(&self, plan: &LogicalPlan) -> Result<QueryResult> {
        self.execute_plan_inner(plan, false).await
    }

    /// Execute a logical plan with profiling
    pub async fn execute_plan_with_profile(&self, plan: &LogicalPlan) -> Result<QueryResult> {
        self.execute_plan_inner(plan, true).await
    }

    /// Inner execution with optional profiling
    async fn execute_plan_inner(&self, plan: &LogicalPlan, profile: bool) -> Result<QueryResult> {
        // Reset expression cache for consistent now() values within this query
        reset_eval_cache();

        let mut operator = self.build_operator(&plan.root)?;

        let mut rows = Vec::new();
        let mut stats = ExecutionStats::default();

        // Pull all batches from the operator
        while let Some(batch) = operator.next_batch().await? {
            stats.spans_processed += batch.len();
            rows.extend(batch);
        }

        stats.rows_output = rows.len();
        stats.segments_scanned = operator.segments_scanned();
        stats.segments_skipped = operator.segments_skipped();

        // Collect profile stats if profiling is enabled
        if profile {
            let profile_stats = self.collect_profile(&plan.root, stats.spans_processed, stats.rows_output);
            stats.profile = Some(profile_stats);
        }

        Ok(QueryResult { rows, stats })
    }

    /// Collect profile statistics from the plan
    fn collect_profile(&self, node: &PlanNode, total_rows_in: usize, total_rows_out: usize) -> ProfileStats {
        let mut operators = Vec::new();
        self.collect_operator_profiles(node, &mut operators);

        ProfileStats {
            operators,
            total_rows_scanned: total_rows_in,
            index_hit_ratio: 0.0, // TODO: track actual index hit ratio
        }
    }

    /// Recursively collect operator profiles from plan nodes
    fn collect_operator_profiles(&self, node: &PlanNode, profiles: &mut Vec<OperatorProfile>) {
        match node {
            PlanNode::SpanScan { project, .. } => {
                profiles.push(OperatorProfile {
                    name: "SpanScan".to_string(),
                    operator_type: "Scan".to_string(),
                    rows_in: 0, // Scan has no input
                    rows_out: 0, // Will be updated during execution
                    time_ms: 0.0,
                    details: project.clone(),
                });
            }
            PlanNode::TraceScan { project, .. } => {
                profiles.push(OperatorProfile {
                    name: "TraceScan".to_string(),
                    operator_type: "Scan".to_string(),
                    rows_in: 0,
                    rows_out: 0,
                    time_ms: 0.0,
                    details: project.clone(),
                });
            }
            PlanNode::Filter { input, predicate } => {
                self.collect_operator_profiles(input, profiles);
                profiles.push(OperatorProfile {
                    name: "Filter".to_string(),
                    operator_type: "Filter".to_string(),
                    rows_in: 0,
                    rows_out: 0,
                    time_ms: 0.0,
                    details: Some(format!("{:?}", predicate)),
                });
            }
            PlanNode::Project { input, projections } => {
                self.collect_operator_profiles(input, profiles);
                profiles.push(OperatorProfile {
                    name: "Project".to_string(),
                    operator_type: "Project".to_string(),
                    rows_in: 0,
                    rows_out: 0,
                    time_ms: 0.0,
                    details: Some(format!("{} columns", projections.len())),
                });
            }
            PlanNode::Limit { input, count } => {
                self.collect_operator_profiles(input, profiles);
                profiles.push(OperatorProfile {
                    name: "Limit".to_string(),
                    operator_type: "Limit".to_string(),
                    rows_in: 0,
                    rows_out: 0,
                    time_ms: 0.0,
                    details: Some(format!("limit {}", count)),
                });
            }
            PlanNode::Sort { input, keys } => {
                self.collect_operator_profiles(input, profiles);
                profiles.push(OperatorProfile {
                    name: "Sort".to_string(),
                    operator_type: "Sort".to_string(),
                    rows_in: 0,
                    rows_out: 0,
                    time_ms: 0.0,
                    details: Some(format!("{} keys", keys.len())),
                });
            }
            PlanNode::Aggregate { input, group_by, aggregates } => {
                self.collect_operator_profiles(input, profiles);
                profiles.push(OperatorProfile {
                    name: "Aggregate".to_string(),
                    operator_type: "Aggregate".to_string(),
                    rows_in: 0,
                    rows_out: 0,
                    time_ms: 0.0,
                    details: Some(format!("{} groups, {} aggregates", group_by.len(), aggregates.len())),
                });
            }
            PlanNode::ToTraces { input } => {
                self.collect_operator_profiles(input, profiles);
                profiles.push(OperatorProfile {
                    name: "ToTraces".to_string(),
                    operator_type: "Transform".to_string(),
                    rows_in: 0,
                    rows_out: 0,
                    time_ms: 0.0,
                    details: None,
                });
            }
            PlanNode::Distinct { input } => {
                self.collect_operator_profiles(input, profiles);
                profiles.push(OperatorProfile {
                    name: "Distinct".to_string(),
                    operator_type: "Filter".to_string(),
                    rows_in: 0,
                    rows_out: 0,
                    time_ms: 0.0,
                    details: None,
                });
            }
            PlanNode::HavingFilter { input, predicate } => {
                self.collect_operator_profiles(input, profiles);
                profiles.push(OperatorProfile {
                    name: "HavingFilter".to_string(),
                    operator_type: "Filter".to_string(),
                    rows_in: 0,
                    rows_out: 0,
                    time_ms: 0.0,
                    details: Some(format!("{:?}", predicate)),
                });
            }
            PlanNode::PatternMatch { input, pattern } => {
                self.collect_operator_profiles(input, profiles);
                profiles.push(OperatorProfile {
                    name: "PatternMatch".to_string(),
                    operator_type: "Match".to_string(),
                    rows_in: 0,
                    rows_out: 0,
                    time_ms: 0.0,
                    details: Some(format!("{:?}", pattern)),
                });
            }
            PlanNode::Window { input, window_type, duration, .. } => {
                self.collect_operator_profiles(input, profiles);
                profiles.push(OperatorProfile {
                    name: "Window".to_string(),
                    operator_type: "Window".to_string(),
                    rows_in: 0,
                    rows_out: 0,
                    time_ms: 0.0,
                    details: Some(format!("{:?} {}ns", window_type, duration)),
                });
            }
        }
    }

    /// Build an operator tree from a plan node
    fn build_operator(&self, node: &PlanNode) -> Result<Box<dyn Operator>> {
        match node {
            PlanNode::SpanScan { project, time_range } => {
                Ok(Box::new(SpanScanOperator::new(
                    self.ctx.clone(),
                    project.clone(),
                    time_range.clone(),
                )))
            }
            PlanNode::TraceScan { project, time_range } => {
                Ok(Box::new(TraceScanOperator::new(
                    self.ctx.clone(),
                    project.clone(),
                    time_range.clone(),
                )))
            }
            PlanNode::Filter { input, predicate } => {
                let input_op = self.build_operator(input)?;
                Ok(Box::new(FilterOperator::new(input_op, predicate.clone())))
            }
            PlanNode::Project { input, projections } => {
                let input_op = self.build_operator(input)?;
                Ok(Box::new(ProjectOperator::new(input_op, projections.clone())))
            }
            PlanNode::Limit { input, count } => {
                let input_op = self.build_operator(input)?;
                Ok(Box::new(LimitOperator::new(input_op, *count)))
            }
            PlanNode::Sort { input, keys } => {
                // For Phase 1, we do a simple in-memory sort
                let input_op = self.build_operator(input)?;
                Ok(Box::new(operators::SortOperator::new(input_op, keys.clone())))
            }
            PlanNode::Aggregate {
                input,
                group_by,
                aggregates,
            } => {
                let input_op = self.build_operator(input)?;
                Ok(Box::new(operators::HashAggregateOperator::new(
                    input_op,
                    group_by.clone(),
                    aggregates.clone(),
                )))
            }
            PlanNode::ToTraces { input } => {
                let input_op = self.build_operator(input)?;
                Ok(Box::new(ToTracesOperator::new(input_op)))
            }
            PlanNode::Distinct { input } => {
                let input_op = self.build_operator(input)?;
                Ok(Box::new(DistinctOperator::new(input_op)))
            }
            PlanNode::HavingFilter { input, predicate } => {
                let input_op = self.build_operator(input)?;
                Ok(Box::new(HavingFilterOperator::new(input_op, predicate.clone())))
            }
            PlanNode::PatternMatch { input, pattern } => {
                let input_op = self.build_operator(input)?;
                Ok(Box::new(operators::PatternMatchOperator::new(input_op, pattern.clone())))
            }
            PlanNode::Window {
                input,
                window_type,
                duration,
                slide,
                time_field,
            } => {
                let input_op = self.build_operator(input)?;
                Ok(Box::new(operators::WindowOperator::new(
                    input_op,
                    *window_type,
                    *duration,
                    *slide,
                    time_field.clone(),
                )))
            }
        }
    }
}
