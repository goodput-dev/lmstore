//! Having filter operator (filters aggregated rows)

use async_trait::async_trait;
use lmql_core::Result;

use crate::ast::{BinaryOp, Expr, FieldRef, LiteralKind};
use crate::exec::operators::Operator;
use crate::exec::{Row, Value};

/// Operator that filters aggregated rows by a predicate
/// Unlike FilterOperator, this evaluates against row values, not span/trace data
pub struct HavingFilterOperator {
    input: Box<dyn Operator>,
    predicate: Expr,
}

impl HavingFilterOperator {
    pub fn new(input: Box<dyn Operator>, predicate: Expr) -> Self {
        Self { input, predicate }
    }

    /// Evaluate predicate against a row
    fn evaluate_row(&self, row: &Row) -> bool {
        match Self::eval_expr(&self.predicate, row) {
            Value::Bool(b) => b,
            _ => false,
        }
    }

    /// Evaluate an expression against row values
    /// Public so it can be reused by other operators (e.g., NestedLoopJoin)
    pub fn eval_expr(expr: &Expr, row: &Row) -> Value {
        match expr {
            Expr::Literal(lit) => Self::eval_literal(&lit.kind),
            Expr::FieldRef(field) => Self::eval_field_ref(field, row),
            Expr::Binary(bin) => Self::eval_binary(&bin.left, bin.op, &bin.right, row),
            Expr::Unary(un) => Self::eval_unary(&un.operand, row),
            Expr::Call(_) => Value::Null, // Functions not supported in HAVING for now
            Expr::In(in_expr) => {
                Self::eval_in(&in_expr.expr, &in_expr.values, in_expr.negated, row)
            }
            Expr::IsNull(is_null) => Self::eval_is_null(&is_null.expr, is_null.negated, row),
            Expr::Between(between) => Self::eval_between(
                &between.expr,
                &between.low,
                &between.high,
                between.negated,
                row,
            ),
            Expr::Case(case) => Self::eval_case(&case.branches, &case.else_branch, row),
            // Exists not supported in HAVING context
            Expr::Exists(_) => Value::Bool(false),
            // Subqueries not supported in HAVING context
            Expr::ScalarSubquery(_) => Value::Null,
            Expr::ExistsSubquery(_) => Value::Bool(false),
            Expr::InSubquery(_) => Value::Bool(false),
            // Quantified comparisons not supported in HAVING context
            Expr::QuantifiedComparison(_) => Value::Bool(false),
            // Window functions not supported in HAVING context
            Expr::WindowFunction(_) => Value::Null,
        }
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

    fn eval_field_ref(field: &FieldRef, row: &Row) -> Value {
        // For HAVING, field references are just column names from the aggregation
        // e.g., "cnt" from "summarize cnt=count()"
        let field_name = field.parts.join(".");
        row.get(field_name.as_str()).cloned().unwrap_or(Value::Null)
    }

    fn eval_binary(left: &Expr, op: BinaryOp, right: &Expr, row: &Row) -> Value {
        let left_val = Self::eval_expr(left, row);
        let right_val = Self::eval_expr(right, row);

        match op {
            BinaryOp::Eq => Self::compare_eq(&left_val, &right_val),
            BinaryOp::Neq => Self::compare_neq(&left_val, &right_val),
            BinaryOp::Lt => Self::compare_lt(&left_val, &right_val),
            BinaryOp::Lte => Self::compare_lte(&left_val, &right_val),
            BinaryOp::Gt => Self::compare_gt(&left_val, &right_val),
            BinaryOp::Gte => Self::compare_gte(&left_val, &right_val),
            BinaryOp::And => Self::logical_and(&left_val, &right_val),
            BinaryOp::Or => Self::logical_or(&left_val, &right_val),
            BinaryOp::Add => Self::arithmetic_add(&left_val, &right_val),
            BinaryOp::Sub => Self::arithmetic_sub(&left_val, &right_val),
            BinaryOp::Mul => Self::arithmetic_mul(&left_val, &right_val),
            BinaryOp::Div => Self::arithmetic_div(&left_val, &right_val),
            BinaryOp::Mod => Self::arithmetic_mod(&left_val, &right_val),
            BinaryOp::Matches => Value::Null, // Regex not supported in HAVING
            BinaryOp::Match => Value::Null,   // Full-text search not supported in HAVING
        }
    }

    fn eval_unary(operand: &Expr, row: &Row) -> Value {
        let val = Self::eval_expr(operand, row);
        match val {
            Value::Bool(b) => Value::Bool(!b),
            _ => Value::Null,
        }
    }

    fn eval_in(expr: &Expr, values: &[Expr], negated: bool, row: &Row) -> Value {
        let val = Self::eval_expr(expr, row);
        let mut found = false;
        for v in values {
            let test_val = Self::eval_expr(v, row);
            if let Value::Bool(true) = Self::compare_eq(&val, &test_val) {
                found = true;
                break;
            }
        }
        Value::Bool(if negated { !found } else { found })
    }

    fn eval_is_null(expr: &Expr, negated: bool, row: &Row) -> Value {
        let val = Self::eval_expr(expr, row);
        let is_null = val.is_null();
        Value::Bool(if negated { !is_null } else { is_null })
    }

    fn eval_between(expr: &Expr, low: &Expr, high: &Expr, negated: bool, row: &Row) -> Value {
        let val = Self::eval_expr(expr, row);
        let low_val = Self::eval_expr(low, row);
        let high_val = Self::eval_expr(high, row);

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

    fn eval_case(branches: &[(Expr, Expr)], else_branch: &Option<Box<Expr>>, row: &Row) -> Value {
        for (condition, result) in branches {
            if let Value::Bool(true) = Self::eval_expr(condition, row) {
                return Self::eval_expr(result, row);
            }
        }
        else_branch
            .as_ref()
            .map(|e| Self::eval_expr(e, row))
            .unwrap_or(Value::Null)
    }

    // Comparison helpers
    fn compare_eq(left: &Value, right: &Value) -> Value {
        match (left, right) {
            (Value::Null, Value::Null) => Value::Bool(true),
            (Value::Int(a), Value::Int(b)) => Value::Bool(a == b),
            (Value::Float(a), Value::Float(b)) => Value::Bool((a - b).abs() < f64::EPSILON),
            (Value::Int(a), Value::Float(b)) | (Value::Float(b), Value::Int(a)) => {
                Value::Bool(((*a as f64) - b).abs() < f64::EPSILON)
            }
            (Value::String(a), Value::String(b)) => Value::Bool(a == b),
            (Value::Bool(a), Value::Bool(b)) => Value::Bool(a == b),
            _ => Value::Bool(false),
        }
    }

    fn compare_neq(left: &Value, right: &Value) -> Value {
        match Self::compare_eq(left, right) {
            Value::Bool(b) => Value::Bool(!b),
            v => v,
        }
    }

    fn compare_lt(left: &Value, right: &Value) -> Value {
        match (left, right) {
            (Value::Int(a), Value::Int(b)) => Value::Bool(a < b),
            (Value::Float(a), Value::Float(b)) => Value::Bool(a < b),
            (Value::Int(a), Value::Float(b)) => Value::Bool((*a as f64) < *b),
            (Value::Float(a), Value::Int(b)) => Value::Bool(*a < (*b as f64)),
            _ => Value::Null,
        }
    }

    fn compare_lte(left: &Value, right: &Value) -> Value {
        match (left, right) {
            (Value::Int(a), Value::Int(b)) => Value::Bool(a <= b),
            (Value::Float(a), Value::Float(b)) => Value::Bool(a <= b),
            (Value::Int(a), Value::Float(b)) => Value::Bool((*a as f64) <= *b),
            (Value::Float(a), Value::Int(b)) => Value::Bool(*a <= (*b as f64)),
            _ => Value::Null,
        }
    }

    fn compare_gt(left: &Value, right: &Value) -> Value {
        match (left, right) {
            (Value::Int(a), Value::Int(b)) => Value::Bool(a > b),
            (Value::Float(a), Value::Float(b)) => Value::Bool(a > b),
            (Value::Int(a), Value::Float(b)) => Value::Bool((*a as f64) > *b),
            (Value::Float(a), Value::Int(b)) => Value::Bool(*a > (*b as f64)),
            _ => Value::Null,
        }
    }

    fn compare_gte(left: &Value, right: &Value) -> Value {
        match (left, right) {
            (Value::Int(a), Value::Int(b)) => Value::Bool(a >= b),
            (Value::Float(a), Value::Float(b)) => Value::Bool(a >= b),
            (Value::Int(a), Value::Float(b)) => Value::Bool((*a as f64) >= *b),
            (Value::Float(a), Value::Int(b)) => Value::Bool(*a >= (*b as f64)),
            _ => Value::Null,
        }
    }

    fn logical_and(left: &Value, right: &Value) -> Value {
        match (left, right) {
            (Value::Bool(a), Value::Bool(b)) => Value::Bool(*a && *b),
            _ => Value::Null,
        }
    }

    fn logical_or(left: &Value, right: &Value) -> Value {
        match (left, right) {
            (Value::Bool(a), Value::Bool(b)) => Value::Bool(*a || *b),
            _ => Value::Null,
        }
    }

    fn arithmetic_add(left: &Value, right: &Value) -> Value {
        match (left, right) {
            (Value::Int(a), Value::Int(b)) => Value::Int(a + b),
            (Value::Float(a), Value::Float(b)) => Value::Float(a + b),
            (Value::Int(a), Value::Float(b)) => Value::Float(*a as f64 + b),
            (Value::Float(a), Value::Int(b)) => Value::Float(a + *b as f64),
            _ => Value::Null,
        }
    }

    fn arithmetic_sub(left: &Value, right: &Value) -> Value {
        match (left, right) {
            (Value::Int(a), Value::Int(b)) => Value::Int(a - b),
            (Value::Float(a), Value::Float(b)) => Value::Float(a - b),
            (Value::Int(a), Value::Float(b)) => Value::Float(*a as f64 - b),
            (Value::Float(a), Value::Int(b)) => Value::Float(a - *b as f64),
            _ => Value::Null,
        }
    }

    fn arithmetic_mul(left: &Value, right: &Value) -> Value {
        match (left, right) {
            (Value::Int(a), Value::Int(b)) => Value::Int(a * b),
            (Value::Float(a), Value::Float(b)) => Value::Float(a * b),
            (Value::Int(a), Value::Float(b)) => Value::Float(*a as f64 * b),
            (Value::Float(a), Value::Int(b)) => Value::Float(a * *b as f64),
            _ => Value::Null,
        }
    }

    fn arithmetic_div(left: &Value, right: &Value) -> Value {
        match (left, right) {
            (Value::Int(a), Value::Int(b)) if *b != 0 => Value::Float(*a as f64 / *b as f64),
            (Value::Float(a), Value::Float(b)) if *b != 0.0 => Value::Float(a / b),
            (Value::Int(a), Value::Float(b)) if *b != 0.0 => Value::Float(*a as f64 / b),
            (Value::Float(a), Value::Int(b)) if *b != 0 => Value::Float(a / *b as f64),
            _ => Value::Null,
        }
    }

    fn arithmetic_mod(left: &Value, right: &Value) -> Value {
        match (left, right) {
            (Value::Int(a), Value::Int(b)) if *b != 0 => Value::Int(a % b),
            _ => Value::Null,
        }
    }
}

#[async_trait]
impl Operator for HavingFilterOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        loop {
            match self.input.next_batch().await? {
                None => return Ok(None),
                Some(batch) => {
                    let filtered: Vec<Row> = batch
                        .into_iter()
                        .filter(|row| self.evaluate_row(row))
                        .collect();

                    if !filtered.is_empty() {
                        return Ok(Some(filtered));
                    }
                    // If all rows were filtered out, get next batch
                }
            }
        }
    }

    fn segments_scanned(&self) -> usize {
        self.input.segments_scanned()
    }

    fn children(&self) -> Vec<&dyn Operator> {
        vec![self.input.as_ref()]
    }
}
