//! Query AST types

use serde::{Deserialize, Serialize};

use super::expr::{AggregateExpr, Expr, FieldRef};
use super::pattern::{SpanPattern, StructuralPattern};
use crate::lexer::Span;

/// A let binding declaration
///
/// Let bindings allow naming span patterns for reuse:
/// ```text
/// let slow_span = span(duration_ms > 1000);
/// let error_span = span(status = "error");
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LetBinding {
    /// The binding name
    pub name: String,
    /// The value being bound
    pub value: LetBindingValue,
    /// Source span
    pub span: Span,
}

impl LetBinding {
    pub fn new(name: impl Into<String>, value: LetBindingValue, span: Span) -> Self {
        Self {
            name: name.into(),
            value,
            span,
        }
    }

    /// Create a span pattern binding
    pub fn span_pattern(name: impl Into<String>, pattern: SpanPattern, span: Span) -> Self {
        Self::new(name, LetBindingValue::SpanPattern(pattern), span)
    }

    /// Create an expression binding
    pub fn expression(name: impl Into<String>, expr: Expr, span: Span) -> Self {
        Self::new(name, LetBindingValue::Expression(expr), span)
    }
}

/// The value of a let binding
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum LetBindingValue {
    /// A span pattern: `span(predicate)`
    SpanPattern(SpanPattern),
    /// An expression: any valid expression
    Expression(Expr),
}

/// A complete LMQL query
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Query {
    /// Common Table Expressions (WITH clause)
    pub ctes: Vec<Cte>,
    /// Let bindings declared before the query
    pub let_bindings: Vec<LetBinding>,
    /// Optional query mode (batch or streaming)
    pub mode: Option<QueryMode>,
    /// The data source
    pub source: Source,
    /// Optional alias for the source table
    pub source_alias: Option<String>,
    /// JOIN clauses (for SQL-style queries)
    pub joins: Vec<JoinClause>,
    /// Pipeline stages
    pub stages: Vec<Stage>,
    /// Optional set operation (UNION, INTERSECT, EXCEPT) with another query
    pub set_operation: Option<Box<SetOperation>>,
    /// Source span
    pub span: Span,
}

impl Query {
    pub fn new(source: Source, stages: Vec<Stage>, span: Span) -> Self {
        Self {
            ctes: Vec::new(),
            let_bindings: Vec::new(),
            mode: None,
            source,
            source_alias: None,
            joins: Vec::new(),
            stages,
            set_operation: None,
            span,
        }
    }

    pub fn with_mode(mut self, mode: QueryMode) -> Self {
        self.mode = Some(mode);
        self
    }

    pub fn with_let_bindings(mut self, let_bindings: Vec<LetBinding>) -> Self {
        self.let_bindings = let_bindings;
        self
    }

    pub fn with_source_alias(mut self, alias: impl Into<String>) -> Self {
        self.source_alias = Some(alias.into());
        self
    }

    pub fn with_joins(mut self, joins: Vec<JoinClause>) -> Self {
        self.joins = joins;
        self
    }

    pub fn with_ctes(mut self, ctes: Vec<Cte>) -> Self {
        self.ctes = ctes;
        self
    }

    /// Check if this query has any JOINs
    pub fn has_joins(&self) -> bool {
        !self.joins.is_empty()
    }

    /// Check if this query has any CTEs
    pub fn has_ctes(&self) -> bool {
        !self.ctes.is_empty()
    }

    pub fn with_set_operation(mut self, set_op: SetOperation) -> Self {
        self.set_operation = Some(Box::new(set_op));
        self
    }

    /// Check if this query has a set operation
    pub fn has_set_operation(&self) -> bool {
        self.set_operation.is_some()
    }
}

/// Query execution mode
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum QueryMode {
    /// Batch mode - process all data at once
    Batch,
    /// Streaming mode - continuous processing
    Streaming,
}

/// A diff query that compares two sub-queries
///
/// Syntax:
/// ```text
/// diff (
///   from spans() | where span.ts between ago(2h) and ago(1h) | summarize ... by ...
/// ) vs (
///   from spans() | where span.ts >= ago(1h) | summarize ... by ...
/// )
/// | where delta_pct > 50
/// ```
///
/// The diff query:
/// 1. Executes both sub-queries
/// 2. Joins results on matching group-by keys
/// 3. Computes delta columns (delta, delta_pct) for each metric
/// 4. Applies post-diff pipeline stages
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiffQuery {
    /// The baseline (left) query
    pub baseline: Box<Query>,
    /// The comparison (right) query
    pub comparison: Box<Query>,
    /// Post-diff pipeline stages (e.g., where delta_pct > 50)
    pub stages: Vec<Stage>,
    /// Source span
    pub span: Span,
}

impl DiffQuery {
    pub fn new(baseline: Query, comparison: Query, stages: Vec<Stage>, span: Span) -> Self {
        Self {
            baseline: Box::new(baseline),
            comparison: Box::new(comparison),
            stages,
            span,
        }
    }
}

/// A Common Table Expression (CTE)
///
/// CTEs allow naming subqueries for reuse within a query:
/// ```sql
/// WITH error_traces AS (
///     SELECT trace_id FROM spans WHERE status = 'error'
/// )
/// SELECT * FROM spans WHERE trace_id IN (SELECT trace_id FROM error_traces)
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cte {
    /// The CTE name
    pub name: String,
    /// Optional column names (for column aliasing)
    pub columns: Option<Vec<String>>,
    /// The CTE query (stored as JSON for serialization)
    pub query_json: serde_json::Value,
    /// Whether this is a recursive CTE
    pub recursive: bool,
    /// Source span
    pub span: Span,
}

impl Cte {
    pub fn new(
        name: impl Into<String>,
        columns: Option<Vec<String>>,
        query_json: serde_json::Value,
        recursive: bool,
        span: Span,
    ) -> Self {
        Self {
            name: name.into(),
            columns,
            query_json,
            recursive,
            span,
        }
    }
}

/// Set operation type
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SetOperationType {
    /// UNION - combines results from two queries, removing duplicates (unless ALL)
    Union,
    /// INTERSECT - returns only rows that appear in both queries
    Intersect,
    /// EXCEPT - returns rows from the first query that don't appear in the second
    Except,
}

impl std::fmt::Display for SetOperationType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SetOperationType::Union => write!(f, "UNION"),
            SetOperationType::Intersect => write!(f, "INTERSECT"),
            SetOperationType::Except => write!(f, "EXCEPT"),
        }
    }
}

/// A set operation combining two queries
///
/// ```sql
/// SELECT * FROM spans WHERE status = 'error'
/// UNION ALL
/// SELECT * FROM spans WHERE duration_ms > 1000
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SetOperation {
    /// The type of set operation
    pub op_type: SetOperationType,
    /// Whether to keep duplicates (ALL) or remove them (default)
    pub all: bool,
    /// The right-hand query (stored as JSON for serialization)
    pub right_query_json: serde_json::Value,
    /// Source span
    pub span: Span,
}

impl SetOperation {
    pub fn new(
        op_type: SetOperationType,
        all: bool,
        right_query_json: serde_json::Value,
        span: Span,
    ) -> Self {
        Self {
            op_type,
            all,
            right_query_json,
            span,
        }
    }
}

/// Data source for a query
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Source {
    /// The kind of source
    pub kind: SourceKind,
    /// Optional project filter
    pub project: Option<String>,
    /// Optional time range
    pub time_range: Option<TimeRange>,
    /// Source span
    pub span: Span,
}

impl Source {
    pub fn spans(span: Span) -> Self {
        Self {
            kind: SourceKind::Spans,
            project: None,
            time_range: None,
            span,
        }
    }

    pub fn traces(span: Span) -> Self {
        Self {
            kind: SourceKind::Traces,
            project: None,
            time_range: None,
            span,
        }
    }

    /// Create an events source (OTLP log records)
    pub fn events(span: Span) -> Self {
        Self {
            kind: SourceKind::Events,
            project: None,
            time_range: None,
            span,
        }
    }

    /// Create a metrics source (OTLP metric data points)
    pub fn metrics(span: Span) -> Self {
        Self {
            kind: SourceKind::Metrics,
            project: None,
            time_range: None,
            span,
        }
    }

    /// Create a CSV file source
    pub fn csv(path: impl Into<String>, span: Span) -> Self {
        Self {
            kind: SourceKind::CsvFile { path: path.into() },
            project: None,
            time_range: None,
            span,
        }
    }

    /// Create a Parquet file source
    pub fn parquet(path: impl Into<String>, span: Span) -> Self {
        Self {
            kind: SourceKind::ParquetFile { path: path.into() },
            project: None,
            time_range: None,
            span,
        }
    }

    /// Create a Vortex file source
    pub fn vortex(path: impl Into<String>, span: Span) -> Self {
        Self {
            kind: SourceKind::VortexFile { path: path.into() },
            project: None,
            time_range: None,
            span,
        }
    }

    /// Create a named table source
    pub fn table(name: impl Into<String>, span: Span) -> Self {
        Self {
            kind: SourceKind::Table { name: name.into() },
            project: None,
            time_range: None,
            span,
        }
    }

    pub fn with_project(mut self, project: impl Into<String>) -> Self {
        self.project = Some(project.into());
        self
    }

    pub fn with_time_range(mut self, time_range: TimeRange) -> Self {
        self.time_range = Some(time_range);
        self
    }
}

/// Kind of data source
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SourceKind {
    /// Span stream
    Spans,
    /// Trace stream (grouped spans)
    Traces,
    /// Event stream (OTLP log records): `from events()`
    Events,
    /// Metric data point stream (OTLP metrics): `from metrics()`
    Metrics,
    /// CSV file source: csv('path/to/file.csv')
    CsvFile { path: String },
    /// Parquet file source: parquet('path/to/file.parquet')
    ParquetFile { path: String },
    /// Vortex file source: vortex('path/to/file.vortex')
    VortexFile { path: String },
    /// Named table from the registry
    Table { name: String },
}

impl SourceKind {
    /// Create a CSV file source
    pub fn csv(path: impl Into<String>) -> Self {
        SourceKind::CsvFile { path: path.into() }
    }

    /// Create a Parquet file source
    pub fn parquet(path: impl Into<String>) -> Self {
        SourceKind::ParquetFile { path: path.into() }
    }

    /// Create a Vortex file source
    pub fn vortex(path: impl Into<String>) -> Self {
        SourceKind::VortexFile { path: path.into() }
    }

    /// Create a table reference
    pub fn table(name: impl Into<String>) -> Self {
        SourceKind::Table { name: name.into() }
    }

    /// Check if this is a built-in source (spans, traces, events, metrics)
    pub fn is_builtin(&self) -> bool {
        matches!(
            self,
            SourceKind::Spans | SourceKind::Traces | SourceKind::Events | SourceKind::Metrics
        )
    }

    /// The stored record kind of a record source (`events`, `metrics`)
    pub fn record_kind(&self) -> Option<lmql_storage::RecordKind> {
        match self {
            SourceKind::Events => Some(lmql_storage::RecordKind::Events),
            SourceKind::Metrics => Some(lmql_storage::RecordKind::Metrics),
            _ => None,
        }
    }

    /// Check if this is a file-based source
    pub fn is_file(&self) -> bool {
        matches!(
            self,
            SourceKind::CsvFile { .. }
                | SourceKind::ParquetFile { .. }
                | SourceKind::VortexFile { .. }
        )
    }

    /// Get the file path for file-based sources
    pub fn file_path(&self) -> Option<&str> {
        match self {
            SourceKind::CsvFile { path } => Some(path),
            SourceKind::ParquetFile { path } => Some(path),
            SourceKind::VortexFile { path } => Some(path),
            _ => None,
        }
    }
}

// ==================== JOIN Types ====================

/// Type of JOIN operation
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum JoinType {
    /// INNER JOIN - only matching rows from both sides
    Inner,
    /// LEFT [OUTER] JOIN - all rows from left, matching from right
    LeftOuter,
    /// RIGHT [OUTER] JOIN - all rows from right, matching from left
    RightOuter,
    /// FULL [OUTER] JOIN - all rows from both sides
    FullOuter,
    /// CROSS JOIN - cartesian product
    Cross,
    /// SEMI JOIN - returns left rows that have at least one match in right
    /// (used for decorrelating EXISTS subqueries)
    Semi,
    /// ANTI JOIN - returns left rows that have NO match in right
    /// (used for decorrelating NOT EXISTS subqueries)
    Anti,
}

impl std::fmt::Display for JoinType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JoinType::Inner => write!(f, "INNER JOIN"),
            JoinType::LeftOuter => write!(f, "LEFT OUTER JOIN"),
            JoinType::RightOuter => write!(f, "RIGHT OUTER JOIN"),
            JoinType::FullOuter => write!(f, "FULL OUTER JOIN"),
            JoinType::Cross => write!(f, "CROSS JOIN"),
            JoinType::Semi => write!(f, "SEMI JOIN"),
            JoinType::Anti => write!(f, "ANTI JOIN"),
        }
    }
}

/// JOIN condition
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum JoinCondition {
    /// ON clause: JOIN ... ON left.id = right.id
    On(Expr),
    /// USING clause: JOIN ... USING (id, name)
    Using(Vec<String>),
    /// NATURAL JOIN: automatically join on columns with same name
    Natural,
}

/// A table reference in a FROM clause (can be a simple source or include JOINs)
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TableRef {
    /// The base source
    pub source: Source,
    /// Optional alias for the table
    pub alias: Option<String>,
    /// JOIN clauses (if any)
    pub joins: Vec<JoinClause>,
    /// Source span
    pub span: Span,
}

impl TableRef {
    /// Create a simple table reference without alias or joins
    pub fn simple(source: Source, span: Span) -> Self {
        Self {
            source,
            alias: None,
            joins: Vec::new(),
            span,
        }
    }

    /// Add an alias to this table reference
    pub fn with_alias(mut self, alias: impl Into<String>) -> Self {
        self.alias = Some(alias.into());
        self
    }

    /// Add a join to this table reference
    pub fn with_join(mut self, join: JoinClause) -> Self {
        self.joins.push(join);
        self
    }

    /// Check if this table reference has any joins
    pub fn has_joins(&self) -> bool {
        !self.joins.is_empty()
    }
}

/// A single JOIN clause
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JoinClause {
    /// Type of join (INNER, LEFT, RIGHT, FULL, CROSS)
    pub join_type: JoinType,
    /// The right side table reference
    pub right: Box<TableRef>,
    /// JOIN condition (None for CROSS JOIN)
    pub condition: Option<JoinCondition>,
    /// Source span
    pub span: Span,
}

impl JoinClause {
    pub fn new(
        join_type: JoinType,
        right: TableRef,
        condition: Option<JoinCondition>,
        span: Span,
    ) -> Self {
        Self {
            join_type,
            right: Box::new(right),
            condition,
            span,
        }
    }

    /// Create an INNER JOIN
    pub fn inner(right: TableRef, condition: JoinCondition, span: Span) -> Self {
        Self::new(JoinType::Inner, right, Some(condition), span)
    }

    /// Create a LEFT OUTER JOIN
    pub fn left(right: TableRef, condition: JoinCondition, span: Span) -> Self {
        Self::new(JoinType::LeftOuter, right, Some(condition), span)
    }

    /// Create a RIGHT OUTER JOIN
    pub fn right_join(right: TableRef, condition: JoinCondition, span: Span) -> Self {
        Self::new(JoinType::RightOuter, right, Some(condition), span)
    }

    /// Create a FULL OUTER JOIN
    pub fn full(right: TableRef, condition: JoinCondition, span: Span) -> Self {
        Self::new(JoinType::FullOuter, right, Some(condition), span)
    }

    /// Create a CROSS JOIN
    pub fn cross(right: TableRef, span: Span) -> Self {
        Self::new(JoinType::Cross, right, None, span)
    }
}

/// Time range for queries
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TimeRange {
    /// Start time expression
    pub start: Expr,
    /// End time expression
    pub end: Expr,
}

/// Pipeline stage in a query
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Stage {
    /// Filter stage: | where <expr>
    Where(WhereStage),
    /// Projection stage: | select <projections>
    Select(SelectStage),
    /// Limit stage: | limit <n>
    Limit(LimitStage),
    /// Sort stage: | sort by <keys>
    Sort(SortStage),
    /// Summarize (aggregation) stage: | summarize <aggregates> [by <keys>]
    Summarize(SummarizeStage),
    /// ToTraces stage: | toTraces (convert span stream to trace stream)
    ToTraces(ToTracesStage),
    /// Having stage: | having <predicate> (filter after aggregation)
    Having(HavingStage),
    /// Match stage: | match { pattern } (structural pattern matching on traces)
    Match(MatchStage),
    /// Window stage: | window tumble(1m) on field (windowed aggregation for streaming)
    Window(WindowStage),
    /// Anomaly detection stage: | anomaly <field> [threshold <n>]
    Anomaly(AnomalyStage),
}

impl Stage {
    /// Get the name of this stage type
    pub fn name(&self) -> &'static str {
        match self {
            Stage::Where(_) => "where",
            Stage::Select(_) => "select",
            Stage::Limit(_) => "limit",
            Stage::Sort(_) => "sort",
            Stage::Summarize(_) => "summarize",
            Stage::ToTraces(_) => "toTraces",
            Stage::Having(_) => "having",
            Stage::Match(_) => "match",
            Stage::Window(_) => "window",
            Stage::Anomaly(_) => "anomaly",
        }
    }

    /// Get the source span for this stage
    pub fn span(&self) -> Span {
        match self {
            Stage::Where(s) => s.span,
            Stage::Select(s) => s.span,
            Stage::Limit(s) => s.span,
            Stage::Sort(s) => s.span,
            Stage::Summarize(s) => s.span,
            Stage::ToTraces(s) => s.span,
            Stage::Having(s) => s.span,
            Stage::Match(s) => s.span,
            Stage::Window(s) => s.span,
            Stage::Anomaly(s) => s.span,
        }
    }
}

/// Where (filter) stage
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WhereStage {
    /// Filter predicate
    pub predicate: Expr,
    /// Source span
    pub span: Span,
}

impl WhereStage {
    pub fn new(predicate: Expr, span: Span) -> Self {
        Self { predicate, span }
    }
}

/// Having (post-aggregation filter) stage
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HavingStage {
    /// Filter predicate (evaluated against aggregated row values)
    pub predicate: Expr,
    /// Source span
    pub span: Span,
}

impl HavingStage {
    pub fn new(predicate: Expr, span: Span) -> Self {
        Self { predicate, span }
    }
}

/// Select (projection) stage
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SelectStage {
    /// Projections
    pub projections: Vec<Projection>,
    /// Whether DISTINCT is applied
    pub distinct: bool,
    /// Source span
    pub span: Span,
}

impl SelectStage {
    pub fn new(projections: Vec<Projection>, span: Span) -> Self {
        Self {
            projections,
            distinct: false,
            span,
        }
    }

    pub fn with_distinct(mut self, distinct: bool) -> Self {
        self.distinct = distinct;
        self
    }
}

/// A single projection in a select stage
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Projection {
    /// The expression to project
    pub expr: Expr,
    /// Optional alias
    pub alias: Option<String>,
    /// Source span
    pub span: Span,
}

impl Projection {
    pub fn new(expr: Expr, span: Span) -> Self {
        Self {
            expr,
            alias: None,
            span,
        }
    }

    pub fn with_alias(mut self, alias: impl Into<String>) -> Self {
        self.alias = Some(alias.into());
        self
    }

    /// Get the output name for this projection
    pub fn output_name(&self) -> String {
        if let Some(alias) = &self.alias {
            alias.clone()
        } else {
            // Try to derive a name from the expression
            match &self.expr {
                Expr::FieldRef(field) => field.to_string(),
                Expr::Literal(lit) => format!("{}", lit),
                _ => "column".to_string(),
            }
        }
    }
}

/// Limit stage
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LimitStage {
    /// Maximum number of rows
    pub count: u64,
    /// Source span
    pub span: Span,
}

impl LimitStage {
    pub fn new(count: u64, span: Span) -> Self {
        Self { count, span }
    }
}

/// Sort stage
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SortStage {
    /// Sort keys
    pub keys: Vec<SortKey>,
    /// Source span
    pub span: Span,
}

impl SortStage {
    pub fn new(keys: Vec<SortKey>, span: Span) -> Self {
        Self { keys, span }
    }
}

/// A sort key
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SortKey {
    /// Expression to sort by
    pub expr: Expr,
    /// Sort order
    pub order: SortOrder,
}

impl SortKey {
    pub fn asc(expr: Expr) -> Self {
        Self {
            expr,
            order: SortOrder::Ascending,
        }
    }

    pub fn desc(expr: Expr) -> Self {
        Self {
            expr,
            order: SortOrder::Descending,
        }
    }
}

/// Sort order
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SortOrder {
    #[default]
    Ascending,
    Descending,
}

/// Summarize (aggregation) stage
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SummarizeStage {
    /// Aggregate projections (e.g., count=count(), avg_dur=avg(span.duration_ms))
    pub aggregates: Vec<AggregateProjection>,
    /// Group by keys (empty for global aggregation)
    pub group_by: Vec<Expr>,
    /// Source span
    pub span: Span,
}

impl SummarizeStage {
    pub fn new(aggregates: Vec<AggregateProjection>, group_by: Vec<Expr>, span: Span) -> Self {
        Self {
            aggregates,
            group_by,
            span,
        }
    }

    /// Create a global aggregation (no grouping)
    pub fn global(aggregates: Vec<AggregateProjection>, span: Span) -> Self {
        Self::new(aggregates, Vec::new(), span)
    }
}

/// An aggregate projection with alias
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AggregateProjection {
    /// The aggregate expression
    pub expr: AggregateExpr,
    /// Output column name (required for aggregates)
    pub alias: String,
    /// Source span
    pub span: Span,
}

impl AggregateProjection {
    pub fn new(expr: AggregateExpr, alias: impl Into<String>, span: Span) -> Self {
        Self {
            expr,
            alias: alias.into(),
            span,
        }
    }
}

/// ToTraces stage - converts span stream to trace stream
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToTracesStage {
    /// Source span
    pub span: Span,
}

impl ToTracesStage {
    pub fn new(span: Span) -> Self {
        Self { span }
    }
}

/// Match stage - structural pattern matching on traces
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MatchStage {
    /// The structural pattern to match
    pub pattern: StructuralPattern,
    /// Source span
    pub span: Span,
}

impl MatchStage {
    pub fn new(pattern: StructuralPattern, span: Span) -> Self {
        Self { pattern, span }
    }
}

/// Window type for windowed aggregation
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowType {
    /// Tumbling window - non-overlapping fixed-size windows
    Tumble,
    /// Hopping window - overlapping windows with fixed size and slide
    Hop,
}

impl std::fmt::Display for WindowType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WindowType::Tumble => write!(f, "tumble"),
            WindowType::Hop => write!(f, "hop"),
        }
    }
}

/// Window stage - windowed aggregation for streaming queries
///
/// Syntax:
/// ```text
/// | window tumble(1m) on span.start_time
/// | window hop(1m, 30s) on span.start_time
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowStage {
    /// Type of window (tumble or hop)
    pub window_type: WindowType,
    /// Window duration in nanoseconds
    pub duration: i64,
    /// Slide duration in nanoseconds (for hop windows)
    pub slide: Option<i64>,
    /// Time field to window on
    pub time_field: FieldRef,
    /// Source span
    pub span: Span,
}

impl WindowStage {
    /// Create a tumbling window
    pub fn tumble(duration: i64, time_field: FieldRef, span: Span) -> Self {
        Self {
            window_type: WindowType::Tumble,
            duration,
            slide: None,
            time_field,
            span,
        }
    }

    /// Create a hopping window
    pub fn hop(duration: i64, slide: i64, time_field: FieldRef, span: Span) -> Self {
        Self {
            window_type: WindowType::Hop,
            duration,
            slide: Some(slide),
            time_field,
            span,
        }
    }
}

/// Anomaly detection stage
///
/// Computes z-scores for numeric fields and flags outliers.
///
/// Syntax:
/// ```text
/// | anomaly span.duration_ms threshold 3
/// | anomaly span.duration_ms  -- defaults to threshold 2
/// ```
///
/// Adds columns:
/// - `_anomaly_score`: z-score of the field value
/// - `_is_anomaly`: true if |z-score| > threshold
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnomalyStage {
    /// The field to analyze for anomalies
    pub field: Expr,
    /// Z-score threshold for flagging anomalies (default: 2.0)
    pub threshold: f64,
    /// Source span
    pub span: Span,
}

impl AnomalyStage {
    pub fn new(field: Expr, threshold: f64, span: Span) -> Self {
        Self {
            field,
            threshold,
            span,
        }
    }

    /// Create with default threshold (2.0 standard deviations)
    pub fn with_default_threshold(field: Expr, span: Span) -> Self {
        Self::new(field, 2.0, span)
    }
}
