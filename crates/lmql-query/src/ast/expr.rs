//! Expression AST types

use serde::{Deserialize, Serialize};
use std::fmt;

use crate::lexer::Span;

// Forward declaration for Query (will be imported where needed)
// Query is defined in query.rs but we need to reference it here for subqueries

/// An expression in the AST
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Expr {
    /// A literal value
    Literal(Literal),
    /// A field reference (e.g., span.name, span.attributes.http.method)
    FieldRef(FieldRef),
    /// A binary operation
    Binary(Box<BinaryExpr>),
    /// A unary operation
    Unary(Box<UnaryExpr>),
    /// A function call
    Call(CallExpr),
    /// An IN expression (x in (1, 2, 3))
    In(Box<InExpr>),
    /// An IS NULL expression
    IsNull(Box<IsNullExpr>),
    /// A BETWEEN expression (x between low and high)
    Between(Box<BetweenExpr>),
    /// A CASE expression (case when...then...else...end)
    Case(Box<CaseExpr>),
    /// An EXISTS expression (exists binding_name)
    Exists(Box<ExistsExpr>),
    /// A scalar subquery (SELECT ... returns single value)
    ScalarSubquery(Box<ScalarSubqueryExpr>),
    /// An EXISTS subquery (EXISTS (SELECT ...))
    ExistsSubquery(Box<ExistsSubqueryExpr>),
    /// An IN subquery (x IN (SELECT ...))
    InSubquery(Box<InSubqueryExpr>),
    /// A quantified comparison (x op ANY/ALL (SELECT ...))
    QuantifiedComparison(Box<QuantifiedComparisonExpr>),
    /// A window function expression
    WindowFunction(Box<WindowFunctionExpr>),
}

impl Expr {
    /// Get the source span for this expression
    pub fn span(&self) -> Span {
        match self {
            Expr::Literal(lit) => lit.span,
            Expr::FieldRef(field) => field.span,
            Expr::Binary(bin) => bin.span,
            Expr::Unary(un) => un.span,
            Expr::Call(call) => call.span,
            Expr::In(in_expr) => in_expr.span,
            Expr::IsNull(is_null) => is_null.span,
            Expr::Between(between) => between.span,
            Expr::Case(case) => case.span,
            Expr::Exists(exists) => exists.span,
            Expr::ScalarSubquery(sq) => sq.span,
            Expr::ExistsSubquery(eq) => eq.span,
            Expr::InSubquery(iq) => iq.span,
            Expr::QuantifiedComparison(qc) => qc.span,
            Expr::WindowFunction(wf) => wf.span,
        }
    }

    /// Create a literal integer expression
    pub fn int(value: i64, span: Span) -> Self {
        Expr::Literal(Literal::int(value, span))
    }

    /// Create a literal float expression
    pub fn float(value: f64, span: Span) -> Self {
        Expr::Literal(Literal::float(value, span))
    }

    /// Create a literal string expression
    pub fn string(value: impl Into<String>, span: Span) -> Self {
        Expr::Literal(Literal::string(value, span))
    }

    /// Create a literal boolean expression
    pub fn bool(value: bool, span: Span) -> Self {
        Expr::Literal(Literal::bool(value, span))
    }

    /// Create a null literal expression
    pub fn null(span: Span) -> Self {
        Expr::Literal(Literal::null(span))
    }

    /// Create a field reference expression
    pub fn field(parts: Vec<String>, span: Span) -> Self {
        Expr::FieldRef(FieldRef::new(parts, span))
    }

    /// Create a binary expression
    pub fn binary(left: Expr, op: BinaryOp, right: Expr, span: Span) -> Self {
        Expr::Binary(Box::new(BinaryExpr::new(left, op, right, span)))
    }

    /// Create a unary expression
    pub fn unary(op: UnaryOp, operand: Expr, span: Span) -> Self {
        Expr::Unary(Box::new(UnaryExpr::new(op, operand, span)))
    }

    /// Create a function call expression
    pub fn call(name: impl Into<String>, args: Vec<Expr>, span: Span) -> Self {
        Expr::Call(CallExpr::new(name, args, span))
    }

    /// Create a duration literal expression
    pub fn duration(nanos: i64, span: Span) -> Self {
        Expr::Literal(Literal::duration(nanos, span))
    }

    /// Check if this is a literal null
    pub fn is_null_literal(&self) -> bool {
        matches!(
            self,
            Expr::Literal(Literal {
                kind: LiteralKind::Null,
                ..
            })
        )
    }

    /// Create an exists expression
    pub fn exists(binding_name: impl Into<String>, span: Span) -> Self {
        Expr::Exists(Box::new(ExistsExpr::new(binding_name, span)))
    }
}

/// A literal value
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Literal {
    pub kind: LiteralKind,
    pub span: Span,
}

impl Literal {
    pub fn int(value: i64, span: Span) -> Self {
        Self {
            kind: LiteralKind::Int(value),
            span,
        }
    }

    pub fn float(value: f64, span: Span) -> Self {
        Self {
            kind: LiteralKind::Float(value),
            span,
        }
    }

    pub fn string(value: impl Into<String>, span: Span) -> Self {
        Self {
            kind: LiteralKind::String(value.into()),
            span,
        }
    }

    pub fn bool(value: bool, span: Span) -> Self {
        Self {
            kind: LiteralKind::Bool(value),
            span,
        }
    }

    pub fn null(span: Span) -> Self {
        Self {
            kind: LiteralKind::Null,
            span,
        }
    }

    pub fn duration(nanos: i64, span: Span) -> Self {
        Self {
            kind: LiteralKind::Duration(nanos),
            span,
        }
    }
}

impl fmt::Display for Literal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            LiteralKind::Int(n) => write!(f, "{}", n),
            LiteralKind::Float(n) => write!(f, "{}", n),
            LiteralKind::String(s) => write!(f, "\"{}\"", s),
            LiteralKind::Bool(b) => write!(f, "{}", b),
            LiteralKind::Null => write!(f, "null"),
            LiteralKind::Duration(ns) => write!(f, "{}ns", ns),
        }
    }
}

/// Literal value kinds
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum LiteralKind {
    Int(i64),
    Float(f64),
    String(String),
    Bool(bool),
    Null,
    /// Duration in nanoseconds
    Duration(i64),
}

/// A field reference (e.g., span.name, span.attributes.http.method)
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldRef {
    /// Path parts (e.g., ["span", "attributes", "http", "method"])
    pub parts: Vec<String>,
    /// Source span
    pub span: Span,
}

impl FieldRef {
    pub fn new(parts: Vec<String>, span: Span) -> Self {
        Self { parts, span }
    }

    /// Get the root of the field reference
    pub fn root(&self) -> Option<&str> {
        self.parts.first().map(|s| s.as_str())
    }

    /// Check if this is a span field
    pub fn is_span_field(&self) -> bool {
        self.root() == Some("span")
    }

    /// Check if this is a trace field
    pub fn is_trace_field(&self) -> bool {
        self.root() == Some("trace")
    }

    /// Get the attribute path if this is a span.attributes reference
    pub fn attribute_path(&self) -> Option<&[String]> {
        if self.parts.len() >= 3 && self.parts[0] == "span" && self.parts[1] == "attributes" {
            Some(&self.parts[2..])
        } else {
            None
        }
    }
}

impl fmt::Display for FieldRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.parts.join("."))
    }
}

/// A binary expression
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BinaryExpr {
    pub left: Expr,
    pub op: BinaryOp,
    pub right: Expr,
    pub span: Span,
}

impl BinaryExpr {
    pub fn new(left: Expr, op: BinaryOp, right: Expr, span: Span) -> Self {
        Self {
            left,
            op,
            right,
            span,
        }
    }
}

/// Binary operators
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BinaryOp {
    // Comparison
    Eq,
    Neq,
    Lt,
    Lte,
    Gt,
    Gte,
    /// Regex pattern matching (e.g., span.name matches "http\\..*")
    Matches,
    /// Full-text search (e.g., span.message match "error timeout")
    Match,

    // Logical
    And,
    Or,

    // Arithmetic
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

impl BinaryOp {
    /// Get the precedence of this operator (higher = binds tighter)
    pub fn precedence(&self) -> u8 {
        match self {
            BinaryOp::Or => 1,
            BinaryOp::And => 2,
            BinaryOp::Eq
            | BinaryOp::Neq
            | BinaryOp::Lt
            | BinaryOp::Lte
            | BinaryOp::Gt
            | BinaryOp::Gte
            | BinaryOp::Matches
            | BinaryOp::Match => 3,
            BinaryOp::Add | BinaryOp::Sub => 4,
            BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod => 5,
        }
    }

    /// Check if this is a comparison operator
    pub fn is_comparison(&self) -> bool {
        matches!(
            self,
            BinaryOp::Eq
                | BinaryOp::Neq
                | BinaryOp::Lt
                | BinaryOp::Lte
                | BinaryOp::Gt
                | BinaryOp::Gte
                | BinaryOp::Matches
                | BinaryOp::Match
        )
    }

    /// Check if this is a logical operator
    pub fn is_logical(&self) -> bool {
        matches!(self, BinaryOp::And | BinaryOp::Or)
    }

    /// Check if this is a text search operator (uses text index)
    pub fn is_text_search(&self) -> bool {
        matches!(self, BinaryOp::Match)
    }
}

impl fmt::Display for BinaryOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BinaryOp::Eq => write!(f, "="),
            BinaryOp::Neq => write!(f, "!="),
            BinaryOp::Lt => write!(f, "<"),
            BinaryOp::Lte => write!(f, "<="),
            BinaryOp::Gt => write!(f, ">"),
            BinaryOp::Gte => write!(f, ">="),
            BinaryOp::Matches => write!(f, "matches"),
            BinaryOp::Match => write!(f, "match"),
            BinaryOp::And => write!(f, "and"),
            BinaryOp::Or => write!(f, "or"),
            BinaryOp::Add => write!(f, "+"),
            BinaryOp::Sub => write!(f, "-"),
            BinaryOp::Mul => write!(f, "*"),
            BinaryOp::Div => write!(f, "/"),
            BinaryOp::Mod => write!(f, "%"),
        }
    }
}

/// A unary expression
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UnaryExpr {
    pub op: UnaryOp,
    pub operand: Expr,
    pub span: Span,
}

impl UnaryExpr {
    pub fn new(op: UnaryOp, operand: Expr, span: Span) -> Self {
        Self { op, operand, span }
    }
}

/// Unary operators
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnaryOp {
    /// Logical negation
    Not,
    /// Arithmetic negation
    Neg,
}

impl fmt::Display for UnaryOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UnaryOp::Not => write!(f, "not"),
            UnaryOp::Neg => write!(f, "-"),
        }
    }
}

/// A function call expression
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CallExpr {
    /// Function name
    pub name: String,
    /// Arguments
    pub args: Vec<Expr>,
    /// Source span
    pub span: Span,
}

impl CallExpr {
    pub fn new(name: impl Into<String>, args: Vec<Expr>, span: Span) -> Self {
        Self {
            name: name.into(),
            args,
            span,
        }
    }
}

/// An IN expression
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InExpr {
    /// Expression to test
    pub expr: Expr,
    /// Values to test against
    pub values: Vec<Expr>,
    /// Whether this is NOT IN
    pub negated: bool,
    /// Source span
    pub span: Span,
}

impl InExpr {
    pub fn new(expr: Expr, values: Vec<Expr>, negated: bool, span: Span) -> Self {
        Self {
            expr,
            values,
            negated,
            span,
        }
    }
}

/// An IS NULL expression
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IsNullExpr {
    /// Expression to test
    pub expr: Expr,
    /// Whether this is IS NOT NULL
    pub negated: bool,
    /// Source span
    pub span: Span,
}

impl IsNullExpr {
    pub fn new(expr: Expr, negated: bool, span: Span) -> Self {
        Self {
            expr,
            negated,
            span,
        }
    }
}

/// A BETWEEN expression (x BETWEEN low AND high)
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BetweenExpr {
    /// Expression to test
    pub expr: Expr,
    /// Lower bound (inclusive)
    pub low: Expr,
    /// Upper bound (inclusive)
    pub high: Expr,
    /// Whether this is NOT BETWEEN
    pub negated: bool,
    /// Source span
    pub span: Span,
}

impl BetweenExpr {
    pub fn new(expr: Expr, low: Expr, high: Expr, negated: bool, span: Span) -> Self {
        Self {
            expr,
            low,
            high,
            negated,
            span,
        }
    }
}

/// A CASE expression (CASE WHEN condition THEN result ... ELSE default END)
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaseExpr {
    /// WHEN/THEN branches: (condition, result) pairs
    pub branches: Vec<(Expr, Expr)>,
    /// ELSE branch (optional)
    pub else_branch: Option<Box<Expr>>,
    /// Source span
    pub span: Span,
}

impl CaseExpr {
    pub fn new(branches: Vec<(Expr, Expr)>, else_branch: Option<Expr>, span: Span) -> Self {
        Self {
            branches,
            else_branch: else_branch.map(Box::new),
            span,
        }
    }
}

/// An EXISTS expression (exists binding_name)
///
/// References a let-bound span pattern and checks if it exists:
/// ```text
/// let slow_span = span(duration_ms > 1000);
/// from traces() | where exists slow_span
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExistsExpr {
    /// The name of the binding to check
    pub binding_name: String,
    /// Source span
    pub span: Span,
}

impl ExistsExpr {
    pub fn new(binding_name: impl Into<String>, span: Span) -> Self {
        Self {
            binding_name: binding_name.into(),
            span,
        }
    }
}

/// Aggregate function kinds
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AggregateKind {
    /// Count all rows or non-null values
    Count,
    /// Count distinct values
    CountDistinct,
    /// Sum of numeric values
    Sum,
    /// Average of numeric values
    Avg,
    /// Minimum value
    Min,
    /// Maximum value
    Max,
    /// 50th percentile (median)
    P50,
    /// 90th percentile
    P90,
    /// 95th percentile
    P95,
    /// 99th percentile
    P99,
}

impl AggregateKind {
    /// Parse from function name
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_lowercase().as_str() {
            "count" => Some(AggregateKind::Count),
            "sum" => Some(AggregateKind::Sum),
            "avg" => Some(AggregateKind::Avg),
            "min" => Some(AggregateKind::Min),
            "max" => Some(AggregateKind::Max),
            "p50" => Some(AggregateKind::P50),
            "p90" => Some(AggregateKind::P90),
            "p95" => Some(AggregateKind::P95),
            "p99" => Some(AggregateKind::P99),
            _ => None,
        }
    }

    /// Check if this aggregate requires an argument
    pub fn requires_arg(&self) -> bool {
        !matches!(self, AggregateKind::Count)
    }

    /// Get the function name
    pub fn name(&self) -> &'static str {
        match self {
            AggregateKind::Count => "count",
            AggregateKind::CountDistinct => "count",
            AggregateKind::Sum => "sum",
            AggregateKind::Avg => "avg",
            AggregateKind::Min => "min",
            AggregateKind::Max => "max",
            AggregateKind::P50 => "p50",
            AggregateKind::P90 => "p90",
            AggregateKind::P95 => "p95",
            AggregateKind::P99 => "p99",
        }
    }
}

impl fmt::Display for AggregateKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AggregateKind::Count => write!(f, "count"),
            AggregateKind::CountDistinct => write!(f, "count_distinct"),
            AggregateKind::Sum => write!(f, "sum"),
            AggregateKind::Avg => write!(f, "avg"),
            AggregateKind::Min => write!(f, "min"),
            AggregateKind::Max => write!(f, "max"),
            AggregateKind::P50 => write!(f, "p50"),
            AggregateKind::P90 => write!(f, "p90"),
            AggregateKind::P95 => write!(f, "p95"),
            AggregateKind::P99 => write!(f, "p99"),
        }
    }
}

/// An aggregate function expression
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AggregateExpr {
    /// The aggregate function kind
    pub kind: AggregateKind,
    /// The argument expression (None for count(*) or count())
    pub arg: Option<Box<Expr>>,
    /// Whether this is DISTINCT (only for count)
    pub distinct: bool,
    /// Source span
    pub span: Span,
}

impl AggregateExpr {
    /// Create a new aggregate expression
    pub fn new(kind: AggregateKind, arg: Option<Expr>, distinct: bool, span: Span) -> Self {
        Self {
            kind,
            arg: arg.map(Box::new),
            distinct,
            span,
        }
    }

    /// Create a count(*) expression
    pub fn count_all(span: Span) -> Self {
        Self::new(AggregateKind::Count, None, false, span)
    }

    /// Create a count(expr) expression
    pub fn count(expr: Expr, span: Span) -> Self {
        Self::new(AggregateKind::Count, Some(expr), false, span)
    }

    /// Create a count(distinct expr) expression
    pub fn count_distinct(expr: Expr, span: Span) -> Self {
        Self::new(AggregateKind::CountDistinct, Some(expr), true, span)
    }

    /// Create a sum(expr) expression
    pub fn sum(expr: Expr, span: Span) -> Self {
        Self::new(AggregateKind::Sum, Some(expr), false, span)
    }

    /// Create an avg(expr) expression
    pub fn avg(expr: Expr, span: Span) -> Self {
        Self::new(AggregateKind::Avg, Some(expr), false, span)
    }

    /// Create a min(expr) expression
    pub fn min(expr: Expr, span: Span) -> Self {
        Self::new(AggregateKind::Min, Some(expr), false, span)
    }

    /// Create a max(expr) expression
    pub fn max(expr: Expr, span: Span) -> Self {
        Self::new(AggregateKind::Max, Some(expr), false, span)
    }
}

impl fmt::Display for AggregateExpr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}(", self.kind.name())?;
        if self.distinct {
            write!(f, "distinct ")?;
        }
        if let Some(arg) = &self.arg {
            write!(f, "{}", arg.span().start)?;
        } else {
            write!(f, "*")?;
        }
        write!(f, ")")
    }
}

// =============================================================================
// Subquery Expression Types
// =============================================================================

/// A scalar subquery expression
///
/// Returns a single value from a subquery. Used in SELECT or WHERE clauses:
/// ```sql
/// SELECT name, (SELECT COUNT(*) FROM orders WHERE orders.user_id = users.id) as order_count
/// FROM users;
///
/// SELECT * FROM spans WHERE duration_ms > (SELECT AVG(duration_ms) FROM spans);
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScalarSubqueryExpr {
    /// The subquery AST stored as JSON for serialization
    /// At runtime, this is parsed back into a Query
    pub query_json: serde_json::Value,
    /// Source span
    pub span: Span,
}

impl ScalarSubqueryExpr {
    pub fn new(query_json: serde_json::Value, span: Span) -> Self {
        Self { query_json, span }
    }
}

/// An EXISTS subquery expression
///
/// Returns true if the subquery returns any rows:
/// ```sql
/// SELECT * FROM users
/// WHERE EXISTS (SELECT 1 FROM orders WHERE orders.user_id = users.id);
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExistsSubqueryExpr {
    /// The subquery AST stored as JSON for serialization
    pub query_json: serde_json::Value,
    /// Whether this is NOT EXISTS
    pub negated: bool,
    /// Source span
    pub span: Span,
}

impl ExistsSubqueryExpr {
    pub fn new(query_json: serde_json::Value, negated: bool, span: Span) -> Self {
        Self {
            query_json,
            negated,
            span,
        }
    }
}

/// An IN subquery expression
///
/// Checks if a value exists in the subquery results:
/// ```sql
/// SELECT * FROM spans
/// WHERE trace_id IN (SELECT trace_id FROM spans WHERE status = 'error');
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InSubqueryExpr {
    /// The expression to check
    pub expr: Box<Expr>,
    /// The subquery AST stored as JSON for serialization
    pub query_json: serde_json::Value,
    /// Whether this is NOT IN
    pub negated: bool,
    /// Source span
    pub span: Span,
}

impl InSubqueryExpr {
    pub fn new(expr: Expr, query_json: serde_json::Value, negated: bool, span: Span) -> Self {
        Self {
            expr: Box::new(expr),
            query_json,
            negated,
            span,
        }
    }
}

// =============================================================================
// Quantified Comparison Types (ANY/ALL)
// =============================================================================

/// Quantifier for comparison with subquery (ANY or ALL)
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Quantifier {
    /// ANY/SOME - true if comparison is true for at least one value
    Any,
    /// ALL - true if comparison is true for all values
    All,
}

impl std::fmt::Display for Quantifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Quantifier::Any => write!(f, "ANY"),
            Quantifier::All => write!(f, "ALL"),
        }
    }
}

/// A quantified comparison expression (e.g., `x > ANY (SELECT ...)`)
///
/// Compares a value against all values from a subquery using a quantifier:
/// - `x op ANY (subquery)`: true if comparison is true for at least one subquery value
/// - `x op ALL (subquery)`: true if comparison is true for all subquery values
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuantifiedComparisonExpr {
    /// The left expression to compare
    pub expr: Box<Expr>,
    /// The comparison operator
    pub op: BinaryOp,
    /// The quantifier (ANY or ALL)
    pub quantifier: Quantifier,
    /// The subquery AST stored as JSON for serialization
    pub query_json: serde_json::Value,
    /// Source span
    pub span: Span,
}

impl QuantifiedComparisonExpr {
    pub fn new(
        expr: Expr,
        op: BinaryOp,
        quantifier: Quantifier,
        query_json: serde_json::Value,
        span: Span,
    ) -> Self {
        Self {
            expr: Box::new(expr),
            op,
            quantifier,
            query_json,
            span,
        }
    }
}

// =============================================================================
// Window Function Types
// =============================================================================

/// Window function kinds
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum WindowFunctionKind {
    /// ROW_NUMBER() - assigns sequential numbers to rows
    RowNumber,
    /// RANK() - assigns rank with gaps for ties
    Rank,
    /// DENSE_RANK() - assigns rank without gaps for ties
    DenseRank,
    /// NTILE(n) - divides rows into n buckets
    Ntile(u64),
    /// LEAD(expr, offset, default) - accesses next row value
    Lead,
    /// LAG(expr, offset, default) - accesses previous row value
    Lag,
    /// FIRST_VALUE(expr) - first value in window frame
    FirstValue,
    /// LAST_VALUE(expr) - last value in window frame
    LastValue,
    /// NTH_VALUE(expr, n) - nth value in window frame
    NthValue(u64),
    /// Aggregate function used as window function
    Aggregate(AggregateKind),
}

impl std::fmt::Display for WindowFunctionKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WindowFunctionKind::RowNumber => write!(f, "ROW_NUMBER"),
            WindowFunctionKind::Rank => write!(f, "RANK"),
            WindowFunctionKind::DenseRank => write!(f, "DENSE_RANK"),
            WindowFunctionKind::Ntile(n) => write!(f, "NTILE({})", n),
            WindowFunctionKind::Lead => write!(f, "LEAD"),
            WindowFunctionKind::Lag => write!(f, "LAG"),
            WindowFunctionKind::FirstValue => write!(f, "FIRST_VALUE"),
            WindowFunctionKind::LastValue => write!(f, "LAST_VALUE"),
            WindowFunctionKind::NthValue(n) => write!(f, "NTH_VALUE({})", n),
            WindowFunctionKind::Aggregate(agg) => write!(f, "{}", agg),
        }
    }
}

/// Frame mode for window functions
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrameMode {
    /// ROWS - physical rows
    Rows,
    /// RANGE - logical range based on ORDER BY values
    Range,
    /// GROUPS - groups of peer rows
    Groups,
}

impl std::fmt::Display for FrameMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameMode::Rows => write!(f, "ROWS"),
            FrameMode::Range => write!(f, "RANGE"),
            FrameMode::Groups => write!(f, "GROUPS"),
        }
    }
}

/// Frame bound for window functions
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum FrameBound {
    /// UNBOUNDED PRECEDING
    UnboundedPreceding,
    /// n PRECEDING
    Preceding(u64),
    /// CURRENT ROW
    CurrentRow,
    /// n FOLLOWING
    Following(u64),
    /// UNBOUNDED FOLLOWING
    UnboundedFollowing,
}

impl std::fmt::Display for FrameBound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameBound::UnboundedPreceding => write!(f, "UNBOUNDED PRECEDING"),
            FrameBound::Preceding(n) => write!(f, "{} PRECEDING", n),
            FrameBound::CurrentRow => write!(f, "CURRENT ROW"),
            FrameBound::Following(n) => write!(f, "{} FOLLOWING", n),
            FrameBound::UnboundedFollowing => write!(f, "UNBOUNDED FOLLOWING"),
        }
    }
}

/// Window frame specification
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowFrame {
    /// Frame mode (ROWS, RANGE, GROUPS)
    pub mode: FrameMode,
    /// Frame start bound
    pub start: FrameBound,
    /// Frame end bound (optional, defaults to CURRENT ROW)
    pub end: Option<FrameBound>,
}

impl WindowFrame {
    pub fn new(mode: FrameMode, start: FrameBound, end: Option<FrameBound>) -> Self {
        Self { mode, start, end }
    }

    /// Default frame: RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW
    pub fn default_range() -> Self {
        Self {
            mode: FrameMode::Range,
            start: FrameBound::UnboundedPreceding,
            end: Some(FrameBound::CurrentRow),
        }
    }
}

/// A window function expression
///
/// ```sql
/// ROW_NUMBER() OVER (PARTITION BY name ORDER BY duration_ms DESC)
/// SUM(duration_ms) OVER (PARTITION BY name ORDER BY ts ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING)
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowFunctionExpr {
    /// The window function kind
    pub function: WindowFunctionKind,
    /// Function arguments
    pub args: Vec<Expr>,
    /// PARTITION BY expressions
    pub partition_by: Vec<Expr>,
    /// ORDER BY expressions (stored as JSON for serialization)
    pub order_by_json: serde_json::Value,
    /// Window frame specification
    pub frame: Option<WindowFrame>,
    /// Source span
    pub span: Span,
}

impl WindowFunctionExpr {
    pub fn new(
        function: WindowFunctionKind,
        args: Vec<Expr>,
        partition_by: Vec<Expr>,
        order_by_json: serde_json::Value,
        frame: Option<WindowFrame>,
        span: Span,
    ) -> Self {
        Self {
            function,
            args,
            partition_by,
            order_by_json,
            frame,
            span,
        }
    }
}
