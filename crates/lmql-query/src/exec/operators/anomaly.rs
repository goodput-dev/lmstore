//! Anomaly detection operator
//!
//! Computes z-scores for numeric fields and flags outliers.

use async_trait::async_trait;
use lmql_core::Result;
use std::borrow::Cow;

use crate::ast::Expr;
use crate::exec::eval::Evaluator;
use crate::exec::operators::{Operator, OperatorStats, OperatorTimer};
use crate::exec::{Row, Value};

/// Operator that detects anomalies in a numeric field
///
/// Uses z-score (standard score) to identify outliers.
/// Adds `_anomaly_score` (z-score) and `_is_anomaly` (bool) columns.
pub struct AnomalyOperator {
    input: Box<dyn Operator>,
    field: Expr,
    threshold: f64,
    /// All input rows (needed for two-pass algorithm)
    buffered_rows: Option<Vec<Row>>,
    /// Computed mean value
    mean: f64,
    /// Computed standard deviation
    stddev: f64,
    /// Current index in buffered rows for output
    output_idx: usize,
    /// Profiling stats
    rows_in: usize,
    rows_out: usize,
    timer: OperatorTimer,
}

impl AnomalyOperator {
    pub fn new(input: Box<dyn Operator>, field: Expr, threshold: f64) -> Self {
        Self {
            input,
            field,
            threshold,
            buffered_rows: None,
            mean: 0.0,
            stddev: 0.0,
            output_idx: 0,
            rows_in: 0,
            rows_out: 0,
            timer: OperatorTimer::new(),
        }
    }

    /// Extract numeric value from a row for the configured field
    fn extract_value(&self, row: &Row) -> Option<f64> {
        // Get span from row for expression evaluation
        if let Some(Value::Span(span)) = row.get("_span") {
            let value = Evaluator::evaluate(&self.field, span);
            match value {
                Value::Int(n) => Some(n as f64),
                Value::Float(f) => Some(f),
                Value::Duration(ns) => Some(ns as f64 / 1_000_000.0), // Convert to ms
                _ => None,
            }
        } else {
            // Try to get the field directly from the row if no span
            let field_name = self.field_name();
            if let Some(v) = row.get(field_name.as_str()) {
                match v {
                    Value::Int(n) => Some(*n as f64),
                    Value::Float(f) => Some(*f),
                    Value::Duration(ns) => Some(*ns as f64 / 1_000_000.0),
                    _ => None,
                }
            } else {
                None
            }
        }
    }

    /// Get the field name for direct row lookup
    fn field_name(&self) -> String {
        match &self.field {
            Expr::FieldRef(fr) => fr.parts.join("."),
            _ => "_value".to_string(),
        }
    }

    /// Compute mean and stddev from buffered values
    fn compute_statistics(&mut self) {
        let rows = match &self.buffered_rows {
            Some(r) => r,
            None => return,
        };

        let values: Vec<f64> = rows
            .iter()
            .filter_map(|row| self.extract_value(row))
            .collect();

        if values.is_empty() {
            self.mean = 0.0;
            self.stddev = 1.0; // Avoid division by zero
            return;
        }

        // Compute mean
        let sum: f64 = values.iter().sum();
        self.mean = sum / values.len() as f64;

        // Compute standard deviation
        let variance: f64 = values
            .iter()
            .map(|v| (v - self.mean).powi(2))
            .sum::<f64>()
            / values.len() as f64;
        self.stddev = variance.sqrt();

        // Avoid division by zero
        if self.stddev < f64::EPSILON {
            self.stddev = 1.0;
        }
    }

    /// Compute z-score for a value
    fn z_score(&self, value: f64) -> f64 {
        (value - self.mean) / self.stddev
    }
}

#[async_trait]
impl Operator for AnomalyOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        // First call: buffer all input and compute statistics
        if self.buffered_rows.is_none() {
            self.timer.start();
            let mut all_rows = Vec::new();

            // Collect all input rows
            while let Some(batch) = self.input.next_batch().await? {
                self.rows_in += batch.len();
                all_rows.extend(batch);
            }

            self.buffered_rows = Some(all_rows);
            self.compute_statistics();
            self.timer.stop();
        }

        // Output rows with anomaly scores
        let rows = self.buffered_rows.as_ref().unwrap();
        if self.output_idx >= rows.len() {
            return Ok(None);
        }

        self.timer.start();

        // Output a batch of rows with anomaly scores added
        let batch_size = 1000.min(rows.len() - self.output_idx);
        let mut output_batch = Vec::with_capacity(batch_size);

        for i in 0..batch_size {
            let row = &rows[self.output_idx + i];
            let mut new_row = row.clone();

            // Compute anomaly score for this row
            if let Some(value) = self.extract_value(row) {
                let z = self.z_score(value);
                let is_anomaly = z.abs() > self.threshold;

                new_row.insert(Cow::Borrowed("_anomaly_score"), Value::Float(z));
                new_row.insert(Cow::Borrowed("_is_anomaly"), Value::Bool(is_anomaly));
            } else {
                // No numeric value - not an anomaly
                new_row.insert(Cow::Borrowed("_anomaly_score"), Value::Null);
                new_row.insert(Cow::Borrowed("_is_anomaly"), Value::Bool(false));
            }

            output_batch.push(new_row);
        }

        self.output_idx += batch_size;
        self.rows_out += output_batch.len();
        self.timer.stop();

        Ok(Some(output_batch))
    }

    fn segments_scanned(&self) -> usize {
        self.input.segments_scanned()
    }

    fn segments_skipped(&self) -> usize {
        self.input.segments_skipped()
    }

    fn stats(&self) -> Option<OperatorStats> {
        Some(OperatorStats {
            rows_in: self.rows_in,
            rows_out: self.rows_out,
            elapsed: self.timer.elapsed(),
            details: Some(format!(
                "mean={:.2}, stddev={:.2}, threshold={}",
                self.mean, self.stddev, self.threshold
            )),
        })
    }

    fn operator_name(&self) -> &'static str {
        "Anomaly"
    }

    fn operator_type(&self) -> &'static str {
        "Anomaly"
    }

    fn children(&self) -> Vec<&dyn Operator> {
        vec![self.input.as_ref()]
    }
}
