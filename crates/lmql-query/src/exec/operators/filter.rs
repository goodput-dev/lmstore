//! Filter operator

use async_trait::async_trait;
use lmql_core::{Result, Span};

use crate::ast::Expr;
use crate::exec::eval::Evaluator;
use crate::exec::operators::{Operator, OperatorStats, OperatorTimer};
use crate::exec::{Row, Trace, Value};

/// Operator that filters rows by a predicate
pub struct FilterOperator {
    input: Box<dyn Operator>,
    predicate: Expr,
    /// Profiling: rows received from input
    rows_in: usize,
    /// Profiling: rows passed through filter
    rows_out: usize,
    /// Profiling: time spent in filter evaluation
    timer: OperatorTimer,
}

impl FilterOperator {
    pub fn new(input: Box<dyn Operator>, predicate: Expr) -> Self {
        Self {
            input,
            predicate,
            rows_in: 0,
            rows_out: 0,
            timer: OperatorTimer::new(),
        }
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
                    self.timer.start();
                    let batch_len = batch.len();
                    self.rows_in += batch_len;

                    let filtered: Vec<Row> = batch
                        .into_iter()
                        .filter(|row| self.evaluate_row(row))
                        .collect();

                    let filtered_len = filtered.len();
                    self.rows_out += filtered_len;
                    self.timer.stop();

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

    fn stats(&self) -> Option<OperatorStats> {
        Some(OperatorStats {
            rows_in: self.rows_in,
            rows_out: self.rows_out,
            elapsed: self.timer.elapsed(),
            details: Some(format!(
                "selectivity: {:.1}%",
                if self.rows_in > 0 {
                    (self.rows_out as f64 / self.rows_in as f64) * 100.0
                } else {
                    0.0
                }
            )),
        })
    }

    fn operator_name(&self) -> &'static str {
        "Filter"
    }

    fn operator_type(&self) -> &'static str {
        "Filter"
    }

    fn children(&self) -> Vec<&dyn Operator> {
        vec![self.input.as_ref()]
    }
}
