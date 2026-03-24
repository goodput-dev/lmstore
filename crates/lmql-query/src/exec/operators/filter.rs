//! Filter operator

use async_trait::async_trait;
use lmql_core::{Result, Span};

use crate::ast::Expr;
use crate::exec::eval::Evaluator;
use crate::exec::operators::Operator;
use crate::exec::{Row, Trace, Value};

/// Operator that filters rows by a predicate
pub struct FilterOperator {
    input: Box<dyn Operator>,
    predicate: Expr,
}

impl FilterOperator {
    pub fn new(input: Box<dyn Operator>, predicate: Expr) -> Self {
        Self { input, predicate }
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

    fn evaluate_row(&self, row: &Row) -> bool {
        // Try trace evaluation first (for trace streams)
        if let Some(trace) = Self::get_trace_from_row(row) {
            return Evaluator::evaluate_trace_bool(&self.predicate, &trace);
        }
        // Fall back to span evaluation (for span streams)
        if let Some(span) = Self::get_span_from_row(row) {
            return Evaluator::evaluate_bool(&self.predicate, &span);
        }
        false
    }
}

#[async_trait]
impl Operator for FilterOperator {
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
