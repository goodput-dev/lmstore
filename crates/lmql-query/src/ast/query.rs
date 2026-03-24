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
    /// Let bindings declared before the query
    pub let_bindings: Vec<LetBinding>,
    /// Optional query mode (batch or streaming)
    pub mode: Option<QueryMode>,
    /// The data source
    pub source: Source,
    /// Pipeline stages
    pub stages: Vec<Stage>,
    /// Source span
    pub span: Span,
}

impl Query {
    pub fn new(source: Source, stages: Vec<Stage>, span: Span) -> Self {
        Self {
            let_bindings: Vec::new(),
            mode: None,
            source,
            stages,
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
}

/// Query execution mode
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum QueryMode {
    /// Batch mode - process all data at once
    Batch,
    /// Streaming mode - continuous processing
    Streaming,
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceKind {
    /// Span stream
    Spans,
    /// Trace stream (grouped spans)
    Traces,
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
        Self { projections, distinct: false, span }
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
