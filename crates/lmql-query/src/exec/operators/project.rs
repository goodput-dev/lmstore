//! Project operator

use async_trait::async_trait;
use lmql_core::{Result, Span};
use std::borrow::Cow;

use crate::ast::Projection;
use crate::exec::eval::Evaluator;
use crate::exec::operators::Operator;
use crate::exec::{Row, Trace, Value};

/// Operator that projects specific columns
pub struct ProjectOperator {
    input: Box<dyn Operator>,
    projections: Vec<Projection>,
}

impl ProjectOperator {
    pub fn new(input: Box<dyn Operator>, projections: Vec<Projection>) -> Self {
        Self { input, projections }
    }

    fn get_span_from_row(row: &Row) -> Option<Span> {
        if let Some(Value::Span(span)) = row.get("_span") {
            Some((**span).clone())
        } else {
            None
        }
    }

    fn get_trace_from_row(row: &Row) -> Option<Trace> {
        if let Some(Value::Trace(trace)) = row.get("_trace") {
            Some((**trace).clone())
        } else {
            None
        }
    }

    /// Check if the row contains pattern match bindings
    fn has_bindings(row: &Row) -> bool {
        row.keys().any(|k| k.starts_with("_binding:"))
    }

    fn project_row(&self, row: &Row) -> Row {
        let mut projected = Row::new();

        // Check for select *
        if self.projections.len() == 1 {
            if let crate::ast::Expr::FieldRef(field) = &self.projections[0].expr {
                if field.parts.len() == 1 && field.parts[0] == "*" {
                    // Copy all fields except internal fields
                    for (k, v) in row {
                        if !k.starts_with('_') {
                            projected.insert(k.clone(), v.clone());
                        }
                    }
                    return projected;
                }
            }
        }

        // Get span or trace for expression evaluation
        let span_opt = Self::get_span_from_row(row);
        let trace_opt = Self::get_trace_from_row(row);
        let has_bindings = Self::has_bindings(row);

        for proj in &self.projections {
            let output_name = proj.output_name();

            let value = if let Some(trace) = &trace_opt {
                // Evaluate against trace, with bindings if present
                if has_bindings {
                    Evaluator::evaluate_with_bindings(&proj.expr, trace, row)
                } else {
                    Evaluator::evaluate_trace(&proj.expr, trace)
                }
            } else if let Some(span) = &span_opt {
                // Evaluate against span
                Evaluator::evaluate(&proj.expr, span)
            } else {
                // Try to get from row directly for simple field refs
                if let crate::ast::Expr::FieldRef(field) = &proj.expr {
                    let field_name = field.parts.join(".");
                    row.get(field_name.as_str()).cloned().unwrap_or(Value::Null)
                } else {
                    Value::Null
                }
            };

            projected.insert(Cow::Owned(output_name), value);
        }

        projected
    }
}

#[async_trait]
impl Operator for ProjectOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        match self.input.next_batch().await? {
            None => Ok(None),
            Some(batch) => {
                let projected: Vec<Row> = batch.iter().map(|row| self.project_row(row)).collect();
                Ok(Some(projected))
            }
        }
    }

    fn segments_scanned(&self) -> usize {
        self.input.segments_scanned()
    }

    fn segments_skipped(&self) -> usize {
        self.input.segments_skipped()
    }

    fn is_cancelled(&self) -> bool {
        self.input.is_cancelled()
    }

    fn cancel(&mut self) {
        self.input.cancel();
    }
}
