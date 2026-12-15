//! Query execution engine

pub mod context;
pub mod diff;
pub mod eval;
pub mod file_access;
pub mod operators;
pub mod regex_cache;
pub mod subquery;

pub use context::{ExecutionContext, ProjectScope};
pub use diff::DiffExecutor;
pub use eval::{reset_eval_cache, Evaluator};
pub use file_access::FileSourcePolicy;
pub use operators::{
    compare_values, CTEContext, CTEScanOperator, CsvScanOperator, DistinctOperator, FilterOperator,
    HashAggregateOperator, HashJoinOperator, HavingFilterOperator, HotScanOperator, LimitOperator,
    NestedLoopJoinOperator, Operator, OperatorStats, ParquetScanOperator, PatternMatchOperator,
    ProjectOperator, SpanScanOperator, TableScanOperator, ToTracesOperator, TraceScanOperator,
    UnifiedScanOperator, VortexScanOperator, WindowOperator,
};

use crate::parser::{Parser, QueryOrDiff};
use crate::plan::{LogicalPlan, PlanNode, Planner};
use crate::types::TypeChecker;
use lmql_core::{Result, Span, SpanStatus, TraceId};
use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::RwLock;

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
        let mut current_id = span_b.parent_span_id;

        // Walk up the tree looking for ancestor
        while let Some(parent_id) = current_id {
            if &parent_id == ancestor_id {
                return true;
            }
            // Find the parent span and get its parent
            if let Some(parent_span) = self.find_span_by_id(&parent_id) {
                current_id = parent_span.parent_span_id;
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
        let mut current_id = span.parent_span_id;

        while let Some(parent_id) = current_id {
            if let Some(parent_span) = self.find_span_by_id(&parent_id) {
                ancestors.push(parent_span);
                current_id = parent_span.parent_span_id;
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

    /// Convert an AST literal to a Value
    pub fn from_literal(lit: &crate::ast::Literal) -> Value {
        use crate::ast::LiteralKind;
        match &lit.kind {
            LiteralKind::Int(n) => Value::Int(*n),
            LiteralKind::Float(f) => Value::Float(*f),
            LiteralKind::String(s) => Value::String(s.clone()),
            LiteralKind::Bool(b) => Value::Bool(*b),
            LiteralKind::Null => Value::Null,
            LiteralKind::Duration(ns) => Value::Duration(*ns),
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
    /// CTE context for storing materialized CTE results
    cte_context: Arc<RwLock<CTEContext>>,
}

impl QueryExecutor {
    /// Create a new query executor
    pub fn new(ctx: Arc<ExecutionContext>) -> Self {
        Self {
            ctx,
            cte_context: Arc::new(RwLock::new(CTEContext::new())),
        }
    }

    /// An executor over the same storage whose queries may only read the
    /// projects of `scope` (None: unrestricted).
    pub fn scoped(&self, scope: Option<ProjectScope>) -> Self {
        Self::new(Arc::new(
            self.ctx.as_ref().clone().with_project_scope(scope),
        ))
    }

    /// The project scope of this executor's queries.
    pub fn project_scope(&self) -> Option<&ProjectScope> {
        self.ctx.project_scope.as_ref()
    }

    /// The project a source reads under this executor's scope.
    fn scoped_project(&self, project: &Option<String>) -> Result<Option<String>> {
        match &self.ctx.project_scope {
            None => Ok(project.clone()),
            Some(scope) => scope.resolve(project.as_deref()).map(Some),
        }
    }

    /// Scoped queries may not read files or registered tables.
    fn deny_unscoped_source(&self, what: &str) -> Result<()> {
        if self.ctx.project_scope.is_some() {
            return Err(lmql_core::Error::PermissionDenied {
                reason: format!("{} sources need an unrestricted (admin) key", what),
            });
        }
        Ok(())
    }

    /// Execute a query string
    pub async fn execute(&self, query_str: &str) -> Result<QueryResult> {
        self.execute_inner(query_str, false).await
    }

    /// Execute a query string with profiling enabled
    pub async fn execute_with_profile(&self, query_str: &str) -> Result<QueryResult> {
        self.execute_inner(query_str, true).await
    }

    /// Execute a Query AST directly
    pub async fn execute_query(&self, query: &crate::ast::Query) -> Result<QueryResult> {
        eval::with_query_now(eval::planning_now(), self.execute_query_inner(query)).await
    }

    async fn execute_query_inner(&self, query: &crate::ast::Query) -> Result<QueryResult> {
        // Reset expression cache for consistent now() values within this query
        reset_eval_cache();

        // Reset subquery cache
        subquery::reset_subquery_cache();

        let start = std::time::Instant::now();

        // Type check
        TypeChecker::check(query).map_err(|e| lmql_core::Error::Query {
            reason: e.to_string(),
        })?;

        // Plan the query (this determines which CTEs can be inlined)
        let plan = Planner::plan(query);

        // Materialize CTEs before execution (skip inlined ones)
        self.materialize_ctes(&query.ctes, &plan.inlined_ctes)
            .await?;

        // Pre-execute subqueries and cache results
        self.execute_subqueries(query).await?;

        // Execute the plan
        let result = self.execute_plan(&plan).await?;

        let elapsed = start.elapsed();
        let mut stats = result.stats;
        stats.execution_time_ms = elapsed.as_millis() as u64;

        Ok(QueryResult {
            rows: result.rows,
            stats,
        })
    }

    /// Materialize CTEs by executing each CTE query and storing results
    /// CTEs that were inlined into the plan are skipped.
    async fn materialize_ctes(
        &self,
        ctes: &[crate::ast::Cte],
        inlined_ctes: &std::collections::HashSet<String>,
    ) -> Result<()> {
        // Clear any previous CTE results
        {
            let mut ctx = self.cte_context.write().await;
            *ctx = CTEContext::new();
        }

        for cte in ctes {
            // Skip CTEs that were inlined into the plan
            if inlined_ctes.contains(&cte.name) {
                tracing::debug!("Skipping materialization of inlined CTE '{}'", cte.name);
                continue;
            }

            // Parse the CTE query from JSON
            let cte_query: crate::ast::Query = serde_json::from_value(cte.query_json.clone())
                .map_err(|e| lmql_core::Error::Query {
                    reason: format!("failed to parse CTE query: {}", e),
                })?;

            if cte.recursive {
                // Handle recursive CTE
                self.materialize_recursive_cte(&cte.name, &cte_query)
                    .await?;
            } else {
                // Non-recursive CTE: execute once and store
                let plan = Planner::plan(&cte_query);
                let mut operator = self.build_operator(&plan.root)?;

                let mut all_rows = Vec::new();
                while let Some(batch) = operator.next_batch().await? {
                    all_rows.extend(batch);
                }

                let mut ctx = self.cte_context.write().await;
                ctx.store(cte.name.clone(), all_rows);
            }
        }

        Ok(())
    }

    /// Execute a recursive CTE using iterative fixpoint computation
    ///
    /// Algorithm:
    /// 1. Execute anchor term -> working_table, result_table
    /// 2. Loop until working_table empty or max_iterations:
    ///    a. Store working_table in CTE context (so recursive term can read it)
    ///    b. Execute recursive term -> new_rows
    ///    c. working_table = new_rows, result_table += new_rows
    /// 3. Store final result_table in CTE context
    async fn materialize_recursive_cte(&self, name: &str, query: &crate::ast::Query) -> Result<()> {
        const MAX_ITERATIONS: usize = 1000;

        // A recursive CTE should have a UNION ALL set operation
        let set_op = query
            .set_operation
            .as_ref()
            .ok_or_else(|| lmql_core::Error::Query {
                reason: format!(
                    "Recursive CTE '{}' must have UNION ALL between anchor and recursive terms",
                    name
                ),
            })?;

        // Currently only support UNION ALL for recursive CTEs
        if !set_op.all || !matches!(set_op.op_type, crate::ast::SetOperationType::Union) {
            return Err(lmql_core::Error::Query {
                reason: format!(
                    "Recursive CTE '{}' requires UNION ALL (not {}{})",
                    name,
                    set_op.op_type,
                    if set_op.all { " ALL" } else { "" }
                ),
            });
        }

        // Step 1: Execute the anchor term (the main query part, without set operation)
        let mut anchor_query = query.clone();
        anchor_query.set_operation = None;

        let anchor_plan = Planner::plan(&anchor_query);
        let mut anchor_op = self.build_operator(&anchor_plan.root)?;

        let mut result_table = Vec::new();
        while let Some(batch) = anchor_op.next_batch().await? {
            result_table.extend(batch);
        }

        // If anchor returned no rows, we're done
        if result_table.is_empty() {
            let mut ctx = self.cte_context.write().await;
            ctx.store(name.to_string(), Vec::new());
            return Ok(());
        }

        // Initialize working table with anchor results
        let mut working_table = result_table.clone();

        // Parse the recursive term query
        let recursive_query: crate::ast::Query =
            serde_json::from_value(set_op.right_query_json.clone()).map_err(|e| {
                lmql_core::Error::Query {
                    reason: format!("failed to parse recursive term: {}", e),
                }
            })?;

        // Step 2: Iterate until fixpoint or max iterations
        for iteration in 0..MAX_ITERATIONS {
            // Store current working table in CTE context so recursive term can read it
            {
                let mut ctx = self.cte_context.write().await;
                ctx.store(name.to_string(), working_table.clone());
            }

            // Execute recursive term
            let recursive_plan = Planner::plan(&recursive_query);
            let mut recursive_op = self.build_operator(&recursive_plan.root)?;

            let mut new_rows = Vec::new();
            while let Some(batch) = recursive_op.next_batch().await? {
                new_rows.extend(batch);
            }

            // If no new rows, we've reached fixpoint
            if new_rows.is_empty() {
                tracing::debug!(
                    "Recursive CTE '{}' reached fixpoint after {} iterations",
                    name,
                    iteration + 1
                );
                break;
            }

            // Add new rows to result table
            result_table.extend(new_rows.clone());

            // Update working table for next iteration
            working_table = new_rows;

            if iteration == MAX_ITERATIONS - 1 {
                tracing::warn!(
                    "Recursive CTE '{}' reached max iterations ({}), results may be incomplete",
                    name,
                    MAX_ITERATIONS
                );
            }
        }

        // Step 3: Store final result table
        {
            let mut ctx = self.cte_context.write().await;
            ctx.store(name.to_string(), result_table);
        }

        Ok(())
    }

    /// Pre-execute subqueries and cache results for later evaluation
    async fn execute_subqueries(&self, query: &crate::ast::Query) -> Result<()> {
        use subquery::{
            cache_exists_result, cache_in_result, cache_scalar_result, value_to_in_key,
            SubqueryCollector,
        };

        // Collect all subqueries from the query
        let mut collector = SubqueryCollector::new();
        collector.collect_from_query(query);

        // Execute scalar subqueries
        for query_json in &collector.scalar_subqueries {
            let subquery: crate::ast::Query =
                serde_json::from_value(query_json.clone()).map_err(|e| {
                    lmql_core::Error::Query {
                        reason: format!("failed to parse scalar subquery: {}", e),
                    }
                })?;

            let plan = Planner::plan(&subquery);
            let mut operator = self.build_operator(&plan.root)?;

            // Get first value from first row of first column
            let value = if let Some(batch) = operator.next_batch().await? {
                if let Some(row) = batch.first() {
                    row.values().next().cloned().unwrap_or(Value::Null)
                } else {
                    Value::Null
                }
            } else {
                Value::Null
            };

            cache_scalar_result(&query_json.to_string(), value);
        }

        // Execute EXISTS subqueries
        for (query_json, _negated) in &collector.exists_subqueries {
            let subquery: crate::ast::Query =
                serde_json::from_value(query_json.clone()).map_err(|e| {
                    lmql_core::Error::Query {
                        reason: format!("failed to parse EXISTS subquery: {}", e),
                    }
                })?;

            let plan = Planner::plan(&subquery);
            let mut operator = self.build_operator(&plan.root)?;

            // Check if any rows exist
            let exists = operator
                .next_batch()
                .await?
                .map(|batch| !batch.is_empty())
                .unwrap_or(false);

            cache_exists_result(&query_json.to_string(), exists);
        }

        // Execute IN subqueries
        for (query_json, _negated) in &collector.in_subqueries {
            let subquery: crate::ast::Query =
                serde_json::from_value(query_json.clone()).map_err(|e| {
                    lmql_core::Error::Query {
                        reason: format!("failed to parse IN subquery: {}", e),
                    }
                })?;

            let plan = Planner::plan(&subquery);
            let mut operator = self.build_operator(&plan.root)?;

            // Collect all values from first column into a set
            let mut value_set = std::collections::HashSet::new();
            while let Some(batch) = operator.next_batch().await? {
                for row in batch {
                    if let Some(val) = row.values().next() {
                        value_set.insert(value_to_in_key(val));
                    }
                }
            }

            cache_in_result(&query_json.to_string(), value_set);
        }

        // Execute quantified subqueries (ANY/ALL) - reuse IN cache
        for query_json in &collector.quantified_subqueries {
            // Skip if already cached from IN subqueries
            if subquery::get_cached_in(&query_json.to_string()).is_some() {
                continue;
            }

            let subquery: crate::ast::Query =
                serde_json::from_value(query_json.clone()).map_err(|e| {
                    lmql_core::Error::Query {
                        reason: format!("failed to parse quantified subquery: {}", e),
                    }
                })?;

            let plan = Planner::plan(&subquery);
            let mut operator = self.build_operator(&plan.root)?;

            // Collect all values from first column into a set
            let mut value_set = std::collections::HashSet::new();
            while let Some(batch) = operator.next_batch().await? {
                for row in batch {
                    if let Some(val) = row.values().next() {
                        value_set.insert(value_to_in_key(val));
                    }
                }
            }

            cache_in_result(&query_json.to_string(), value_set);
        }

        Ok(())
    }

    /// Execute pipeline stages on existing rows
    /// Used by DiffExecutor to apply post-diff stages
    pub async fn execute_stages_on_rows(
        &self,
        rows: Vec<Row>,
        stages: &[crate::ast::Stage],
    ) -> Result<Vec<Row>> {
        use crate::ast::Stage;

        let mut current_rows = rows;

        for stage in stages {
            match stage {
                Stage::Where(where_stage) => {
                    current_rows.retain(|row| {
                        // Evaluate predicate against the row
                        // For diff results, we need to check delta columns
                        self.evaluate_row_predicate(row, &where_stage.predicate)
                    });
                }
                Stage::Limit(limit_stage) => {
                    current_rows.truncate(limit_stage.count as usize);
                }
                Stage::Sort(sort_stage) => {
                    current_rows.sort_by(|a, b| {
                        for key in &sort_stage.keys {
                            let a_val = self.evaluate_row_expr(a, &key.expr);
                            let b_val = self.evaluate_row_expr(b, &key.expr);
                            let cmp = compare_values(&a_val, &b_val);
                            if cmp != std::cmp::Ordering::Equal {
                                return match key.order {
                                    crate::ast::SortOrder::Ascending => cmp,
                                    crate::ast::SortOrder::Descending => cmp.reverse(),
                                };
                            }
                        }
                        std::cmp::Ordering::Equal
                    });
                }
                Stage::Select(select_stage) => {
                    current_rows = current_rows
                        .into_iter()
                        .map(|row| {
                            let mut new_row = Row::new();
                            for proj in &select_stage.projections {
                                let value = self.evaluate_row_expr(&row, &proj.expr);
                                let name = proj.output_name();
                                new_row.insert(Cow::Owned(name), value);
                            }
                            new_row
                        })
                        .collect();
                }
                _ => {
                    // Other stages not supported for post-diff processing
                    return Err(lmql_core::Error::Query {
                        reason: format!(
                            "Stage '{}' not supported in diff post-processing",
                            stage.name()
                        ),
                    });
                }
            }
        }

        Ok(current_rows)
    }

    /// Evaluate a predicate expression against a row
    fn evaluate_row_predicate(&self, row: &Row, expr: &crate::ast::Expr) -> bool {
        match self.evaluate_row_expr(row, expr) {
            Value::Bool(b) => b,
            _ => false,
        }
    }

    /// Evaluate an expression against a row (for diff results)
    fn evaluate_row_expr(&self, row: &Row, expr: &crate::ast::Expr) -> Value {
        use crate::ast::{BinaryOp, Expr};

        match expr {
            Expr::FieldRef(field_ref) => {
                let name = field_ref.parts.join(".");
                row.get(name.as_str()).cloned().unwrap_or(Value::Null)
            }
            Expr::Literal(lit) => Value::from_literal(lit),
            Expr::Binary(bin) => {
                let left = self.evaluate_row_expr(row, &bin.left);
                let right = self.evaluate_row_expr(row, &bin.right);
                match bin.op {
                    BinaryOp::Gt => {
                        Value::Bool(compare_values(&left, &right) == std::cmp::Ordering::Greater)
                    }
                    BinaryOp::Gte => {
                        Value::Bool(compare_values(&left, &right) != std::cmp::Ordering::Less)
                    }
                    BinaryOp::Lt => {
                        Value::Bool(compare_values(&left, &right) == std::cmp::Ordering::Less)
                    }
                    BinaryOp::Lte => {
                        Value::Bool(compare_values(&left, &right) != std::cmp::Ordering::Greater)
                    }
                    BinaryOp::Eq => Value::Bool(left == right),
                    BinaryOp::Neq => Value::Bool(left != right),
                    BinaryOp::And => {
                        let l = matches!(left, Value::Bool(true));
                        let r = matches!(right, Value::Bool(true));
                        Value::Bool(l && r)
                    }
                    BinaryOp::Or => {
                        let l = matches!(left, Value::Bool(true));
                        let r = matches!(right, Value::Bool(true));
                        Value::Bool(l || r)
                    }
                    _ => Value::Null,
                }
            }
            _ => Value::Null,
        }
    }

    /// Inner execute implementation
    async fn execute_inner(&self, query_str: &str, profile: bool) -> Result<QueryResult> {
        // Pin now() for planning and execution of this query.
        eval::with_query_now(
            eval::planning_now(),
            self.execute_inner_pinned(query_str, profile),
        )
        .await
    }

    async fn execute_inner_pinned(&self, query_str: &str, profile: bool) -> Result<QueryResult> {
        // Reset expression cache for consistent now() values within this query
        reset_eval_cache();

        let start = std::time::Instant::now();

        // Parse the query (could be regular query or diff query)
        let parsed = Parser::parse_any(query_str).map_err(|e| lmql_core::Error::Query {
            reason: e.to_string(),
        })?;

        let result = match parsed {
            QueryOrDiff::Query(query) => {
                // Type check
                TypeChecker::check(&query).map_err(|e| lmql_core::Error::Query {
                    reason: e.to_string(),
                })?;

                // Plan the query
                let plan = Planner::plan(&query);

                // Execute the plan (with or without profiling)
                if profile {
                    self.execute_plan_with_profile(&plan).await?
                } else {
                    self.execute_plan(&plan).await?
                }
            }
            QueryOrDiff::Diff(diff_query) => {
                // Execute diff query using DiffExecutor
                // Note: profiling for diff queries could be added later
                let diff_executor = DiffExecutor::new(self.ctx.clone());
                diff_executor.execute(&diff_query).await?
            }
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
        // Evaluate now() exactly as the planner did.
        eval::with_query_now(plan.now, self.execute_plan_pinned(plan, profile)).await
    }

    async fn execute_plan_pinned(&self, plan: &LogicalPlan, profile: bool) -> Result<QueryResult> {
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

        // Collect profile stats from actual operators if profiling is enabled
        if profile {
            let profile_stats = self.collect_operator_profile(operator.as_ref());
            stats.profile = Some(profile_stats);
        }

        Ok(QueryResult { rows, stats })
    }

    /// Collect profile statistics from the operator tree (actual execution stats)
    fn collect_operator_profile(&self, root: &dyn Operator) -> ProfileStats {
        let mut operators = Vec::new();
        let mut total_rows_scanned = 0;

        // Traverse the operator tree depth-first (children before parents)
        self.collect_operator_stats_recursive(root, &mut operators, &mut total_rows_scanned);

        ProfileStats {
            operators,
            total_rows_scanned,
            index_hit_ratio: 0.0, // TODO: track actual index hit ratio
        }
    }

    /// Recursively collect operator stats from the operator tree
    fn collect_operator_stats_recursive(
        &self,
        op: &dyn Operator,
        profiles: &mut Vec<OperatorProfile>,
        total_rows_scanned: &mut usize,
    ) {
        // First collect from children (depth-first)
        for child in op.children() {
            self.collect_operator_stats_recursive(child, profiles, total_rows_scanned);
        }

        // Then add this operator's stats
        if let Some(stats) = op.stats() {
            // Track scan rows
            if op.operator_type() == "Scan" {
                *total_rows_scanned += stats.rows_out;
            }

            profiles.push(OperatorProfile {
                name: op.operator_name().to_string(),
                operator_type: op.operator_type().to_string(),
                rows_in: stats.rows_in,
                rows_out: stats.rows_out,
                time_ms: stats.time_ms(),
                details: stats.details,
            });
        }
    }

    /// Build an operator tree from a plan node
    fn build_operator(&self, node: &PlanNode) -> Result<Box<dyn Operator>> {
        match node {
            PlanNode::SpanScan {
                project,
                time_range,
                pushdown,
            } => {
                let project = &self.scoped_project(project)?;
                let cold_scan = Box::new(SpanScanOperator::with_pushdown(
                    self.ctx.clone(),
                    project.clone(),
                    time_range.clone(),
                    pushdown.as_ref().clone(),
                ));
                // If hot WAL is configured, use unified scan (hot + cold)
                if let Some(ref hot_wal) = self.ctx.hot_wal {
                    let filter = self
                        .ctx
                        .scan_pushdown
                        .then(|| SpanScanOperator::scan_filter(project, pushdown.as_ref(), true));
                    let hot_scan =
                        HotScanOperator::new(hot_wal.clone(), project.clone(), time_range.clone())
                            .with_filter(filter)
                            .with_deletions_from(self.ctx.storage.clone());
                    Ok(Box::new(UnifiedScanOperator::new(
                        Some(hot_scan),
                        cold_scan,
                    )))
                } else {
                    // Cold-only fallback (no hot WAL)
                    Ok(cold_scan)
                }
            }
            PlanNode::TraceScan {
                project,
                time_range,
            } => Ok(Box::new(TraceScanOperator::new(
                self.ctx.clone(),
                self.scoped_project(project)?,
                time_range.clone(),
            ))),
            PlanNode::RecordScan {
                kind,
                project,
                time_range,
            } => Ok(Box::new(operators::RecordScanOperator::new(
                self.ctx.clone(),
                *kind,
                self.scoped_project(project)?,
                time_range.clone(),
            ))),
            PlanNode::CsvScan { path } => {
                self.deny_unscoped_source("CSV file")?;
                let path = self.ctx.file_sources.resolve(path)?;
                Ok(Box::new(CsvScanOperator::new(path)))
            }
            PlanNode::ParquetScan { path } => {
                self.deny_unscoped_source("Parquet file")?;
                let path = self.ctx.file_sources.resolve(path)?;
                Ok(Box::new(ParquetScanOperator::new(path)))
            }
            PlanNode::VortexScan { path } => {
                self.deny_unscoped_source("Vortex file")?;
                let path = self.ctx.file_sources.resolve(path)?;
                Ok(Box::new(VortexScanOperator::new(path)))
            }
            PlanNode::TableScan { name } => {
                self.deny_unscoped_source("Table")?;
                // TableScan requires the table registry
                Ok(Box::new(TableScanOperator::new(
                    name.clone(),
                    self.ctx.table_registry.clone(),
                )))
            }
            PlanNode::Join {
                left,
                right,
                join_type,
                condition,
            } => {
                let left_op = self.build_operator(left)?;
                let right_op = self.build_operator(right)?;

                // Select join algorithm based on condition type
                // Use NestedLoopJoin for:
                // - CROSS JOIN (no condition)
                // - Theta joins (non-equi conditions like t1.x > t2.y)
                // Use HashJoin for:
                // - Equi-joins (t1.x = t2.y)
                // - NATURAL joins
                // - USING joins
                let use_nested_loop = match condition {
                    None => true, // CROSS JOIN
                    Some(crate::ast::JoinCondition::On(expr)) => {
                        !Self::is_equi_join_condition(expr)
                    }
                    Some(crate::ast::JoinCondition::Using(_)) => false,
                    Some(crate::ast::JoinCondition::Natural) => false,
                };

                if use_nested_loop {
                    // Extract the ON expression for NestedLoopJoin
                    let on_expr = match condition {
                        Some(crate::ast::JoinCondition::On(expr)) => Some(expr.clone()),
                        _ => None,
                    };
                    Ok(Box::new(NestedLoopJoinOperator::new(
                        left_op, right_op, *join_type, on_expr,
                    )))
                } else {
                    Ok(Box::new(HashJoinOperator::new(
                        left_op,
                        right_op,
                        *join_type,
                        condition.clone(),
                    )))
                }
            }
            PlanNode::Filter { input, predicate } => {
                let input_op = self.build_operator(input)?;
                Ok(Box::new(FilterOperator::new(input_op, predicate.clone())))
            }
            PlanNode::Project { input, projections } => {
                let input_op = self.build_operator(input)?;
                Ok(Box::new(ProjectOperator::new(
                    input_op,
                    projections.clone(),
                )))
            }
            PlanNode::Limit { input, count } => {
                let input_op = self.build_operator(input)?;
                Ok(Box::new(LimitOperator::new(input_op, *count)))
            }
            PlanNode::Sort { input, keys } => {
                // For Phase 1, we do a simple in-memory sort
                let input_op = self.build_operator(input)?;
                Ok(Box::new(operators::SortOperator::new(
                    input_op,
                    keys.clone(),
                )))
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
                Ok(Box::new(HavingFilterOperator::new(
                    input_op,
                    predicate.clone(),
                )))
            }
            PlanNode::PatternMatch { input, pattern } => {
                let input_op = self.build_operator(input)?;
                Ok(Box::new(operators::PatternMatchOperator::new(
                    input_op,
                    pattern.clone(),
                )))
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
            PlanNode::Anomaly {
                input,
                field,
                threshold,
            } => {
                let input_op = self.build_operator(input)?;
                Ok(Box::new(operators::AnomalyOperator::new(
                    input_op,
                    field.clone(),
                    *threshold,
                )))
            }
            PlanNode::Union { left, right, all } => {
                let left_op = self.build_operator(left)?;
                let right_op = self.build_operator(right)?;
                Ok(Box::new(operators::UnionOperator::new(
                    left_op, right_op, *all,
                )))
            }
            PlanNode::Intersect { left, right, all } => {
                let left_op = self.build_operator(left)?;
                let right_op = self.build_operator(right)?;
                Ok(Box::new(operators::IntersectOperator::new(
                    left_op, right_op, *all,
                )))
            }
            PlanNode::Except { left, right, all } => {
                let left_op = self.build_operator(left)?;
                let right_op = self.build_operator(right)?;
                Ok(Box::new(operators::ExceptOperator::new(
                    left_op, right_op, *all,
                )))
            }
            PlanNode::CTEScan { name } => Ok(Box::new(CTEScanOperator::new(
                name.clone(),
                self.cte_context.clone(),
            ))),
            PlanNode::WindowFunction { input, projections } => {
                let input_op = self.build_operator(input)?;
                Ok(Box::new(operators::WindowFunctionOperator::new(
                    input_op,
                    projections.clone(),
                )))
            }
        }
    }

    /// Check if an expression is an equi-join condition (suitable for hash join)
    ///
    /// Returns true for:
    /// - Simple equality: t1.x = t2.y
    /// - Conjunctions of equalities: t1.x = t2.y AND t1.a = t2.b
    ///
    /// Returns false for:
    /// - Theta conditions: t1.x > t2.y
    /// - OR conditions with equalities: t1.x = t2.y OR t1.a = t2.b
    /// - Complex expressions: t1.x + 1 = t2.y
    fn is_equi_join_condition(expr: &crate::ast::Expr) -> bool {
        use crate::ast::{BinaryOp, Expr};

        match expr {
            Expr::Binary(bin) => {
                match bin.op {
                    // Simple equality with field refs on both sides
                    BinaryOp::Eq => {
                        matches!(
                            (&bin.left, &bin.right),
                            (Expr::FieldRef(_), Expr::FieldRef(_))
                        )
                    }
                    // AND of conditions - all must be equi-join
                    BinaryOp::And => {
                        Self::is_equi_join_condition(&bin.left)
                            && Self::is_equi_join_condition(&bin.right)
                    }
                    // All other operators (>, <, OR, etc.) are not equi-join
                    _ => false,
                }
            }
            // Non-binary expressions are not equi-join conditions
            _ => false,
        }
    }
}
