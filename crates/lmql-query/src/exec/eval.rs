//! Expression evaluator

use chrono::{DateTime, Datelike, Timelike, Utc};
use lmql_core::Span;

use lmql_core::AttributeValue;
use std::cell::RefCell;

use crate::ast::{BinaryOp, Expr, FieldRef, LiteralKind, Quantifier, UnaryOp};
use crate::exec::subquery::{get_cached_exists, get_cached_in, get_cached_scalar, value_to_in_key};
use crate::exec::{Row, Trace, Value};

/// Thread-local cache for constant expressions within a query execution.
/// This ensures `now()` returns the same value throughout a query.
struct EvalCache {
    /// Cached `now()` timestamp, fixed per query
    now: Option<DateTime<Utc>>,
}

impl EvalCache {
    fn new() -> Self {
        Self { now: None }
    }

    /// Get or initialize the cached `now()` value
    fn get_now(&mut self) -> DateTime<Utc> {
        *self.now.get_or_insert_with(Utc::now)
    }

    /// Reset the cache (call at the start of each query)
    fn reset(&mut self) {
        self.now = None;
    }
}

thread_local! {
    static EVAL_CACHE: RefCell<EvalCache> = RefCell::new(EvalCache::new());
}

/// Reset the expression evaluator cache.
/// Call this at the start of each query execution to ensure consistent `now()` values.
pub fn reset_eval_cache() {
    EVAL_CACHE.with(|cache| cache.borrow_mut().reset());
}

/// Get the cached `now()` value for the current query
fn cached_now() -> DateTime<Utc> {
    EVAL_CACHE.with(|cache| cache.borrow_mut().get_now())
}

tokio::task_local! {
    /// The `now()` of the query being executed. The planner (which turns
    /// `now()`/`ago()` into scan bounds) and the evaluator read the same value,
    /// so pushed-down time bounds equal the bounds the filter applies.
    static QUERY_NOW: DateTime<Utc>;
}

/// `now()` for the running query: the pinned query time when inside
/// [`with_query_now`], otherwise the per-thread cached value.
pub fn query_now() -> DateTime<Utc> {
    QUERY_NOW
        .try_with(|now| *now)
        .unwrap_or_else(|_| cached_now())
}

/// The time a plan is built at: the pinned query time when inside
/// [`with_query_now`], otherwise the current time.
pub fn planning_now() -> DateTime<Utc> {
    QUERY_NOW
        .try_with(|now| *now)
        .unwrap_or_else(|_| Utc::now())
}

/// Run `fut` with `now()` pinned to `now`.
pub async fn with_query_now<F: std::future::Future>(now: DateTime<Utc>, fut: F) -> F::Output {
    QUERY_NOW.scope(now, fut).await
}

/// Run `f` synchronously with `now()` pinned to `now`.
pub fn with_query_now_sync<R>(now: DateTime<Utc>, f: impl FnOnce() -> R) -> R {
    QUERY_NOW.sync_scope(now, f)
}

/// Something expressions can be evaluated against: it resolves field
/// references. Spans resolve `span.*` paths; rows of record scans
/// (`events()`, `metrics()`) resolve by column name.
pub trait FieldSource {
    /// The value of `field` (Null when absent).
    fn field(&self, field: &FieldRef) -> Value;
}

impl FieldSource for Span {
    fn field(&self, field: &FieldRef) -> Value {
        Evaluator::eval_field_ref(field, self)
    }
}

impl<T: FieldSource + ?Sized> FieldSource for &T {
    fn field(&self, field: &FieldRef) -> Value {
        (**self).field(field)
    }
}

impl<T: FieldSource + ?Sized> FieldSource for Box<T> {
    fn field(&self, field: &FieldRef) -> Value {
        (**self).field(field)
    }
}

/// A row evaluated by column name: `a.b.c` reads the column `a.b.c`.
pub struct RowFields<'a>(pub &'a Row);

impl FieldSource for RowFields<'_> {
    fn field(&self, field: &FieldRef) -> Value {
        let value = match field.parts.as_slice() {
            [single] => self.0.get(single.as_str()),
            parts => self.0.get(parts.join(".").as_str()),
        };
        value.cloned().unwrap_or(Value::Null)
    }
}

/// Expression evaluator
pub struct Evaluator;

impl Evaluator {
    /// Evaluate an expression against a span
    pub fn evaluate<S: FieldSource + ?Sized>(expr: &Expr, span: &S) -> Value {
        match expr {
            Expr::Literal(lit) => Self::eval_literal(&lit.kind),
            Expr::FieldRef(field) => span.field(field),
            Expr::Binary(bin) => Self::eval_binary(&bin.left, bin.op, &bin.right, span),
            Expr::Unary(un) => Self::eval_unary(un.op, &un.operand, span),
            Expr::Call(call) => Self::eval_call(&call.name, &call.args, span),
            Expr::In(in_expr) => {
                Self::eval_in(&in_expr.expr, &in_expr.values, in_expr.negated, span)
            }
            Expr::IsNull(is_null) => Self::eval_is_null(&is_null.expr, is_null.negated, span),
            Expr::Between(between) => Self::eval_between(
                &between.expr,
                &between.low,
                &between.high,
                between.negated,
                span,
            ),
            Expr::Case(case) => Self::eval_case(&case.branches, &case.else_branch, span),
            // Exists should be expanded during planning; if we see it here, return false
            Expr::Exists(_) => Value::Bool(false),
            // Subqueries - look up pre-computed results from cache
            Expr::ScalarSubquery(sq) => {
                let query_key = sq.query_json.to_string();
                get_cached_scalar(&query_key).unwrap_or(Value::Null)
            }
            Expr::ExistsSubquery(eq) => {
                let query_key = eq.query_json.to_string();
                let exists = get_cached_exists(&query_key).unwrap_or(false);
                Value::Bool(if eq.negated { !exists } else { exists })
            }
            Expr::InSubquery(iq) => {
                let query_key = iq.query_json.to_string();
                let value = Self::evaluate(&iq.expr, span);
                let value_key = value_to_in_key(&value);
                let found = get_cached_in(&query_key)
                    .map(|set| set.contains(&value_key))
                    .unwrap_or(false);
                Value::Bool(if iq.negated { !found } else { found })
            }
            Expr::QuantifiedComparison(qc) => {
                let query_key = qc.query_json.to_string();
                let left_value = Self::evaluate(&qc.expr, span);
                Self::eval_quantified_comparison(&left_value, qc.op, qc.quantifier, &query_key)
            }
            // Window functions require special handling in the window operator
            Expr::WindowFunction(_) => Value::Null,
        }
    }

    /// Evaluate an expression to a boolean (for filters)
    pub fn evaluate_bool<S: FieldSource + ?Sized>(expr: &Expr, span: &S) -> bool {
        match Self::evaluate(expr, span) {
            Value::Bool(b) => b,
            Value::Null => false,
            _ => false,
        }
    }

    /// Evaluate an expression against a trace
    pub fn evaluate_trace(expr: &Expr, trace: &Trace) -> Value {
        match expr {
            Expr::Literal(lit) => Self::eval_literal(&lit.kind),
            Expr::FieldRef(field) => Self::eval_trace_field_ref(field, trace),
            Expr::Binary(bin) => Self::eval_trace_binary(&bin.left, bin.op, &bin.right, trace),
            Expr::Unary(un) => Self::eval_trace_unary(un.op, &un.operand, trace),
            Expr::Call(call) => Self::eval_trace_call(&call.name, &call.args, trace),
            Expr::In(in_expr) => {
                Self::eval_trace_in(&in_expr.expr, &in_expr.values, in_expr.negated, trace)
            }
            Expr::IsNull(is_null) => {
                Self::eval_trace_is_null(&is_null.expr, is_null.negated, trace)
            }
            Expr::Between(between) => Self::eval_trace_between(
                &between.expr,
                &between.low,
                &between.high,
                between.negated,
                trace,
            ),
            Expr::Case(case) => Self::eval_trace_case(&case.branches, &case.else_branch, trace),
            // Exists should be expanded during planning; if we see it here, return false
            Expr::Exists(_) => Value::Bool(false),
            // Subqueries - look up pre-computed results from cache
            Expr::ScalarSubquery(sq) => {
                let query_key = sq.query_json.to_string();
                get_cached_scalar(&query_key).unwrap_or(Value::Null)
            }
            Expr::ExistsSubquery(eq) => {
                let query_key = eq.query_json.to_string();
                let exists = get_cached_exists(&query_key).unwrap_or(false);
                Value::Bool(if eq.negated { !exists } else { exists })
            }
            Expr::InSubquery(iq) => {
                let query_key = iq.query_json.to_string();
                let value = Self::evaluate_trace(&iq.expr, trace);
                let value_key = value_to_in_key(&value);
                let found = get_cached_in(&query_key)
                    .map(|set| set.contains(&value_key))
                    .unwrap_or(false);
                Value::Bool(if iq.negated { !found } else { found })
            }
            Expr::QuantifiedComparison(qc) => {
                let query_key = qc.query_json.to_string();
                let left_value = Self::evaluate_trace(&qc.expr, trace);
                Self::eval_quantified_comparison(&left_value, qc.op, qc.quantifier, &query_key)
            }
            // Window functions require special handling in the window operator
            Expr::WindowFunction(_) => Value::Null,
        }
    }

    /// Evaluate a trace expression to a boolean (for filters)
    pub fn evaluate_trace_bool(expr: &Expr, trace: &Trace) -> bool {
        match Self::evaluate_trace(expr, trace) {
            Value::Bool(b) => b,
            Value::Null => false,
            _ => false,
        }
    }

    /// Evaluate an expression with binding context (for traces after pattern match)
    /// Bindings are stored in the row with _binding:name keys
    pub fn evaluate_with_bindings(expr: &Expr, trace: &Trace, row: &Row) -> Value {
        match expr {
            Expr::Literal(lit) => Self::eval_literal(&lit.kind),
            Expr::FieldRef(field) => Self::eval_field_ref_with_bindings(field, trace, row),
            Expr::Binary(bin) => {
                let left = Self::evaluate_with_bindings(&bin.left, trace, row);
                let right = Self::evaluate_with_bindings(&bin.right, trace, row);
                Self::eval_binary_values(left, bin.op, right)
            }
            Expr::Unary(un) => {
                let val = Self::evaluate_with_bindings(&un.operand, trace, row);
                Self::eval_unary_value(un.op, val)
            }
            Expr::Call(call) => Self::eval_call_with_bindings(&call.name, &call.args, trace, row),
            Expr::In(in_expr) => {
                let val = Self::evaluate_with_bindings(&in_expr.expr, trace, row);
                let values: Vec<Value> = in_expr
                    .values
                    .iter()
                    .map(|v| Self::evaluate_with_bindings(v, trace, row))
                    .collect();
                Self::eval_in_values(val, &values, in_expr.negated)
            }
            Expr::IsNull(is_null) => {
                let val = Self::evaluate_with_bindings(&is_null.expr, trace, row);
                let is_null_result = matches!(val, Value::Null);
                Value::Bool(if is_null.negated {
                    !is_null_result
                } else {
                    is_null_result
                })
            }
            Expr::Between(between) => {
                let val = Self::evaluate_with_bindings(&between.expr, trace, row);
                let low = Self::evaluate_with_bindings(&between.low, trace, row);
                let high = Self::evaluate_with_bindings(&between.high, trace, row);
                Self::eval_between_values(val, low, high, between.negated)
            }
            Expr::Case(case) => {
                for (condition, result) in &case.branches {
                    let cond = Self::evaluate_with_bindings(condition, trace, row);
                    if matches!(cond, Value::Bool(true)) {
                        return Self::evaluate_with_bindings(result, trace, row);
                    }
                }
                if let Some(else_branch) = &case.else_branch {
                    Self::evaluate_with_bindings(else_branch, trace, row)
                } else {
                    Value::Null
                }
            }
            // Exists should be expanded during planning; if we see it here, return false
            Expr::Exists(_) => Value::Bool(false),
            // Subqueries - look up pre-computed results from cache
            Expr::ScalarSubquery(sq) => {
                let query_key = sq.query_json.to_string();
                get_cached_scalar(&query_key).unwrap_or(Value::Null)
            }
            Expr::ExistsSubquery(eq) => {
                let query_key = eq.query_json.to_string();
                let exists = get_cached_exists(&query_key).unwrap_or(false);
                Value::Bool(if eq.negated { !exists } else { exists })
            }
            Expr::InSubquery(iq) => {
                let query_key = iq.query_json.to_string();
                let value = Self::evaluate_with_bindings(&iq.expr, trace, row);
                let value_key = value_to_in_key(&value);
                let found = get_cached_in(&query_key)
                    .map(|set| set.contains(&value_key))
                    .unwrap_or(false);
                Value::Bool(if iq.negated { !found } else { found })
            }
            Expr::QuantifiedComparison(qc) => {
                let query_key = qc.query_json.to_string();
                let left_value = Self::evaluate_with_bindings(&qc.expr, trace, row);
                Self::eval_quantified_comparison(&left_value, qc.op, qc.quantifier, &query_key)
            }
            // Window functions require special handling in the window operator
            Expr::WindowFunction(_) => Value::Null,
        }
    }

    /// Evaluate a field reference with binding context
    fn eval_field_ref_with_bindings(field: &FieldRef, trace: &Trace, row: &Row) -> Value {
        if field.parts.is_empty() {
            return Value::Null;
        }

        let root = &field.parts[0];

        // Check if root is a binding name
        let binding_key = format!("_binding:{}", root);
        if let Some(Value::Span(span)) = row.get(binding_key.as_str()) {
            if field.parts.len() == 1 {
                // Just the binding name, return the whole span
                return Value::Span(span.clone());
            }
            // Resolve remaining path on the bound span
            // e.g., "a.duration_ms" becomes "span.duration_ms" evaluated on the bound span
            let span_field = FieldRef::new(
                std::iter::once("span".to_string())
                    .chain(field.parts[1..].iter().cloned())
                    .collect(),
                field.span,
            );
            return Self::eval_field_ref(&span_field, span);
        }

        // Not a binding, fall back to trace evaluation
        Self::eval_trace_field_ref(field, trace)
    }

    /// Evaluate a function call with binding context
    fn eval_call_with_bindings(name: &str, args: &[Expr], trace: &Trace, _row: &Row) -> Value {
        // For most functions, evaluate args with binding context then call trace version
        // Most trace functions don't need special binding handling
        Self::eval_trace_call(name, args, trace)
    }

    fn eval_trace_field_ref(field: &FieldRef, trace: &Trace) -> Value {
        if field.parts.is_empty() {
            return Value::Null;
        }

        // Handle trace fields
        if field.parts[0] == "trace" {
            match field.parts.get(1).map(|s| s.as_str()) {
                Some("trace_id") => return Value::String(trace.trace_id.to_string()),
                Some("span_count") => return Value::Int(trace.span_count() as i64),
                Some("duration_ms") => return Value::Int(trace.duration_ms()),
                Some("service_count") => return Value::Int(trace.service_count() as i64),
                Some("error_count") => return Value::Int(trace.error_count() as i64),
                Some("root_span_name") => {
                    if let Some(root) = &trace.root_span {
                        return Value::String(root.name.clone());
                    }
                    return Value::Null;
                }
                Some("root_service") => {
                    if let Some(root) = &trace.root_span {
                        if let Some(service) = root.resource.service_name() {
                            return Value::String(service.to_string());
                        }
                    }
                    return Value::Null;
                }
                _ => {}
            }
        }

        Value::Null
    }

    fn eval_trace_binary(left: &Expr, op: BinaryOp, right: &Expr, trace: &Trace) -> Value {
        let left_val = Self::evaluate_trace(left, trace);
        let right_val = Self::evaluate_trace(right, trace);

        match op {
            BinaryOp::Eq => Self::compare_eq(&left_val, &right_val),
            BinaryOp::Neq => Self::compare_neq(&left_val, &right_val),
            BinaryOp::Lt => Self::compare_lt(&left_val, &right_val),
            BinaryOp::Lte => Self::compare_lte(&left_val, &right_val),
            BinaryOp::Gt => Self::compare_gt(&left_val, &right_val),
            BinaryOp::Gte => Self::compare_gte(&left_val, &right_val),
            BinaryOp::Matches => Self::compare_matches(&left_val, &right_val),
            BinaryOp::Match => Self::compare_fulltext(&left_val, &right_val),
            BinaryOp::And => match (&left_val, &right_val) {
                (Value::Bool(l), Value::Bool(r)) => Value::Bool(*l && *r),
                _ => Value::Bool(false),
            },
            BinaryOp::Or => match (&left_val, &right_val) {
                (Value::Bool(l), Value::Bool(r)) => Value::Bool(*l || *r),
                _ => Value::Bool(false),
            },
            BinaryOp::Add => Self::arithmetic_add(&left_val, &right_val),
            BinaryOp::Sub => Self::arithmetic_sub(&left_val, &right_val),
            BinaryOp::Mul => Self::arithmetic_mul(&left_val, &right_val),
            BinaryOp::Div => Self::arithmetic_div(&left_val, &right_val),
            BinaryOp::Mod => Self::arithmetic_mod(&left_val, &right_val),
        }
    }

    fn eval_trace_unary(op: UnaryOp, operand: &Expr, trace: &Trace) -> Value {
        let val = Self::evaluate_trace(operand, trace);
        Self::eval_unary_value(op, val)
    }

    /// Evaluate a binary operation on two values
    fn eval_binary_values(left: Value, op: BinaryOp, right: Value) -> Value {
        match op {
            BinaryOp::Eq => Self::compare_eq(&left, &right),
            BinaryOp::Neq => Self::compare_neq(&left, &right),
            BinaryOp::Lt => Self::compare_lt(&left, &right),
            BinaryOp::Lte => Self::compare_lte(&left, &right),
            BinaryOp::Gt => Self::compare_gt(&left, &right),
            BinaryOp::Gte => Self::compare_gte(&left, &right),
            BinaryOp::Matches => Self::compare_matches(&left, &right),
            BinaryOp::Match => Self::compare_fulltext(&left, &right),
            BinaryOp::And => match (&left, &right) {
                (Value::Bool(l), Value::Bool(r)) => Value::Bool(*l && *r),
                _ => Value::Bool(false),
            },
            BinaryOp::Or => match (&left, &right) {
                (Value::Bool(l), Value::Bool(r)) => Value::Bool(*l || *r),
                _ => Value::Bool(false),
            },
            BinaryOp::Add => Self::arithmetic_add(&left, &right),
            BinaryOp::Sub => Self::arithmetic_sub(&left, &right),
            BinaryOp::Mul => Self::arithmetic_mul(&left, &right),
            BinaryOp::Div => Self::arithmetic_div(&left, &right),
            BinaryOp::Mod => Self::arithmetic_mod(&left, &right),
        }
    }

    /// Evaluate a unary operation on a value
    fn eval_unary_value(op: UnaryOp, val: Value) -> Value {
        match op {
            UnaryOp::Not => match val {
                Value::Bool(b) => Value::Bool(!b),
                _ => Value::Null,
            },
            UnaryOp::Neg => match val {
                Value::Int(n) => Value::Int(-n),
                Value::Float(n) => Value::Float(-n),
                _ => Value::Null,
            },
        }
    }

    /// Evaluate IN expression on values
    fn eval_in_values(val: Value, values: &[Value], negated: bool) -> Value {
        let found = values
            .iter()
            .any(|v| matches!(Self::compare_eq(&val, v), Value::Bool(true)));
        Value::Bool(if negated { !found } else { found })
    }

    /// Evaluate quantified comparison (ANY/ALL)
    fn eval_quantified_comparison(
        left: &Value,
        op: BinaryOp,
        quantifier: Quantifier,
        query_key: &str,
    ) -> Value {
        // Get cached subquery values
        let values = match get_cached_in(query_key) {
            Some(set) => set,
            None => return Value::Null,
        };

        // If no values, ANY returns false, ALL returns true
        if values.is_empty() {
            return Value::Bool(matches!(quantifier, Quantifier::All));
        }

        // Parse values and compare
        let results: Vec<bool> = values
            .iter()
            .map(|v| {
                // Parse the string value back to a comparable Value
                let right = Self::parse_in_value(v);
                Self::compare_with_op(left, op, &right)
            })
            .collect();

        match quantifier {
            Quantifier::Any => Value::Bool(results.iter().any(|&b| b)),
            Quantifier::All => Value::Bool(results.iter().all(|&b| b)),
        }
    }

    /// Parse a cached IN value string back to a Value
    fn parse_in_value(s: &str) -> Value {
        // Try to parse as int
        if let Ok(i) = s.parse::<i64>() {
            return Value::Int(i);
        }
        // Try to parse as float
        if let Ok(f) = s.parse::<f64>() {
            return Value::Float(f);
        }
        // Try to parse as bool
        if s == "true" {
            return Value::Bool(true);
        }
        if s == "false" {
            return Value::Bool(false);
        }
        // NULL
        if s == "NULL" {
            return Value::Null;
        }
        // Default to string
        Value::String(s.to_string())
    }

    /// Compare two values with a given operator
    fn compare_with_op(left: &Value, op: BinaryOp, right: &Value) -> bool {
        match op {
            BinaryOp::Eq => matches!(Self::compare_eq(left, right), Value::Bool(true)),
            BinaryOp::Neq => matches!(Self::compare_neq(left, right), Value::Bool(true)),
            BinaryOp::Lt => matches!(Self::compare_lt(left, right), Value::Bool(true)),
            BinaryOp::Lte => matches!(Self::compare_lte(left, right), Value::Bool(true)),
            BinaryOp::Gt => matches!(Self::compare_gt(left, right), Value::Bool(true)),
            BinaryOp::Gte => matches!(Self::compare_gte(left, right), Value::Bool(true)),
            _ => false,
        }
    }

    /// Evaluate BETWEEN expression on values
    fn eval_between_values(val: Value, low: Value, high: Value, negated: bool) -> Value {
        let gte_low = matches!(Self::compare_gte(&val, &low), Value::Bool(true));
        let lte_high = matches!(Self::compare_lte(&val, &high), Value::Bool(true));
        let in_range = gte_low && lte_high;
        Value::Bool(if negated { !in_range } else { in_range })
    }

    fn eval_trace_call(name: &str, args: &[Expr], trace: &Trace) -> Value {
        match name {
            // Time functions (use cached now() for consistency within a query)
            "now" => {
                if args.is_empty() {
                    Value::Timestamp(query_now())
                } else {
                    Value::Null
                }
            }
            "ago" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::Duration(nanos) => {
                            let duration = chrono::Duration::nanoseconds(nanos);
                            Value::Timestamp(query_now() - duration)
                        }
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "hour" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::Timestamp(ts) => Value::Int(ts.hour() as i64),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "minute" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::Timestamp(ts) => Value::Int(ts.minute() as i64),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "second" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::Timestamp(ts) => Value::Int(ts.second() as i64),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "day" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::Timestamp(ts) => Value::Int(ts.day() as i64),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "month" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::Timestamp(ts) => Value::Int(ts.month() as i64),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "year" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::Timestamp(ts) => Value::Int(ts.year() as i64),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "date" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::Timestamp(ts) => Value::String(ts.format("%Y-%m-%d").to_string()),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            // String functions
            "len" | "length" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::String(s) => Value::Int(s.len() as i64),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "lower" | "lowercase" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::String(s) => Value::String(s.to_lowercase()),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "upper" | "uppercase" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::String(s) => Value::String(s.to_uppercase()),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "contains" => {
                if args.len() == 2 {
                    let haystack = Self::evaluate_trace(&args[0], trace);
                    let needle = Self::evaluate_trace(&args[1], trace);
                    match (haystack, needle) {
                        (Value::String(h), Value::String(n)) => Value::Bool(h.contains(&n)),
                        _ => Value::Bool(false),
                    }
                } else {
                    Value::Null
                }
            }
            "starts_with" => {
                if args.len() == 2 {
                    let haystack = Self::evaluate_trace(&args[0], trace);
                    let prefix = Self::evaluate_trace(&args[1], trace);
                    match (haystack, prefix) {
                        (Value::String(h), Value::String(p)) => Value::Bool(h.starts_with(&p)),
                        _ => Value::Bool(false),
                    }
                } else {
                    Value::Null
                }
            }
            "ends_with" => {
                if args.len() == 2 {
                    let haystack = Self::evaluate_trace(&args[0], trace);
                    let suffix = Self::evaluate_trace(&args[1], trace);
                    match (haystack, suffix) {
                        (Value::String(h), Value::String(s)) => Value::Bool(h.ends_with(&s)),
                        _ => Value::Bool(false),
                    }
                } else {
                    Value::Null
                }
            }
            // Regex functions
            "regex_match" => {
                if args.len() == 2 {
                    let haystack = Self::evaluate_trace(&args[0], trace);
                    let pattern = Self::evaluate_trace(&args[1], trace);
                    Self::compare_matches(&haystack, &pattern)
                } else {
                    Value::Null
                }
            }
            "regex_extract" => {
                use super::regex_cache::get_or_compile_regex;

                if args.len() >= 2 {
                    let haystack = Self::evaluate_trace(&args[0], trace);
                    let pattern = Self::evaluate_trace(&args[1], trace);
                    let group = if args.len() >= 3 {
                        match Self::evaluate_trace(&args[2], trace) {
                            Value::Int(g) => g as usize,
                            _ => 0,
                        }
                    } else {
                        0
                    };

                    match (haystack, pattern) {
                        (Value::String(h), Value::String(p)) => match get_or_compile_regex(&p) {
                            Ok(re) => {
                                if let Some(caps) = re.captures(&h) {
                                    if let Some(m) = caps.get(group) {
                                        Value::String(m.as_str().to_string())
                                    } else {
                                        Value::Null
                                    }
                                } else {
                                    Value::Null
                                }
                            }
                            Err(_) => Value::Null,
                        },
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            // String manipulation functions
            "trim" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::String(s) => Value::String(s.trim().to_string()),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "ltrim" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::String(s) => Value::String(s.trim_start().to_string()),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "rtrim" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::String(s) => Value::String(s.trim_end().to_string()),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "split" => {
                if args.len() == 2 {
                    let haystack = Self::evaluate_trace(&args[0], trace);
                    let delimiter = Self::evaluate_trace(&args[1], trace);
                    match (haystack, delimiter) {
                        (Value::String(h), Value::String(d)) => {
                            let parts: Vec<&str> = h.split(&d).collect();
                            Value::String(parts.join(","))
                        }
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "concat" => {
                if args.is_empty() {
                    Value::String(String::new())
                } else {
                    let mut result = String::new();
                    for arg in args {
                        match Self::evaluate_trace(arg, trace) {
                            Value::String(s) => result.push_str(&s),
                            Value::Int(n) => result.push_str(&n.to_string()),
                            Value::Float(n) => result.push_str(&n.to_string()),
                            Value::Bool(b) => result.push_str(&b.to_string()),
                            Value::Null => {}
                            _ => {}
                        }
                    }
                    Value::String(result)
                }
            }
            "replace" => {
                if args.len() == 3 {
                    let haystack = Self::evaluate_trace(&args[0], trace);
                    let old = Self::evaluate_trace(&args[1], trace);
                    let new = Self::evaluate_trace(&args[2], trace);
                    match (haystack, old, new) {
                        (Value::String(h), Value::String(o), Value::String(n)) => {
                            Value::String(h.replace(&o, &n))
                        }
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "substr" | "substring" => {
                if args.len() >= 2 {
                    let haystack = Self::evaluate_trace(&args[0], trace);
                    let start = Self::evaluate_trace(&args[1], trace);
                    let length = if args.len() >= 3 {
                        Some(Self::evaluate_trace(&args[2], trace))
                    } else {
                        None
                    };

                    match (haystack, start, length) {
                        (Value::String(h), Value::Int(s), None) => {
                            let start_idx = s.max(0) as usize;
                            if start_idx >= h.len() {
                                Value::String(String::new())
                            } else {
                                Value::String(h[start_idx..].to_string())
                            }
                        }
                        (Value::String(h), Value::Int(s), Some(Value::Int(l))) => {
                            let start_idx = s.max(0) as usize;
                            let len = l.max(0) as usize;
                            if start_idx >= h.len() {
                                Value::String(String::new())
                            } else {
                                let end_idx = (start_idx + len).min(h.len());
                                Value::String(h[start_idx..end_idx].to_string())
                            }
                        }
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            // Coalesce & Conditional functions
            "coalesce" => {
                if args.is_empty() {
                    return Value::Null;
                }
                for arg in args {
                    let val = Self::evaluate_trace(arg, trace);
                    if !val.is_null() {
                        return val;
                    }
                }
                Value::Null
            }
            "nullif" => {
                if args.len() != 2 {
                    return Value::Null;
                }
                let val1 = Self::evaluate_trace(&args[0], trace);
                let val2 = Self::evaluate_trace(&args[1], trace);
                match Self::compare_eq(&val1, &val2) {
                    Value::Bool(true) => Value::Null,
                    _ => val1,
                }
            }
            "if" => {
                if args.len() != 3 {
                    return Value::Null;
                }
                let condition = Self::evaluate_trace(&args[0], trace);
                match condition {
                    Value::Bool(true) => Self::evaluate_trace(&args[1], trace),
                    Value::Bool(false) => Self::evaluate_trace(&args[2], trace),
                    _ => Value::Null,
                }
            }
            // Math functions
            "abs" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::Int(n) => Value::Int(n.abs()),
                        Value::Float(n) => Value::Float(n.abs()),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "round" => {
                if args.is_empty() {
                    return Value::Null;
                }
                let val = Self::evaluate_trace(&args[0], trace);
                let decimals = if args.len() >= 2 {
                    match Self::evaluate_trace(&args[1], trace) {
                        Value::Int(d) => d.max(0) as i32,
                        _ => 0,
                    }
                } else {
                    0
                };
                match val {
                    Value::Int(n) => Value::Int(n),
                    Value::Float(n) => {
                        if decimals == 0 {
                            Value::Int(n.round() as i64)
                        } else {
                            let factor = 10f64.powi(decimals);
                            Value::Float((n * factor).round() / factor)
                        }
                    }
                    _ => Value::Null,
                }
            }
            "floor" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::Int(n) => Value::Int(n),
                        Value::Float(n) => Value::Int(n.floor() as i64),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "ceil" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::Int(n) => Value::Int(n),
                        Value::Float(n) => Value::Int(n.ceil() as i64),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "sqrt" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::Int(n) if n >= 0 => Value::Float((n as f64).sqrt()),
                        Value::Float(n) if n >= 0.0 => Value::Float(n.sqrt()),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "pow" => {
                if args.len() == 2 {
                    let base = Self::evaluate_trace(&args[0], trace);
                    let exp = Self::evaluate_trace(&args[1], trace);
                    match (base, exp) {
                        (Value::Int(b), Value::Int(e)) => {
                            if (0..=63).contains(&e) {
                                Value::Int(b.pow(e as u32))
                            } else {
                                Value::Float((b as f64).powi(e as i32))
                            }
                        }
                        (Value::Float(b), Value::Int(e)) => Value::Float(b.powi(e as i32)),
                        (Value::Int(b), Value::Float(e)) => Value::Float((b as f64).powf(e)),
                        (Value::Float(b), Value::Float(e)) => Value::Float(b.powf(e)),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "log" => {
                if args.is_empty() {
                    return Value::Null;
                }
                let val = Self::evaluate_trace(&args[0], trace);
                let base = if args.len() >= 2 {
                    match Self::evaluate_trace(&args[1], trace) {
                        Value::Int(b) if b > 0 => b as f64,
                        Value::Float(b) if b > 0.0 => b,
                        _ => std::f64::consts::E,
                    }
                } else {
                    std::f64::consts::E
                };
                match val {
                    Value::Int(n) if n > 0 => Value::Float((n as f64).log(base)),
                    Value::Float(n) if n > 0.0 => Value::Float(n.log(base)),
                    _ => Value::Null,
                }
            }
            "min" => {
                if args.len() == 2 {
                    let a = Self::evaluate_trace(&args[0], trace);
                    let b = Self::evaluate_trace(&args[1], trace);
                    match (&a, &b) {
                        (Value::Int(x), Value::Int(y)) => Value::Int(*x.min(y)),
                        (Value::Float(x), Value::Float(y)) => Value::Float(x.min(*y)),
                        (Value::Int(x), Value::Float(y)) => Value::Float((*x as f64).min(*y)),
                        (Value::Float(x), Value::Int(y)) => Value::Float(x.min(*y as f64)),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "max" => {
                if args.len() == 2 {
                    let a = Self::evaluate_trace(&args[0], trace);
                    let b = Self::evaluate_trace(&args[1], trace);
                    match (&a, &b) {
                        (Value::Int(x), Value::Int(y)) => Value::Int(*x.max(y)),
                        (Value::Float(x), Value::Float(y)) => Value::Float(x.max(*y)),
                        (Value::Int(x), Value::Float(y)) => Value::Float((*x as f64).max(*y)),
                        (Value::Float(x), Value::Int(y)) => Value::Float(x.max(*y as f64)),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            // Type conversion functions
            "to_int" | "int" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::Int(n) => Value::Int(n),
                        Value::Float(n) => Value::Int(n as i64),
                        Value::String(s) => {
                            s.parse::<i64>().ok().map(Value::Int).unwrap_or(Value::Null)
                        }
                        Value::Bool(b) => Value::Int(if b { 1 } else { 0 }),
                        Value::Duration(ns) => Value::Int(ns),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "to_float" | "float" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::Int(n) => Value::Float(n as f64),
                        Value::Float(n) => Value::Float(n),
                        Value::String(s) => s
                            .parse::<f64>()
                            .ok()
                            .map(Value::Float)
                            .unwrap_or(Value::Null),
                        Value::Bool(b) => Value::Float(if b { 1.0 } else { 0.0 }),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "to_string" | "str" => {
                if let Some(arg) = args.first() {
                    let val = Self::evaluate_trace(arg, trace);
                    match val {
                        Value::Null => Value::Null,
                        other => Value::String(other.to_string()),
                    }
                } else {
                    Value::Null
                }
            }
            "to_bool" | "bool" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate_trace(arg, trace) {
                        Value::Bool(b) => Value::Bool(b),
                        Value::Int(n) => Value::Bool(n != 0),
                        Value::Float(n) => Value::Bool(n != 0.0),
                        Value::String(s) => {
                            let lower = s.to_lowercase();
                            Value::Bool(lower == "true" || lower == "1" || lower == "yes")
                        }
                        Value::Null => Value::Bool(false),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            // __exists_pattern: Check if any span in the trace matches the predicate
            // This is expanded from `exists binding_name` during planning
            "__exists_pattern" => {
                if let Some(predicate) = args.first() {
                    // Iterate through all spans in the trace
                    for span in &trace.spans {
                        // Evaluate the predicate against this span
                        if Self::evaluate_bool(predicate, span) {
                            return Value::Bool(true);
                        }
                    }
                    Value::Bool(false)
                } else {
                    // No predicate means "any span exists"
                    Value::Bool(!trace.spans.is_empty())
                }
            }

            // ============ Structural Operators ============
            // These operators check if any pair of spans matching the predicates
            // have the specified structural relationship

            // parent_of(predicate1, predicate2): returns true if any span matching predicate1
            // is the direct parent of any span matching predicate2
            "parent_of" => {
                if args.len() == 2 {
                    let pred1 = &args[0];
                    let pred2 = &args[1];

                    // Find all spans matching each predicate
                    for span1 in &trace.spans {
                        if Self::evaluate_bool(pred1, span1) {
                            for span2 in &trace.spans {
                                if Self::evaluate_bool(pred2, span2)
                                    && trace.is_parent_of(span1, span2)
                                {
                                    return Value::Bool(true);
                                }
                            }
                        }
                    }
                    Value::Bool(false)
                } else {
                    Value::Null
                }
            }

            // child_of(predicate1, predicate2): returns true if any span matching predicate1
            // is the direct child of any span matching predicate2
            "child_of" => {
                if args.len() == 2 {
                    let pred1 = &args[0];
                    let pred2 = &args[1];

                    for span1 in &trace.spans {
                        if Self::evaluate_bool(pred1, span1) {
                            for span2 in &trace.spans {
                                if Self::evaluate_bool(pred2, span2)
                                    && trace.is_child_of(span1, span2)
                                {
                                    return Value::Bool(true);
                                }
                            }
                        }
                    }
                    Value::Bool(false)
                } else {
                    Value::Null
                }
            }

            // ancestor_of(predicate1, predicate2): returns true if any span matching predicate1
            // is an ancestor (direct or indirect parent) of any span matching predicate2
            "ancestor_of" => {
                if args.len() == 2 {
                    let pred1 = &args[0];
                    let pred2 = &args[1];

                    for span1 in &trace.spans {
                        if Self::evaluate_bool(pred1, span1) {
                            for span2 in &trace.spans {
                                if Self::evaluate_bool(pred2, span2)
                                    && trace.is_ancestor_of(span1, span2)
                                {
                                    return Value::Bool(true);
                                }
                            }
                        }
                    }
                    Value::Bool(false)
                } else {
                    Value::Null
                }
            }

            // descendant_of(predicate1, predicate2): returns true if any span matching predicate1
            // is a descendant (direct or indirect child) of any span matching predicate2
            "descendant_of" => {
                if args.len() == 2 {
                    let pred1 = &args[0];
                    let pred2 = &args[1];

                    for span1 in &trace.spans {
                        if Self::evaluate_bool(pred1, span1) {
                            for span2 in &trace.spans {
                                if Self::evaluate_bool(pred2, span2)
                                    && trace.is_descendant_of(span1, span2)
                                {
                                    return Value::Bool(true);
                                }
                            }
                        }
                    }
                    Value::Bool(false)
                } else {
                    Value::Null
                }
            }

            _ => Value::Null,
        }
    }

    fn eval_trace_in(expr: &Expr, values: &[Expr], negated: bool, trace: &Trace) -> Value {
        let target = Self::evaluate_trace(expr, trace);
        let mut found = false;

        for value_expr in values {
            let value = Self::evaluate_trace(value_expr, trace);
            if let Value::Bool(true) = Self::compare_eq(&target, &value) {
                found = true;
                break;
            }
        }

        Value::Bool(if negated { !found } else { found })
    }

    fn eval_trace_is_null(expr: &Expr, negated: bool, trace: &Trace) -> Value {
        let value = Self::evaluate_trace(expr, trace);
        let is_null = matches!(value, Value::Null);
        Value::Bool(if negated { !is_null } else { is_null })
    }

    fn eval_literal(kind: &LiteralKind) -> Value {
        match kind {
            LiteralKind::Int(n) => Value::Int(*n),
            LiteralKind::Float(n) => Value::Float(*n),
            LiteralKind::String(s) => Value::String(s.clone()),
            LiteralKind::Bool(b) => Value::Bool(*b),
            LiteralKind::Null => Value::Null,
            LiteralKind::Duration(ns) => Value::Duration(*ns),
        }
    }

    fn eval_field_ref(field: &FieldRef, span: &Span) -> Value {
        if field.parts.is_empty() {
            return Value::Null;
        }

        // Handle span fields
        if field.parts[0] == "span" {
            if field.parts.len() == 1 {
                return Value::Span(Box::new(span.clone()));
            }

            match field.parts.get(1).map(|s| s.as_str()) {
                Some("name") => return Value::String(span.name.clone()),
                Some("project") => return Value::String(span.project.clone()),
                Some("trace_id") => return Value::String(span.context.trace_id.to_string()),
                Some("span_id") => return Value::String(span.context.span_id.to_string()),
                Some("parent_id") => {
                    if let Some(parent) = &span.parent_span_id {
                        return Value::String(parent.to_string());
                    } else {
                        return Value::Null;
                    }
                }
                Some("start_time") => return Value::Timestamp(span.start_time),
                Some("end_time") => return Value::Timestamp(span.end_time),
                Some("duration_ms") => {
                    let duration = span.end_time - span.start_time;
                    return Value::Int(duration.num_milliseconds());
                }
                Some("duration_ns") => {
                    let duration = span.end_time - span.start_time;
                    return Value::Duration(duration.num_nanoseconds().unwrap_or(0));
                }
                Some("status") => return Value::String(span.status.to_string()),
                Some("kind") => return Value::String(span.kind.to_string()),
                // Short spellings of the resource's `service.name`.
                Some("service") | Some("service_name") if field.parts.len() == 2 => {
                    return match span.resource.service_name() {
                        Some(name) => Value::String(name.to_string()),
                        None => Value::Null,
                    };
                }
                Some("attributes") if field.parts.len() > 2 => {
                    // Handle span.attributes.X path
                    let attr_path = &field.parts[2..];
                    return Self::get_attribute(span, attr_path);
                }
                Some("resource")
                    // Handle span.resource.X path
                    if field.parts.len() > 2 => {
                        let resource_path = &field.parts[2..];
                        return Self::get_resource(span, resource_path);
                    }
                _ => {}
            }
        }

        Value::Null
    }

    fn get_resource(span: &Span, path: &[String]) -> Value {
        if path.is_empty() {
            return Value::Null;
        }

        // `span.resource.service_name` is the standard alias of `service.name`
        // (the same column query results use), never a literal attribute.
        if path.len() == 1 && path[0] == "service_name" {
            return match span.resource.service_name() {
                Some(name) => Value::String(name.to_string()),
                None => Value::Null,
            };
        }
        let key = path.join(".");
        match span.resource.attributes.get(&key) {
            Some(resource_value) => Self::attr_value_to_value(resource_value),
            None => Value::Null,
        }
    }

    fn get_attribute(span: &Span, path: &[String]) -> Value {
        if path.is_empty() {
            return Value::Null;
        }

        let key = path.join(".");
        if let Some(attr_value) = span.attributes.get(&key) {
            Self::attr_value_to_value(attr_value)
        } else {
            Value::Null
        }
    }

    fn attr_value_to_value(attr: &AttributeValue) -> Value {
        match attr {
            AttributeValue::String(s) => Value::String(s.clone()),
            AttributeValue::Int(n) => Value::Int(*n),
            AttributeValue::Float(n) => Value::Float(*n),
            AttributeValue::Bool(b) => Value::Bool(*b),
            AttributeValue::StringArray(arr) => Value::String(format!("[{}]", arr.join(", "))),
            AttributeValue::IntArray(arr) => {
                let strs: Vec<String> = arr.iter().map(|v| v.to_string()).collect();
                Value::String(format!("[{}]", strs.join(", ")))
            }
            AttributeValue::FloatArray(arr) => {
                let strs: Vec<String> = arr.iter().map(|v| v.to_string()).collect();
                Value::String(format!("[{}]", strs.join(", ")))
            }
            AttributeValue::BoolArray(arr) => {
                let strs: Vec<String> = arr.iter().map(|v| v.to_string()).collect();
                Value::String(format!("[{}]", strs.join(", ")))
            }
        }
    }

    fn eval_binary<S: FieldSource + ?Sized>(
        left: &Expr,
        op: BinaryOp,
        right: &Expr,
        span: &S,
    ) -> Value {
        let left_val = Self::evaluate(left, span);
        let right_val = Self::evaluate(right, span);

        match op {
            // Comparison operators
            BinaryOp::Eq => Self::compare_eq(&left_val, &right_val),
            BinaryOp::Neq => Self::compare_neq(&left_val, &right_val),
            BinaryOp::Lt => Self::compare_lt(&left_val, &right_val),
            BinaryOp::Lte => Self::compare_lte(&left_val, &right_val),
            BinaryOp::Gt => Self::compare_gt(&left_val, &right_val),
            BinaryOp::Gte => Self::compare_gte(&left_val, &right_val),
            BinaryOp::Matches => Self::compare_matches(&left_val, &right_val),
            BinaryOp::Match => Self::compare_fulltext(&left_val, &right_val),

            // Logical operators
            BinaryOp::And => match (&left_val, &right_val) {
                (Value::Bool(l), Value::Bool(r)) => Value::Bool(*l && *r),
                _ => Value::Bool(false),
            },
            BinaryOp::Or => match (&left_val, &right_val) {
                (Value::Bool(l), Value::Bool(r)) => Value::Bool(*l || *r),
                _ => Value::Bool(false),
            },

            // Arithmetic operators
            BinaryOp::Add => Self::arithmetic_add(&left_val, &right_val),
            BinaryOp::Sub => Self::arithmetic_sub(&left_val, &right_val),
            BinaryOp::Mul => Self::arithmetic_mul(&left_val, &right_val),
            BinaryOp::Div => Self::arithmetic_div(&left_val, &right_val),
            BinaryOp::Mod => Self::arithmetic_mod(&left_val, &right_val),
        }
    }

    fn compare_eq(left: &Value, right: &Value) -> Value {
        match (left, right) {
            (Value::Null, Value::Null) => Value::Bool(true),
            (Value::Null, _) | (_, Value::Null) => Value::Bool(false),
            (Value::Bool(l), Value::Bool(r)) => Value::Bool(l == r),
            (Value::Int(l), Value::Int(r)) => Value::Bool(l == r),
            (Value::Float(l), Value::Float(r)) => Value::Bool((l - r).abs() < f64::EPSILON),
            (Value::Int(l), Value::Float(r)) | (Value::Float(r), Value::Int(l)) => {
                Value::Bool(((*l as f64) - r).abs() < f64::EPSILON)
            }
            (Value::String(l), Value::String(r)) => Value::Bool(l == r),
            (Value::Duration(l), Value::Duration(r)) => Value::Bool(l == r),
            // Without this, `<=` (`<` or `=`) excluded equal timestamps and
            // `>` (`not <=`) included them.
            (Value::Timestamp(l), Value::Timestamp(r)) => Value::Bool(l == r),
            (Value::Duration(l), Value::Int(r)) | (Value::Int(r), Value::Duration(l)) => {
                Value::Bool(l == r)
            }
            _ => Value::Bool(false),
        }
    }

    fn compare_neq(left: &Value, right: &Value) -> Value {
        match Self::compare_eq(left, right) {
            Value::Bool(b) => Value::Bool(!b),
            other => other,
        }
    }

    fn compare_lt(left: &Value, right: &Value) -> Value {
        match (left, right) {
            (Value::Int(l), Value::Int(r)) => Value::Bool(l < r),
            (Value::Float(l), Value::Float(r)) => Value::Bool(l < r),
            (Value::Int(l), Value::Float(r)) => Value::Bool((*l as f64) < *r),
            (Value::Float(l), Value::Int(r)) => Value::Bool(*l < (*r as f64)),
            (Value::String(l), Value::String(r)) => Value::Bool(l < r),
            (Value::Duration(l), Value::Duration(r)) => Value::Bool(l < r),
            (Value::Duration(l), Value::Int(r)) | (Value::Int(l), Value::Duration(r)) => {
                Value::Bool(l < r)
            }
            (Value::Timestamp(l), Value::Timestamp(r)) => Value::Bool(l < r),
            _ => Value::Bool(false),
        }
    }

    fn compare_lte(left: &Value, right: &Value) -> Value {
        match (Self::compare_lt(left, right), Self::compare_eq(left, right)) {
            (Value::Bool(lt), Value::Bool(eq)) => Value::Bool(lt || eq),
            _ => Value::Bool(false),
        }
    }

    fn compare_gt(left: &Value, right: &Value) -> Value {
        // a > b is equivalent to NOT(a <= b)
        match Self::compare_lte(left, right) {
            Value::Bool(b) => Value::Bool(!b),
            other => other,
        }
    }

    fn compare_gte(left: &Value, right: &Value) -> Value {
        // a >= b is equivalent to NOT(a < b)
        match Self::compare_lt(left, right) {
            Value::Bool(b) => Value::Bool(!b),
            other => other,
        }
    }

    fn compare_matches(left: &Value, right: &Value) -> Value {
        use super::regex_cache::get_or_compile_regex;

        match (left, right) {
            (Value::String(haystack), Value::String(pattern)) => {
                match get_or_compile_regex(pattern) {
                    Ok(re) => Value::Bool(re.is_match(haystack)),
                    Err(_) => Value::Bool(false), // Invalid regex returns false
                }
            }
            (Value::Null, _) | (_, Value::Null) => Value::Bool(false),
            _ => Value::Bool(false),
        }
    }

    /// Full-text search comparison (fallback when not using text index)
    /// Performs a simple word-based match: all query words must appear in the text
    fn compare_fulltext(left: &Value, right: &Value) -> Value {
        match (left, right) {
            (Value::String(haystack), Value::String(query)) => {
                let haystack_lower = haystack.to_lowercase();
                // Split query into words and check if all words are present
                let all_words_match = query
                    .split_whitespace()
                    .all(|word| haystack_lower.contains(&word.to_lowercase()));
                Value::Bool(all_words_match)
            }
            (Value::Null, _) | (_, Value::Null) => Value::Bool(false),
            _ => Value::Bool(false),
        }
    }

    fn arithmetic_add(left: &Value, right: &Value) -> Value {
        match (left, right) {
            (Value::Int(l), Value::Int(r)) => Value::Int(l + r),
            (Value::Float(l), Value::Float(r)) => Value::Float(l + r),
            (Value::Int(l), Value::Float(r)) => Value::Float(*l as f64 + r),
            (Value::Float(l), Value::Int(r)) => Value::Float(l + *r as f64),
            (Value::String(l), Value::String(r)) => Value::String(format!("{}{}", l, r)),
            (Value::Duration(l), Value::Duration(r)) => Value::Duration(l + r),
            // timestamp + duration = timestamp
            (Value::Timestamp(ts), Value::Duration(nanos)) => {
                Value::Timestamp(*ts + chrono::Duration::nanoseconds(*nanos))
            }
            (Value::Duration(nanos), Value::Timestamp(ts)) => {
                Value::Timestamp(*ts + chrono::Duration::nanoseconds(*nanos))
            }
            _ => Value::Null,
        }
    }

    fn arithmetic_sub(left: &Value, right: &Value) -> Value {
        match (left, right) {
            (Value::Int(l), Value::Int(r)) => Value::Int(l - r),
            (Value::Float(l), Value::Float(r)) => Value::Float(l - r),
            (Value::Int(l), Value::Float(r)) => Value::Float(*l as f64 - r),
            (Value::Float(l), Value::Int(r)) => Value::Float(l - *r as f64),
            (Value::Duration(l), Value::Duration(r)) => Value::Duration(l - r),
            // timestamp - duration = timestamp
            (Value::Timestamp(ts), Value::Duration(nanos)) => {
                Value::Timestamp(*ts - chrono::Duration::nanoseconds(*nanos))
            }
            // timestamp - timestamp = duration (nanoseconds)
            (Value::Timestamp(ts1), Value::Timestamp(ts2)) => {
                let diff = *ts1 - *ts2;
                Value::Duration(diff.num_nanoseconds().unwrap_or(0))
            }
            _ => Value::Null,
        }
    }

    fn arithmetic_mul(left: &Value, right: &Value) -> Value {
        match (left, right) {
            (Value::Int(l), Value::Int(r)) => Value::Int(l * r),
            (Value::Float(l), Value::Float(r)) => Value::Float(l * r),
            (Value::Int(l), Value::Float(r)) => Value::Float(*l as f64 * r),
            (Value::Float(l), Value::Int(r)) => Value::Float(l * *r as f64),
            _ => Value::Null,
        }
    }

    fn arithmetic_div(left: &Value, right: &Value) -> Value {
        match (left, right) {
            (Value::Int(l), Value::Int(r)) if *r != 0 => Value::Int(l / r),
            (Value::Float(l), Value::Float(r)) if *r != 0.0 => Value::Float(l / r),
            (Value::Int(l), Value::Float(r)) if *r != 0.0 => Value::Float(*l as f64 / r),
            (Value::Float(l), Value::Int(r)) if *r != 0 => Value::Float(l / *r as f64),
            _ => Value::Null,
        }
    }

    fn arithmetic_mod(left: &Value, right: &Value) -> Value {
        match (left, right) {
            (Value::Int(l), Value::Int(r)) if *r != 0 => Value::Int(l % r),
            _ => Value::Null,
        }
    }

    fn eval_unary<S: FieldSource + ?Sized>(op: UnaryOp, operand: &Expr, span: &S) -> Value {
        let val = Self::evaluate(operand, span);

        match op {
            UnaryOp::Not => match val {
                Value::Bool(b) => Value::Bool(!b),
                _ => Value::Null,
            },
            UnaryOp::Neg => match val {
                Value::Int(n) => Value::Int(-n),
                Value::Float(n) => Value::Float(-n),
                _ => Value::Null,
            },
        }
    }

    fn eval_call<S: FieldSource + ?Sized>(name: &str, args: &[Expr], span: &S) -> Value {
        match name {
            "count" => Value::Int(1), // Will be aggregated later
            "len" | "length" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::String(s) => Value::Int(s.len() as i64),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "lower" | "lowercase" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::String(s) => Value::String(s.to_lowercase()),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "upper" | "uppercase" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::String(s) => Value::String(s.to_uppercase()),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "contains" => {
                if args.len() == 2 {
                    let haystack = Self::evaluate(&args[0], span);
                    let needle = Self::evaluate(&args[1], span);
                    match (haystack, needle) {
                        (Value::String(h), Value::String(n)) => Value::Bool(h.contains(&n)),
                        _ => Value::Bool(false),
                    }
                } else {
                    Value::Null
                }
            }
            "starts_with" => {
                if args.len() == 2 {
                    let haystack = Self::evaluate(&args[0], span);
                    let prefix = Self::evaluate(&args[1], span);
                    match (haystack, prefix) {
                        (Value::String(h), Value::String(p)) => Value::Bool(h.starts_with(&p)),
                        _ => Value::Bool(false),
                    }
                } else {
                    Value::Null
                }
            }
            "ends_with" => {
                if args.len() == 2 {
                    let haystack = Self::evaluate(&args[0], span);
                    let suffix = Self::evaluate(&args[1], span);
                    match (haystack, suffix) {
                        (Value::String(h), Value::String(s)) => Value::Bool(h.ends_with(&s)),
                        _ => Value::Bool(false),
                    }
                } else {
                    Value::Null
                }
            }
            // Regex functions
            "regex_match" => {
                if args.len() == 2 {
                    let haystack = Self::evaluate(&args[0], span);
                    let pattern = Self::evaluate(&args[1], span);
                    Self::compare_matches(&haystack, &pattern)
                } else {
                    Value::Null
                }
            }
            "regex_extract" => {
                use super::regex_cache::get_or_compile_regex;

                if args.len() >= 2 {
                    let haystack = Self::evaluate(&args[0], span);
                    let pattern = Self::evaluate(&args[1], span);
                    let group = if args.len() >= 3 {
                        match Self::evaluate(&args[2], span) {
                            Value::Int(g) => g as usize,
                            _ => 0,
                        }
                    } else {
                        0
                    };

                    match (haystack, pattern) {
                        (Value::String(h), Value::String(p)) => match get_or_compile_regex(&p) {
                            Ok(re) => {
                                if let Some(caps) = re.captures(&h) {
                                    if let Some(m) = caps.get(group) {
                                        Value::String(m.as_str().to_string())
                                    } else {
                                        Value::Null
                                    }
                                } else {
                                    Value::Null
                                }
                            }
                            Err(_) => Value::Null,
                        },
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            // String manipulation functions
            "trim" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::String(s) => Value::String(s.trim().to_string()),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "ltrim" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::String(s) => Value::String(s.trim_start().to_string()),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "rtrim" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::String(s) => Value::String(s.trim_end().to_string()),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "split" => {
                if args.len() == 2 {
                    let haystack = Self::evaluate(&args[0], span);
                    let delimiter = Self::evaluate(&args[1], span);
                    match (haystack, delimiter) {
                        (Value::String(h), Value::String(d)) => {
                            // Return comma-joined result (array support deferred)
                            let parts: Vec<&str> = h.split(&d).collect();
                            Value::String(parts.join(","))
                        }
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "concat" => {
                if args.is_empty() {
                    Value::String(String::new())
                } else {
                    let mut result = String::new();
                    for arg in args {
                        match Self::evaluate(arg, span) {
                            Value::String(s) => result.push_str(&s),
                            Value::Int(n) => result.push_str(&n.to_string()),
                            Value::Float(n) => result.push_str(&n.to_string()),
                            Value::Bool(b) => result.push_str(&b.to_string()),
                            Value::Null => {} // Skip nulls
                            _ => {}
                        }
                    }
                    Value::String(result)
                }
            }
            "replace" => {
                if args.len() == 3 {
                    let haystack = Self::evaluate(&args[0], span);
                    let old = Self::evaluate(&args[1], span);
                    let new = Self::evaluate(&args[2], span);
                    match (haystack, old, new) {
                        (Value::String(h), Value::String(o), Value::String(n)) => {
                            Value::String(h.replace(&o, &n))
                        }
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "substr" | "substring" => {
                if args.len() >= 2 {
                    let haystack = Self::evaluate(&args[0], span);
                    let start = Self::evaluate(&args[1], span);
                    let length = if args.len() >= 3 {
                        Some(Self::evaluate(&args[2], span))
                    } else {
                        None
                    };

                    match (haystack, start, length) {
                        (Value::String(h), Value::Int(s), None) => {
                            let start_idx = s.max(0) as usize;
                            if start_idx >= h.len() {
                                Value::String(String::new())
                            } else {
                                Value::String(h[start_idx..].to_string())
                            }
                        }
                        (Value::String(h), Value::Int(s), Some(Value::Int(l))) => {
                            let start_idx = s.max(0) as usize;
                            let len = l.max(0) as usize;
                            if start_idx >= h.len() {
                                Value::String(String::new())
                            } else {
                                let end_idx = (start_idx + len).min(h.len());
                                Value::String(h[start_idx..end_idx].to_string())
                            }
                        }
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            // Coalesce & Conditional functions
            "coalesce" => {
                if args.is_empty() {
                    return Value::Null;
                }
                // Lazy evaluation: only evaluate until we find non-null
                for arg in args {
                    let val = Self::evaluate(arg, span);
                    if !val.is_null() {
                        return val;
                    }
                }
                Value::Null
            }
            "nullif" => {
                if args.len() != 2 {
                    return Value::Null;
                }
                let val1 = Self::evaluate(&args[0], span);
                let val2 = Self::evaluate(&args[1], span);
                // Reuse compare_eq for consistent equality semantics
                match Self::compare_eq(&val1, &val2) {
                    Value::Bool(true) => Value::Null,
                    _ => val1,
                }
            }
            "if" => {
                if args.len() != 3 {
                    return Value::Null;
                }
                // Evaluate condition first
                let condition = Self::evaluate(&args[0], span);
                // Short-circuit evaluation: only evaluate the branch we need
                match condition {
                    Value::Bool(true) => Self::evaluate(&args[1], span),
                    Value::Bool(false) => Self::evaluate(&args[2], span),
                    _ => Value::Null, // Non-boolean condition
                }
            }
            // Math functions
            "abs" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::Int(n) => Value::Int(n.abs()),
                        Value::Float(n) => Value::Float(n.abs()),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "round" => {
                if args.is_empty() {
                    return Value::Null;
                }
                let val = Self::evaluate(&args[0], span);
                let decimals = if args.len() >= 2 {
                    match Self::evaluate(&args[1], span) {
                        Value::Int(d) => d.max(0) as i32,
                        _ => 0,
                    }
                } else {
                    0
                };
                match val {
                    Value::Int(n) => Value::Int(n),
                    Value::Float(n) => {
                        if decimals == 0 {
                            Value::Int(n.round() as i64)
                        } else {
                            let factor = 10f64.powi(decimals);
                            Value::Float((n * factor).round() / factor)
                        }
                    }
                    _ => Value::Null,
                }
            }
            "floor" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::Int(n) => Value::Int(n),
                        Value::Float(n) => Value::Int(n.floor() as i64),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "ceil" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::Int(n) => Value::Int(n),
                        Value::Float(n) => Value::Int(n.ceil() as i64),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "sqrt" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::Int(n) if n >= 0 => Value::Float((n as f64).sqrt()),
                        Value::Float(n) if n >= 0.0 => Value::Float(n.sqrt()),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "pow" => {
                if args.len() == 2 {
                    let base = Self::evaluate(&args[0], span);
                    let exp = Self::evaluate(&args[1], span);
                    match (base, exp) {
                        (Value::Int(b), Value::Int(e)) => {
                            if (0..=63).contains(&e) {
                                Value::Int(b.pow(e as u32))
                            } else {
                                Value::Float((b as f64).powi(e as i32))
                            }
                        }
                        (Value::Float(b), Value::Int(e)) => Value::Float(b.powi(e as i32)),
                        (Value::Int(b), Value::Float(e)) => Value::Float((b as f64).powf(e)),
                        (Value::Float(b), Value::Float(e)) => Value::Float(b.powf(e)),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "log" => {
                if args.is_empty() {
                    return Value::Null;
                }
                let val = Self::evaluate(&args[0], span);
                let base = if args.len() >= 2 {
                    match Self::evaluate(&args[1], span) {
                        Value::Int(b) if b > 0 => b as f64,
                        Value::Float(b) if b > 0.0 => b,
                        _ => std::f64::consts::E,
                    }
                } else {
                    std::f64::consts::E
                };
                match val {
                    Value::Int(n) if n > 0 => Value::Float((n as f64).log(base)),
                    Value::Float(n) if n > 0.0 => Value::Float(n.log(base)),
                    _ => Value::Null,
                }
            }
            "min" => {
                if args.len() == 2 {
                    let a = Self::evaluate(&args[0], span);
                    let b = Self::evaluate(&args[1], span);
                    match (&a, &b) {
                        (Value::Int(x), Value::Int(y)) => Value::Int(*x.min(y)),
                        (Value::Float(x), Value::Float(y)) => Value::Float(x.min(*y)),
                        (Value::Int(x), Value::Float(y)) => Value::Float((*x as f64).min(*y)),
                        (Value::Float(x), Value::Int(y)) => Value::Float(x.min(*y as f64)),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "max" => {
                if args.len() == 2 {
                    let a = Self::evaluate(&args[0], span);
                    let b = Self::evaluate(&args[1], span);
                    match (&a, &b) {
                        (Value::Int(x), Value::Int(y)) => Value::Int(*x.max(y)),
                        (Value::Float(x), Value::Float(y)) => Value::Float(x.max(*y)),
                        (Value::Int(x), Value::Float(y)) => Value::Float((*x as f64).max(*y)),
                        (Value::Float(x), Value::Int(y)) => Value::Float(x.max(*y as f64)),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            // Type conversion functions
            "to_int" | "int" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::Int(n) => Value::Int(n),
                        Value::Float(n) => Value::Int(n as i64),
                        Value::String(s) => {
                            s.parse::<i64>().ok().map(Value::Int).unwrap_or(Value::Null)
                        }
                        Value::Bool(b) => Value::Int(if b { 1 } else { 0 }),
                        Value::Duration(ns) => Value::Int(ns),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "to_float" | "float" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::Int(n) => Value::Float(n as f64),
                        Value::Float(n) => Value::Float(n),
                        Value::String(s) => s
                            .parse::<f64>()
                            .ok()
                            .map(Value::Float)
                            .unwrap_or(Value::Null),
                        Value::Bool(b) => Value::Float(if b { 1.0 } else { 0.0 }),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "to_string" | "str" => {
                if let Some(arg) = args.first() {
                    let val = Self::evaluate(arg, span);
                    match val {
                        Value::Null => Value::Null,
                        other => Value::String(other.to_string()),
                    }
                } else {
                    Value::Null
                }
            }
            "to_bool" | "bool" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::Bool(b) => Value::Bool(b),
                        Value::Int(n) => Value::Bool(n != 0),
                        Value::Float(n) => Value::Bool(n != 0.0),
                        Value::String(s) => {
                            let lower = s.to_lowercase();
                            Value::Bool(lower == "true" || lower == "1" || lower == "yes")
                        }
                        Value::Null => Value::Bool(false),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            // Time functions (use cached now() for consistency within a query)
            "now" => {
                if args.is_empty() {
                    Value::Timestamp(query_now())
                } else {
                    Value::Null
                }
            }
            "ago" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::Duration(nanos) => {
                            let duration = chrono::Duration::nanoseconds(nanos);
                            Value::Timestamp(query_now() - duration)
                        }
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "hour" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::Timestamp(ts) => Value::Int(ts.hour() as i64),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "minute" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::Timestamp(ts) => Value::Int(ts.minute() as i64),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "second" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::Timestamp(ts) => Value::Int(ts.second() as i64),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "day" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::Timestamp(ts) => Value::Int(ts.day() as i64),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "month" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::Timestamp(ts) => Value::Int(ts.month() as i64),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "year" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::Timestamp(ts) => Value::Int(ts.year() as i64),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            "date" => {
                if let Some(arg) = args.first() {
                    match Self::evaluate(arg, span) {
                        Value::Timestamp(ts) => Value::String(ts.format("%Y-%m-%d").to_string()),
                        _ => Value::Null,
                    }
                } else {
                    Value::Null
                }
            }
            _ => Value::Null, // Unknown function
        }
    }

    fn eval_in<S: FieldSource + ?Sized>(
        expr: &Expr,
        values: &[Expr],
        negated: bool,
        span: &S,
    ) -> Value {
        let val = Self::evaluate(expr, span);

        let mut found = false;
        for v in values {
            let list_val = Self::evaluate(v, span);
            if let Value::Bool(true) = Self::compare_eq(&val, &list_val) {
                found = true;
                break;
            }
        }

        Value::Bool(if negated { !found } else { found })
    }

    fn eval_is_null<S: FieldSource + ?Sized>(expr: &Expr, negated: bool, span: &S) -> Value {
        let val = Self::evaluate(expr, span);
        let is_null = val.is_null();
        Value::Bool(if negated { !is_null } else { is_null })
    }

    fn eval_between<S: FieldSource + ?Sized>(
        expr: &Expr,
        low: &Expr,
        high: &Expr,
        negated: bool,
        span: &S,
    ) -> Value {
        let val = Self::evaluate(expr, span);
        let low_val = Self::evaluate(low, span);
        let high_val = Self::evaluate(high, span);

        // Check val >= low AND val <= high
        let gte_low = match Self::compare_gte(&val, &low_val) {
            Value::Bool(b) => b,
            _ => return Value::Null,
        };
        let lte_high = match Self::compare_lte(&val, &high_val) {
            Value::Bool(b) => b,
            _ => return Value::Null,
        };

        let in_range = gte_low && lte_high;
        Value::Bool(if negated { !in_range } else { in_range })
    }

    fn eval_case<S: FieldSource + ?Sized>(
        branches: &[(Expr, Expr)],
        else_branch: &Option<Box<Expr>>,
        span: &S,
    ) -> Value {
        for (condition, result) in branches {
            if let Value::Bool(true) = Self::evaluate(condition, span) {
                return Self::evaluate(result, span);
            }
        }
        // Return else branch or null
        else_branch
            .as_ref()
            .map(|e| Self::evaluate(e, span))
            .unwrap_or(Value::Null)
    }

    fn eval_trace_between(
        expr: &Expr,
        low: &Expr,
        high: &Expr,
        negated: bool,
        trace: &Trace,
    ) -> Value {
        let val = Self::evaluate_trace(expr, trace);
        let low_val = Self::evaluate_trace(low, trace);
        let high_val = Self::evaluate_trace(high, trace);

        // Check val >= low AND val <= high
        let gte_low = match Self::compare_gte(&val, &low_val) {
            Value::Bool(b) => b,
            _ => return Value::Null,
        };
        let lte_high = match Self::compare_lte(&val, &high_val) {
            Value::Bool(b) => b,
            _ => return Value::Null,
        };

        let in_range = gte_low && lte_high;
        Value::Bool(if negated { !in_range } else { in_range })
    }

    fn eval_trace_case(
        branches: &[(Expr, Expr)],
        else_branch: &Option<Box<Expr>>,
        trace: &Trace,
    ) -> Value {
        for (condition, result) in branches {
            if let Value::Bool(true) = Self::evaluate_trace(condition, trace) {
                return Self::evaluate_trace(result, trace);
            }
        }
        // Return else branch or null
        else_branch
            .as_ref()
            .map(|e| Self::evaluate_trace(e, trace))
            .unwrap_or(Value::Null)
    }
}

#[cfg(test)]
#[allow(clippy::approx_constant)] // 3.14 literals are test data, not PI
mod tests {
    use super::*;
    use crate::lexer::Span as SourceSpan;

    fn test_span() -> Span {
        Span::new("test.operation", "test-project")
            .with_attribute("http.method", "GET")
            .with_attribute("http.status_code", 200i64)
    }

    #[test]
    fn test_eval_literal() {
        let span = test_span();
        let expr = Expr::int(42, SourceSpan::default());

        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, 42),
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_eval_field_ref() {
        let span = test_span();
        let expr = Expr::field(
            vec!["span".to_string(), "name".to_string()],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "test.operation"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_eval_attribute() {
        let span = test_span();
        let expr = Expr::field(
            vec![
                "span".to_string(),
                "attributes".to_string(),
                "http.method".to_string(),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "GET"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_eval_comparison() {
        let span = test_span();
        let expr = Expr::binary(
            Expr::field(
                vec![
                    "span".to_string(),
                    "attributes".to_string(),
                    "http.status_code".to_string(),
                ],
                SourceSpan::default(),
            ),
            BinaryOp::Eq,
            Expr::int(200, SourceSpan::default()),
            SourceSpan::default(),
        );

        assert!(Evaluator::evaluate_bool(&expr, &span));
    }

    #[test]
    fn test_eval_and() {
        let span = test_span();
        let expr = Expr::binary(
            Expr::bool(true, SourceSpan::default()),
            BinaryOp::And,
            Expr::bool(true, SourceSpan::default()),
            SourceSpan::default(),
        );

        assert!(Evaluator::evaluate_bool(&expr, &span));
    }

    #[test]
    fn test_eval_or() {
        let span = test_span();
        let expr = Expr::binary(
            Expr::bool(false, SourceSpan::default()),
            BinaryOp::Or,
            Expr::bool(true, SourceSpan::default()),
            SourceSpan::default(),
        );

        assert!(Evaluator::evaluate_bool(&expr, &span));
    }

    #[test]
    fn test_eval_duration_ms() {
        let span = test_span();
        let expr = Expr::field(
            vec!["span".to_string(), "duration_ms".to_string()],
            SourceSpan::default(),
        );

        // Duration should be >= 0
        match Evaluator::evaluate(&expr, &span) {
            Value::Int(_) => {}
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_now_function() {
        let span = test_span();
        let expr = Expr::call("now", vec![], SourceSpan::default());

        match Evaluator::evaluate(&expr, &span) {
            Value::Timestamp(_) => {}
            _ => panic!("expected timestamp"),
        }
    }

    #[test]
    fn test_ago_function() {
        let span = test_span();
        // ago(1h) should return a timestamp 1 hour ago
        let duration_expr = Expr::duration(3_600_000_000_000, SourceSpan::default()); // 1h in nanos
        let expr = Expr::call("ago", vec![duration_expr], SourceSpan::default());

        match Evaluator::evaluate(&expr, &span) {
            Value::Timestamp(ts) => {
                let now = Utc::now();
                let diff = now - ts;
                // Should be approximately 1 hour (allow some tolerance)
                assert!(diff.num_minutes() >= 59 && diff.num_minutes() <= 61);
            }
            _ => panic!("expected timestamp"),
        }
    }

    #[test]
    fn test_hour_function() {
        let span = test_span();
        let ts_expr = Expr::field(
            vec!["span".to_string(), "start_time".to_string()],
            SourceSpan::default(),
        );
        let expr = Expr::call("hour", vec![ts_expr], SourceSpan::default());

        match Evaluator::evaluate(&expr, &span) {
            Value::Int(h) => {
                assert!((0..=23).contains(&h));
            }
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_day_function() {
        let span = test_span();
        let ts_expr = Expr::field(
            vec!["span".to_string(), "start_time".to_string()],
            SourceSpan::default(),
        );
        let expr = Expr::call("day", vec![ts_expr], SourceSpan::default());

        match Evaluator::evaluate(&expr, &span) {
            Value::Int(d) => {
                assert!((1..=31).contains(&d));
            }
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_date_function() {
        let span = test_span();
        let ts_expr = Expr::field(
            vec!["span".to_string(), "start_time".to_string()],
            SourceSpan::default(),
        );
        let expr = Expr::call("date", vec![ts_expr], SourceSpan::default());

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => {
                // Should be in YYYY-MM-DD format
                assert!(s.len() == 10);
                assert!(s.chars().nth(4) == Some('-'));
                assert!(s.chars().nth(7) == Some('-'));
            }
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_timestamp_minus_duration() {
        let span = test_span();
        // now() - 1h should return a timestamp
        let now_expr = Expr::call("now", vec![], SourceSpan::default());
        let duration_expr = Expr::duration(3_600_000_000_000, SourceSpan::default()); // 1h
        let expr = Expr::binary(
            now_expr,
            BinaryOp::Sub,
            duration_expr,
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::Timestamp(_) => {}
            _ => panic!("expected timestamp"),
        }
    }

    #[test]
    fn test_timestamp_plus_duration() {
        let span = test_span();
        // now() + 1h should return a timestamp
        let now_expr = Expr::call("now", vec![], SourceSpan::default());
        let duration_expr = Expr::duration(3_600_000_000_000, SourceSpan::default()); // 1h
        let expr = Expr::binary(
            now_expr,
            BinaryOp::Add,
            duration_expr,
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::Timestamp(ts) => {
                let now = Utc::now();
                let diff = ts - now;
                // Should be approximately 1 hour in the future
                assert!(diff.num_minutes() >= 59 && diff.num_minutes() <= 61);
            }
            _ => panic!("expected timestamp"),
        }
    }

    #[test]
    fn test_timestamp_comparison_with_ago() {
        let span = test_span();
        // span.start_time > ago(24h)
        let start_time_expr = Expr::field(
            vec!["span".to_string(), "start_time".to_string()],
            SourceSpan::default(),
        );
        let duration_expr = Expr::duration(86_400_000_000_000, SourceSpan::default()); // 24h
        let ago_expr = Expr::call("ago", vec![duration_expr], SourceSpan::default());
        let compare_expr = Expr::binary(
            start_time_expr,
            BinaryOp::Gt,
            ago_expr,
            SourceSpan::default(),
        );

        // This should return a boolean
        match Evaluator::evaluate(&compare_expr, &span) {
            Value::Bool(_) => {}
            _ => panic!("expected bool"),
        }
    }

    // ============ Phase 9: String & Regex Tests ============

    #[test]
    fn test_matches_operator() {
        let span = test_span();
        let left = Expr::string("GET /api/users/123", SourceSpan::default());
        let right = Expr::string("^GET /api/.*$", SourceSpan::default());
        let expr = Expr::binary(left, BinaryOp::Matches, right, SourceSpan::default());

        match Evaluator::evaluate(&expr, &span) {
            Value::Bool(b) => assert!(b),
            _ => panic!("expected bool"),
        }
    }

    #[test]
    fn test_matches_no_match() {
        let span = test_span();
        let left = Expr::string("POST /api/users", SourceSpan::default());
        let right = Expr::string("^GET .*", SourceSpan::default());
        let expr = Expr::binary(left, BinaryOp::Matches, right, SourceSpan::default());

        match Evaluator::evaluate(&expr, &span) {
            Value::Bool(b) => assert!(!b),
            _ => panic!("expected bool"),
        }
    }

    #[test]
    fn test_matches_invalid_regex() {
        let span = test_span();
        let left = Expr::string("test", SourceSpan::default());
        let right = Expr::string("[invalid", SourceSpan::default());
        let expr = Expr::binary(left, BinaryOp::Matches, right, SourceSpan::default());

        // Invalid regex should return false
        match Evaluator::evaluate(&expr, &span) {
            Value::Bool(b) => assert!(!b),
            _ => panic!("expected bool"),
        }
    }

    #[test]
    fn test_regex_match_function() {
        let span = test_span();
        let expr = Expr::call(
            "regex_match",
            vec![
                Expr::string("GET /api/v1/users", SourceSpan::default()),
                Expr::string("^GET /api/v[0-9]+", SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::Bool(b) => assert!(b),
            _ => panic!("expected bool"),
        }
    }

    #[test]
    fn test_regex_extract_function() {
        let span = test_span();
        let expr = Expr::call(
            "regex_extract",
            vec![
                Expr::string("user_123_action", SourceSpan::default()),
                Expr::string("user_([0-9]+)_", SourceSpan::default()),
                Expr::int(1, SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "123"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_regex_extract_full_match() {
        let span = test_span();
        let expr = Expr::call(
            "regex_extract",
            vec![
                Expr::string("user_123_action", SourceSpan::default()),
                Expr::string("user_([0-9]+)_([a-z]+)", SourceSpan::default()),
                Expr::int(0, SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "user_123_action"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_trim_function() {
        let span = test_span();
        let expr = Expr::call(
            "trim",
            vec![Expr::string("  hello world  ", SourceSpan::default())],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "hello world"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_ltrim_function() {
        let span = test_span();
        let expr = Expr::call(
            "ltrim",
            vec![Expr::string("  hello  ", SourceSpan::default())],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "hello  "),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_rtrim_function() {
        let span = test_span();
        let expr = Expr::call(
            "rtrim",
            vec![Expr::string("  hello  ", SourceSpan::default())],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "  hello"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_split_function() {
        let span = test_span();
        let expr = Expr::call(
            "split",
            vec![
                Expr::string("a:b:c", SourceSpan::default()),
                Expr::string(":", SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "a,b,c"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_concat_function() {
        let span = test_span();
        let expr = Expr::call(
            "concat",
            vec![
                Expr::string("hello", SourceSpan::default()),
                Expr::string(" ", SourceSpan::default()),
                Expr::string("world", SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "hello world"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_concat_mixed_types() {
        let span = test_span();
        let expr = Expr::call(
            "concat",
            vec![
                Expr::string("count: ", SourceSpan::default()),
                Expr::int(42, SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "count: 42"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_replace_function() {
        let span = test_span();
        let expr = Expr::call(
            "replace",
            vec![
                Expr::string("hello world", SourceSpan::default()),
                Expr::string("world", SourceSpan::default()),
                Expr::string("rust", SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "hello rust"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_substr_function() {
        let span = test_span();
        let expr = Expr::call(
            "substr",
            vec![
                Expr::string("hello world", SourceSpan::default()),
                Expr::int(0, SourceSpan::default()),
                Expr::int(5, SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "hello"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_substr_without_length() {
        let span = test_span();
        let expr = Expr::call(
            "substr",
            vec![
                Expr::string("hello world", SourceSpan::default()),
                Expr::int(6, SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "world"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_substr_out_of_bounds() {
        let span = test_span();
        let expr = Expr::call(
            "substr",
            vec![
                Expr::string("hello", SourceSpan::default()),
                Expr::int(100, SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, ""),
            _ => panic!("expected string"),
        }
    }

    // ============ Phase 10: Coalesce & Conditional Tests ============

    #[test]
    fn test_coalesce_returns_first_non_null() {
        let span = test_span();
        let expr = Expr::call(
            "coalesce",
            vec![
                Expr::null(SourceSpan::default()),
                Expr::string("fallback", SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "fallback"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_coalesce_returns_first_value_if_not_null() {
        let span = test_span();
        let expr = Expr::call(
            "coalesce",
            vec![
                Expr::string("first", SourceSpan::default()),
                Expr::string("second", SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "first"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_coalesce_all_nulls_returns_null() {
        let span = test_span();
        let expr = Expr::call(
            "coalesce",
            vec![
                Expr::null(SourceSpan::default()),
                Expr::null(SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        assert!(matches!(Evaluator::evaluate(&expr, &span), Value::Null));
    }

    #[test]
    fn test_coalesce_empty_args_returns_null() {
        let span = test_span();
        let expr = Expr::call("coalesce", vec![], SourceSpan::default());

        assert!(matches!(Evaluator::evaluate(&expr, &span), Value::Null));
    }

    #[test]
    fn test_coalesce_many_args() {
        let span = test_span();
        let expr = Expr::call(
            "coalesce",
            vec![
                Expr::null(SourceSpan::default()),
                Expr::null(SourceSpan::default()),
                Expr::null(SourceSpan::default()),
                Expr::int(42, SourceSpan::default()),
                Expr::string("never reached", SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, 42),
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_nullif_returns_null_when_equal() {
        let span = test_span();
        let expr = Expr::call(
            "nullif",
            vec![
                Expr::int(0, SourceSpan::default()),
                Expr::int(0, SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        assert!(matches!(Evaluator::evaluate(&expr, &span), Value::Null));
    }

    #[test]
    fn test_nullif_returns_value_when_not_equal() {
        let span = test_span();
        let expr = Expr::call(
            "nullif",
            vec![
                Expr::int(42, SourceSpan::default()),
                Expr::int(0, SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, 42),
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_nullif_with_strings() {
        let span = test_span();
        let expr = Expr::call(
            "nullif",
            vec![
                Expr::string("hello", SourceSpan::default()),
                Expr::string("hello", SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        assert!(matches!(Evaluator::evaluate(&expr, &span), Value::Null));
    }

    #[test]
    fn test_nullif_wrong_arg_count() {
        let span = test_span();
        let expr = Expr::call(
            "nullif",
            vec![Expr::int(1, SourceSpan::default())],
            SourceSpan::default(),
        );

        assert!(matches!(Evaluator::evaluate(&expr, &span), Value::Null));
    }

    #[test]
    fn test_if_returns_then_value_when_true() {
        let span = test_span();
        let expr = Expr::call(
            "if",
            vec![
                Expr::bool(true, SourceSpan::default()),
                Expr::string("yes", SourceSpan::default()),
                Expr::string("no", SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "yes"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_if_returns_else_value_when_false() {
        let span = test_span();
        let expr = Expr::call(
            "if",
            vec![
                Expr::bool(false, SourceSpan::default()),
                Expr::string("yes", SourceSpan::default()),
                Expr::string("no", SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "no"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_if_non_boolean_returns_null() {
        let span = test_span();
        let expr = Expr::call(
            "if",
            vec![
                Expr::string("not a bool", SourceSpan::default()),
                Expr::string("yes", SourceSpan::default()),
                Expr::string("no", SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        assert!(matches!(Evaluator::evaluate(&expr, &span), Value::Null));
    }

    #[test]
    fn test_if_wrong_arg_count() {
        let span = test_span();
        let expr = Expr::call(
            "if",
            vec![
                Expr::bool(true, SourceSpan::default()),
                Expr::string("only two args", SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        assert!(matches!(Evaluator::evaluate(&expr, &span), Value::Null));
    }

    #[test]
    fn test_if_returns_different_types() {
        let span = test_span();
        let expr = Expr::call(
            "if",
            vec![
                Expr::bool(true, SourceSpan::default()),
                Expr::int(42, SourceSpan::default()),
                Expr::string("fallback", SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, 42),
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_if_null_condition() {
        let span = test_span();
        let expr = Expr::call(
            "if",
            vec![
                Expr::null(SourceSpan::default()),
                Expr::string("yes", SourceSpan::default()),
                Expr::string("no", SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        assert!(matches!(Evaluator::evaluate(&expr, &span), Value::Null));
    }

    #[test]
    fn test_nested_if() {
        let span = test_span();
        // if(true, if(false, "a", "b"), "c") => "b"
        let inner_if = Expr::call(
            "if",
            vec![
                Expr::bool(false, SourceSpan::default()),
                Expr::string("a", SourceSpan::default()),
                Expr::string("b", SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        let expr = Expr::call(
            "if",
            vec![
                Expr::bool(true, SourceSpan::default()),
                inner_if,
                Expr::string("c", SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "b"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_coalesce_with_nullif() {
        let span = test_span();
        // coalesce(nullif(0, 0), -1) => -1 (since nullif(0,0) = null)
        let nullif_expr = Expr::call(
            "nullif",
            vec![
                Expr::int(0, SourceSpan::default()),
                Expr::int(0, SourceSpan::default()),
            ],
            SourceSpan::default(),
        );

        let expr = Expr::call(
            "coalesce",
            vec![nullif_expr, Expr::int(-1, SourceSpan::default())],
            SourceSpan::default(),
        );

        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, -1),
            _ => panic!("expected int"),
        }
    }

    // ============ Phase 11: Math & Type Conversion Tests ============

    #[test]
    fn test_abs_positive_int() {
        let span = test_span();
        let expr = Expr::call(
            "abs",
            vec![Expr::int(42, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, 42),
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_abs_negative_int() {
        let span = test_span();
        let expr = Expr::call(
            "abs",
            vec![Expr::int(-42, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, 42),
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_abs_float() {
        let span = test_span();
        let expr = Expr::call(
            "abs",
            vec![Expr::float(-3.14, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Float(n) => assert!((n - 3.14).abs() < 0.001),
            _ => panic!("expected float"),
        }
    }

    #[test]
    fn test_round_no_decimals() {
        let span = test_span();
        let expr = Expr::call(
            "round",
            vec![Expr::float(3.7, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, 4),
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_round_with_decimals() {
        let span = test_span();
        let expr = Expr::call(
            "round",
            vec![
                Expr::float(3.14159, SourceSpan::default()),
                Expr::int(2, SourceSpan::default()),
            ],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Float(n) => assert!((n - 3.14).abs() < 0.001),
            _ => panic!("expected float"),
        }
    }

    #[test]
    fn test_round_int_passthrough() {
        let span = test_span();
        let expr = Expr::call(
            "round",
            vec![Expr::int(42, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, 42),
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_floor() {
        let span = test_span();
        let expr = Expr::call(
            "floor",
            vec![Expr::float(3.9, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, 3),
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_floor_negative() {
        let span = test_span();
        let expr = Expr::call(
            "floor",
            vec![Expr::float(-3.1, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, -4),
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_ceil() {
        let span = test_span();
        let expr = Expr::call(
            "ceil",
            vec![Expr::float(3.1, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, 4),
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_ceil_negative() {
        let span = test_span();
        let expr = Expr::call(
            "ceil",
            vec![Expr::float(-3.9, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, -3),
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_sqrt_int() {
        let span = test_span();
        let expr = Expr::call(
            "sqrt",
            vec![Expr::int(16, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Float(n) => assert!((n - 4.0).abs() < 0.001),
            _ => panic!("expected float"),
        }
    }

    #[test]
    fn test_sqrt_float() {
        let span = test_span();
        let expr = Expr::call(
            "sqrt",
            vec![Expr::float(2.0, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Float(n) => assert!((n - 1.414).abs() < 0.01),
            _ => panic!("expected float"),
        }
    }

    #[test]
    fn test_sqrt_negative_returns_null() {
        let span = test_span();
        let expr = Expr::call(
            "sqrt",
            vec![Expr::int(-1, SourceSpan::default())],
            SourceSpan::default(),
        );
        assert!(matches!(Evaluator::evaluate(&expr, &span), Value::Null));
    }

    #[test]
    fn test_pow_int_positive_exp() {
        let span = test_span();
        let expr = Expr::call(
            "pow",
            vec![
                Expr::int(2, SourceSpan::default()),
                Expr::int(3, SourceSpan::default()),
            ],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, 8),
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_pow_float() {
        let span = test_span();
        let expr = Expr::call(
            "pow",
            vec![
                Expr::float(2.0, SourceSpan::default()),
                Expr::int(3, SourceSpan::default()),
            ],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Float(n) => assert!((n - 8.0).abs() < 0.001),
            _ => panic!("expected float"),
        }
    }

    #[test]
    fn test_pow_negative_exp() {
        let span = test_span();
        let expr = Expr::call(
            "pow",
            vec![
                Expr::int(2, SourceSpan::default()),
                Expr::int(-1, SourceSpan::default()),
            ],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Float(n) => assert!((n - 0.5).abs() < 0.001),
            _ => panic!("expected float"),
        }
    }

    #[test]
    fn test_log_natural() {
        let span = test_span();
        let expr = Expr::call(
            "log",
            vec![Expr::float(std::f64::consts::E, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Float(n) => assert!((n - 1.0).abs() < 0.001),
            _ => panic!("expected float"),
        }
    }

    #[test]
    fn test_log_with_base() {
        let span = test_span();
        let expr = Expr::call(
            "log",
            vec![
                Expr::int(8, SourceSpan::default()),
                Expr::int(2, SourceSpan::default()),
            ],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Float(n) => assert!((n - 3.0).abs() < 0.001),
            _ => panic!("expected float"),
        }
    }

    #[test]
    fn test_log_non_positive_returns_null() {
        let span = test_span();
        let expr = Expr::call(
            "log",
            vec![Expr::int(0, SourceSpan::default())],
            SourceSpan::default(),
        );
        assert!(matches!(Evaluator::evaluate(&expr, &span), Value::Null));
    }

    #[test]
    fn test_min_int() {
        let span = test_span();
        let expr = Expr::call(
            "min",
            vec![
                Expr::int(5, SourceSpan::default()),
                Expr::int(3, SourceSpan::default()),
            ],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, 3),
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_min_float() {
        let span = test_span();
        let expr = Expr::call(
            "min",
            vec![
                Expr::float(5.5, SourceSpan::default()),
                Expr::float(3.3, SourceSpan::default()),
            ],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Float(n) => assert!((n - 3.3).abs() < 0.001),
            _ => panic!("expected float"),
        }
    }

    #[test]
    fn test_min_mixed_types() {
        let span = test_span();
        let expr = Expr::call(
            "min",
            vec![
                Expr::int(5, SourceSpan::default()),
                Expr::float(3.3, SourceSpan::default()),
            ],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Float(n) => assert!((n - 3.3).abs() < 0.001),
            _ => panic!("expected float"),
        }
    }

    #[test]
    fn test_max_int() {
        let span = test_span();
        let expr = Expr::call(
            "max",
            vec![
                Expr::int(5, SourceSpan::default()),
                Expr::int(3, SourceSpan::default()),
            ],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, 5),
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_max_mixed_types() {
        let span = test_span();
        let expr = Expr::call(
            "max",
            vec![
                Expr::int(3, SourceSpan::default()),
                Expr::float(5.5, SourceSpan::default()),
            ],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Float(n) => assert!((n - 5.5).abs() < 0.001),
            _ => panic!("expected float"),
        }
    }

    // Type conversion tests

    #[test]
    fn test_to_int_from_float() {
        let span = test_span();
        let expr = Expr::call(
            "to_int",
            vec![Expr::float(3.9, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, 3),
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_to_int_from_string() {
        let span = test_span();
        let expr = Expr::call(
            "to_int",
            vec![Expr::string("42", SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, 42),
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_to_int_invalid_string() {
        let span = test_span();
        let expr = Expr::call(
            "to_int",
            vec![Expr::string("not a number", SourceSpan::default())],
            SourceSpan::default(),
        );
        assert!(matches!(Evaluator::evaluate(&expr, &span), Value::Null));
    }

    #[test]
    fn test_to_int_from_bool() {
        let span = test_span();
        let expr = Expr::call(
            "to_int",
            vec![Expr::bool(true, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, 1),
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_int_alias() {
        let span = test_span();
        let expr = Expr::call(
            "int",
            vec![Expr::float(3.9, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, 3),
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn test_to_float_from_int() {
        let span = test_span();
        let expr = Expr::call(
            "to_float",
            vec![Expr::int(42, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Float(n) => assert!((n - 42.0).abs() < 0.001),
            _ => panic!("expected float"),
        }
    }

    #[test]
    fn test_to_float_from_string() {
        let span = test_span();
        let expr = Expr::call(
            "to_float",
            vec![Expr::string("3.14", SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Float(n) => assert!((n - 3.14).abs() < 0.001),
            _ => panic!("expected float"),
        }
    }

    #[test]
    fn test_to_float_invalid_string() {
        let span = test_span();
        let expr = Expr::call(
            "to_float",
            vec![Expr::string("not a number", SourceSpan::default())],
            SourceSpan::default(),
        );
        assert!(matches!(Evaluator::evaluate(&expr, &span), Value::Null));
    }

    #[test]
    fn test_float_alias() {
        let span = test_span();
        let expr = Expr::call(
            "float",
            vec![Expr::int(42, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Float(n) => assert!((n - 42.0).abs() < 0.001),
            _ => panic!("expected float"),
        }
    }

    #[test]
    fn test_to_string_from_int() {
        let span = test_span();
        let expr = Expr::call(
            "to_string",
            vec![Expr::int(42, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "42"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_to_string_from_float() {
        let span = test_span();
        let expr = Expr::call(
            "to_string",
            vec![Expr::float(3.14, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert!(s.starts_with("3.14")),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_to_string_from_bool() {
        let span = test_span();
        let expr = Expr::call(
            "to_string",
            vec![Expr::bool(true, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "true"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_to_string_null_returns_null() {
        let span = test_span();
        let expr = Expr::call(
            "to_string",
            vec![Expr::null(SourceSpan::default())],
            SourceSpan::default(),
        );
        assert!(matches!(Evaluator::evaluate(&expr, &span), Value::Null));
    }

    #[test]
    fn test_str_alias() {
        let span = test_span();
        let expr = Expr::call(
            "str",
            vec![Expr::int(42, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "42"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_to_bool_from_int() {
        let span = test_span();
        let expr = Expr::call(
            "to_bool",
            vec![Expr::int(1, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Bool(b) => assert!(b),
            _ => panic!("expected bool"),
        }
    }

    #[test]
    fn test_to_bool_from_int_zero() {
        let span = test_span();
        let expr = Expr::call(
            "to_bool",
            vec![Expr::int(0, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Bool(b) => assert!(!b),
            _ => panic!("expected bool"),
        }
    }

    #[test]
    fn test_to_bool_from_string_true() {
        let span = test_span();
        let expr = Expr::call(
            "to_bool",
            vec![Expr::string("true", SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Bool(b) => assert!(b),
            _ => panic!("expected bool"),
        }
    }

    #[test]
    fn test_to_bool_from_string_yes() {
        let span = test_span();
        let expr = Expr::call(
            "to_bool",
            vec![Expr::string("yes", SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Bool(b) => assert!(b),
            _ => panic!("expected bool"),
        }
    }

    #[test]
    fn test_to_bool_from_string_false() {
        let span = test_span();
        let expr = Expr::call(
            "to_bool",
            vec![Expr::string("false", SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Bool(b) => assert!(!b),
            _ => panic!("expected bool"),
        }
    }

    #[test]
    fn test_to_bool_from_null() {
        let span = test_span();
        let expr = Expr::call(
            "to_bool",
            vec![Expr::null(SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Bool(b) => assert!(!b),
            _ => panic!("expected bool"),
        }
    }

    #[test]
    fn test_bool_alias() {
        let span = test_span();
        let expr = Expr::call(
            "bool",
            vec![Expr::int(1, SourceSpan::default())],
            SourceSpan::default(),
        );
        match Evaluator::evaluate(&expr, &span) {
            Value::Bool(b) => assert!(b),
            _ => panic!("expected bool"),
        }
    }

    // ============ Phase 13: BETWEEN and CASE Tests ============

    #[test]
    fn test_between_in_range() {
        let span = test_span();
        let between = crate::ast::BetweenExpr::new(
            Expr::int(50, SourceSpan::default()),
            Expr::int(10, SourceSpan::default()),
            Expr::int(100, SourceSpan::default()),
            false,
            SourceSpan::default(),
        );
        let expr = Expr::Between(Box::new(between));

        match Evaluator::evaluate(&expr, &span) {
            Value::Bool(b) => assert!(b),
            _ => panic!("expected bool"),
        }
    }

    #[test]
    fn test_between_out_of_range() {
        let span = test_span();
        let between = crate::ast::BetweenExpr::new(
            Expr::int(5, SourceSpan::default()),
            Expr::int(10, SourceSpan::default()),
            Expr::int(100, SourceSpan::default()),
            false,
            SourceSpan::default(),
        );
        let expr = Expr::Between(Box::new(between));

        match Evaluator::evaluate(&expr, &span) {
            Value::Bool(b) => assert!(!b),
            _ => panic!("expected bool"),
        }
    }

    #[test]
    fn test_between_at_boundary() {
        let span = test_span();
        // Test lower bound
        let between_low = crate::ast::BetweenExpr::new(
            Expr::int(10, SourceSpan::default()),
            Expr::int(10, SourceSpan::default()),
            Expr::int(100, SourceSpan::default()),
            false,
            SourceSpan::default(),
        );
        let expr_low = Expr::Between(Box::new(between_low));

        match Evaluator::evaluate(&expr_low, &span) {
            Value::Bool(b) => assert!(b),
            _ => panic!("expected bool"),
        }

        // Test upper bound
        let between_high = crate::ast::BetweenExpr::new(
            Expr::int(100, SourceSpan::default()),
            Expr::int(10, SourceSpan::default()),
            Expr::int(100, SourceSpan::default()),
            false,
            SourceSpan::default(),
        );
        let expr_high = Expr::Between(Box::new(between_high));

        match Evaluator::evaluate(&expr_high, &span) {
            Value::Bool(b) => assert!(b),
            _ => panic!("expected bool"),
        }
    }

    #[test]
    fn test_not_between_in_range() {
        let span = test_span();
        let between = crate::ast::BetweenExpr::new(
            Expr::int(50, SourceSpan::default()),
            Expr::int(10, SourceSpan::default()),
            Expr::int(100, SourceSpan::default()),
            true, // negated
            SourceSpan::default(),
        );
        let expr = Expr::Between(Box::new(between));

        match Evaluator::evaluate(&expr, &span) {
            Value::Bool(b) => assert!(!b),
            _ => panic!("expected bool"),
        }
    }

    #[test]
    fn test_not_between_out_of_range() {
        let span = test_span();
        let between = crate::ast::BetweenExpr::new(
            Expr::int(5, SourceSpan::default()),
            Expr::int(10, SourceSpan::default()),
            Expr::int(100, SourceSpan::default()),
            true, // negated
            SourceSpan::default(),
        );
        let expr = Expr::Between(Box::new(between));

        match Evaluator::evaluate(&expr, &span) {
            Value::Bool(b) => assert!(b),
            _ => panic!("expected bool"),
        }
    }

    #[test]
    fn test_between_with_floats() {
        let span = test_span();
        let between = crate::ast::BetweenExpr::new(
            Expr::float(3.14, SourceSpan::default()),
            Expr::float(1.0, SourceSpan::default()),
            Expr::float(5.0, SourceSpan::default()),
            false,
            SourceSpan::default(),
        );
        let expr = Expr::Between(Box::new(between));

        match Evaluator::evaluate(&expr, &span) {
            Value::Bool(b) => assert!(b),
            _ => panic!("expected bool"),
        }
    }

    #[test]
    fn test_case_first_branch_matches() {
        let span = test_span();
        let case = crate::ast::CaseExpr::new(
            vec![
                (
                    Expr::bool(true, SourceSpan::default()),
                    Expr::string("first", SourceSpan::default()),
                ),
                (
                    Expr::bool(true, SourceSpan::default()),
                    Expr::string("second", SourceSpan::default()),
                ),
            ],
            Some(Expr::string("else", SourceSpan::default())),
            SourceSpan::default(),
        );
        let expr = Expr::Case(Box::new(case));

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "first"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_case_second_branch_matches() {
        let span = test_span();
        let case = crate::ast::CaseExpr::new(
            vec![
                (
                    Expr::bool(false, SourceSpan::default()),
                    Expr::string("first", SourceSpan::default()),
                ),
                (
                    Expr::bool(true, SourceSpan::default()),
                    Expr::string("second", SourceSpan::default()),
                ),
            ],
            Some(Expr::string("else", SourceSpan::default())),
            SourceSpan::default(),
        );
        let expr = Expr::Case(Box::new(case));

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "second"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_case_else_branch() {
        let span = test_span();
        let case = crate::ast::CaseExpr::new(
            vec![
                (
                    Expr::bool(false, SourceSpan::default()),
                    Expr::string("first", SourceSpan::default()),
                ),
                (
                    Expr::bool(false, SourceSpan::default()),
                    Expr::string("second", SourceSpan::default()),
                ),
            ],
            Some(Expr::string("default", SourceSpan::default())),
            SourceSpan::default(),
        );
        let expr = Expr::Case(Box::new(case));

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "default"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_case_no_else_returns_null() {
        let span = test_span();
        let case = crate::ast::CaseExpr::new(
            vec![(
                Expr::bool(false, SourceSpan::default()),
                Expr::string("never", SourceSpan::default()),
            )],
            None,
            SourceSpan::default(),
        );
        let expr = Expr::Case(Box::new(case));

        assert!(matches!(Evaluator::evaluate(&expr, &span), Value::Null));
    }

    #[test]
    fn test_case_with_comparison() {
        let span = test_span();
        let case = crate::ast::CaseExpr::new(
            vec![(
                // 10 > 5 is true
                Expr::binary(
                    Expr::int(10, SourceSpan::default()),
                    BinaryOp::Gt,
                    Expr::int(5, SourceSpan::default()),
                    SourceSpan::default(),
                ),
                Expr::string("big", SourceSpan::default()),
            )],
            Some(Expr::string("small", SourceSpan::default())),
            SourceSpan::default(),
        );
        let expr = Expr::Case(Box::new(case));

        match Evaluator::evaluate(&expr, &span) {
            Value::String(s) => assert_eq!(s, "big"),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn test_case_returns_different_types() {
        let span = test_span();
        // CASE can return different value types
        let case = crate::ast::CaseExpr::new(
            vec![(
                Expr::bool(true, SourceSpan::default()),
                Expr::int(42, SourceSpan::default()),
            )],
            Some(Expr::string("fallback", SourceSpan::default())),
            SourceSpan::default(),
        );
        let expr = Expr::Case(Box::new(case));

        match Evaluator::evaluate(&expr, &span) {
            Value::Int(n) => assert_eq!(n, 42),
            _ => panic!("expected int"),
        }
    }

    // ============ Structural Operator Tests ============

    fn create_trace_with_hierarchy() -> Trace {
        use lmql_core::{SpanId, TraceId};

        let trace_id = TraceId::new();

        // Create a hierarchy: root -> api -> db
        let root_span_id = SpanId::new();
        let api_span_id = SpanId::new();
        let db_span_id = SpanId::new();

        let root = Span::new("root", "test").with_context(trace_id, root_span_id);

        let api = Span::new("api", "test")
            .with_context(trace_id, api_span_id)
            .with_parent(root_span_id);

        let db = Span::new("db", "test")
            .with_context(trace_id, db_span_id)
            .with_parent(api_span_id);

        Trace::new(trace_id, vec![root, api, db])
    }

    #[test]
    fn test_trace_is_parent_of() {
        let trace = create_trace_with_hierarchy();
        let root = &trace.spans[0];
        let api = &trace.spans[1];
        let db = &trace.spans[2];

        // root is parent of api
        assert!(trace.is_parent_of(root, api));
        // api is parent of db
        assert!(trace.is_parent_of(api, db));
        // root is NOT direct parent of db
        assert!(!trace.is_parent_of(root, db));
        // api is NOT parent of root
        assert!(!trace.is_parent_of(api, root));
    }

    #[test]
    fn test_trace_is_child_of() {
        let trace = create_trace_with_hierarchy();
        let root = &trace.spans[0];
        let api = &trace.spans[1];
        let db = &trace.spans[2];

        // api is child of root
        assert!(trace.is_child_of(api, root));
        // db is child of api
        assert!(trace.is_child_of(db, api));
        // db is NOT direct child of root
        assert!(!trace.is_child_of(db, root));
    }

    #[test]
    fn test_trace_is_ancestor_of() {
        let trace = create_trace_with_hierarchy();
        let root = &trace.spans[0];
        let api = &trace.spans[1];
        let db = &trace.spans[2];

        // root is ancestor of api (direct)
        assert!(trace.is_ancestor_of(root, api));
        // api is ancestor of db (direct)
        assert!(trace.is_ancestor_of(api, db));
        // root is ancestor of db (indirect)
        assert!(trace.is_ancestor_of(root, db));
        // api is NOT ancestor of root
        assert!(!trace.is_ancestor_of(api, root));
    }

    #[test]
    fn test_trace_is_descendant_of() {
        let trace = create_trace_with_hierarchy();
        let root = &trace.spans[0];
        let api = &trace.spans[1];
        let db = &trace.spans[2];

        // api is descendant of root
        assert!(trace.is_descendant_of(api, root));
        // db is descendant of api
        assert!(trace.is_descendant_of(db, api));
        // db is descendant of root (indirect)
        assert!(trace.is_descendant_of(db, root));
        // root is NOT descendant of api
        assert!(!trace.is_descendant_of(root, api));
    }

    #[test]
    fn test_trace_get_ancestors() {
        let trace = create_trace_with_hierarchy();
        let db = &trace.spans[2];

        let ancestors = trace.get_ancestors(db);
        assert_eq!(ancestors.len(), 2);
        assert_eq!(ancestors[0].name, "api");
        assert_eq!(ancestors[1].name, "root");
    }

    #[test]
    fn test_trace_get_descendants() {
        let trace = create_trace_with_hierarchy();
        let root = &trace.spans[0];

        let descendants = trace.get_descendants(root);
        assert_eq!(descendants.len(), 2);
        // Order may vary, so check both are present
        let names: Vec<_> = descendants.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"api"));
        assert!(names.contains(&"db"));
    }

    #[test]
    fn test_eval_parent_of_function() {
        let trace = create_trace_with_hierarchy();

        // parent_of(span.name = "root", span.name = "api") should be true
        let expr = Expr::call(
            "parent_of",
            vec![
                Expr::binary(
                    Expr::field(
                        vec!["span".to_string(), "name".to_string()],
                        SourceSpan::default(),
                    ),
                    BinaryOp::Eq,
                    Expr::string("root", SourceSpan::default()),
                    SourceSpan::default(),
                ),
                Expr::binary(
                    Expr::field(
                        vec!["span".to_string(), "name".to_string()],
                        SourceSpan::default(),
                    ),
                    BinaryOp::Eq,
                    Expr::string("api", SourceSpan::default()),
                    SourceSpan::default(),
                ),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate_trace(&expr, &trace) {
            Value::Bool(b) => assert!(b, "root should be parent of api"),
            v => panic!("expected bool, got {:?}", v),
        }
    }

    #[test]
    fn test_eval_parent_of_function_false() {
        let trace = create_trace_with_hierarchy();

        // parent_of(span.name = "db", span.name = "root") should be false
        let expr = Expr::call(
            "parent_of",
            vec![
                Expr::binary(
                    Expr::field(
                        vec!["span".to_string(), "name".to_string()],
                        SourceSpan::default(),
                    ),
                    BinaryOp::Eq,
                    Expr::string("db", SourceSpan::default()),
                    SourceSpan::default(),
                ),
                Expr::binary(
                    Expr::field(
                        vec!["span".to_string(), "name".to_string()],
                        SourceSpan::default(),
                    ),
                    BinaryOp::Eq,
                    Expr::string("root", SourceSpan::default()),
                    SourceSpan::default(),
                ),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate_trace(&expr, &trace) {
            Value::Bool(b) => assert!(!b, "db should NOT be parent of root"),
            v => panic!("expected bool, got {:?}", v),
        }
    }

    #[test]
    fn test_eval_ancestor_of_function() {
        let trace = create_trace_with_hierarchy();

        // ancestor_of(span.name = "root", span.name = "db") should be true (indirect)
        let expr = Expr::call(
            "ancestor_of",
            vec![
                Expr::binary(
                    Expr::field(
                        vec!["span".to_string(), "name".to_string()],
                        SourceSpan::default(),
                    ),
                    BinaryOp::Eq,
                    Expr::string("root", SourceSpan::default()),
                    SourceSpan::default(),
                ),
                Expr::binary(
                    Expr::field(
                        vec!["span".to_string(), "name".to_string()],
                        SourceSpan::default(),
                    ),
                    BinaryOp::Eq,
                    Expr::string("db", SourceSpan::default()),
                    SourceSpan::default(),
                ),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate_trace(&expr, &trace) {
            Value::Bool(b) => assert!(b, "root should be ancestor of db"),
            v => panic!("expected bool, got {:?}", v),
        }
    }

    #[test]
    fn test_eval_descendant_of_function() {
        let trace = create_trace_with_hierarchy();

        // descendant_of(span.name = "db", span.name = "root") should be true
        let expr = Expr::call(
            "descendant_of",
            vec![
                Expr::binary(
                    Expr::field(
                        vec!["span".to_string(), "name".to_string()],
                        SourceSpan::default(),
                    ),
                    BinaryOp::Eq,
                    Expr::string("db", SourceSpan::default()),
                    SourceSpan::default(),
                ),
                Expr::binary(
                    Expr::field(
                        vec!["span".to_string(), "name".to_string()],
                        SourceSpan::default(),
                    ),
                    BinaryOp::Eq,
                    Expr::string("root", SourceSpan::default()),
                    SourceSpan::default(),
                ),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate_trace(&expr, &trace) {
            Value::Bool(b) => assert!(b, "db should be descendant of root"),
            v => panic!("expected bool, got {:?}", v),
        }
    }

    #[test]
    fn test_eval_child_of_function() {
        let trace = create_trace_with_hierarchy();

        // child_of(span.name = "api", span.name = "root") should be true
        let expr = Expr::call(
            "child_of",
            vec![
                Expr::binary(
                    Expr::field(
                        vec!["span".to_string(), "name".to_string()],
                        SourceSpan::default(),
                    ),
                    BinaryOp::Eq,
                    Expr::string("api", SourceSpan::default()),
                    SourceSpan::default(),
                ),
                Expr::binary(
                    Expr::field(
                        vec!["span".to_string(), "name".to_string()],
                        SourceSpan::default(),
                    ),
                    BinaryOp::Eq,
                    Expr::string("root", SourceSpan::default()),
                    SourceSpan::default(),
                ),
            ],
            SourceSpan::default(),
        );

        match Evaluator::evaluate_trace(&expr, &trace) {
            Value::Bool(b) => assert!(b, "api should be child of root"),
            v => panic!("expected bool, got {:?}", v),
        }
    }
}
