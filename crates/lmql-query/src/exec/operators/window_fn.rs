//! Window function operator
//!
//! Window functions compute values over a set of rows related to the current row.
//! Unlike aggregates, window functions don't collapse rows - each row gets a computed value.
//!
//! This operator:
//! 1. Buffers all input rows
//! 2. Groups rows by PARTITION BY expressions
//! 3. Sorts each partition by ORDER BY
//! 4. Computes window function values for each row

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use lmql_core::Result;

use crate::ast::{
    AggregateKind, Expr, FrameBound, Projection, SortKey, SortOrder, WindowFrame,
    WindowFunctionExpr, WindowFunctionKind,
};
use crate::exec::eval::Evaluator;
use crate::exec::operators::{compare_values, Operator, OperatorStats, OperatorTimer};
use crate::exec::{Row, Value};

/// Operator that computes window functions over input rows
pub struct WindowFunctionOperator {
    input: Box<dyn Operator>,
    /// Projections that may contain window functions
    projections: Vec<Projection>,
    /// Buffered input rows
    buffered_rows: Vec<Row>,
    /// Has input been fully consumed?
    input_exhausted: bool,
    /// Output iterator
    output_position: usize,
    /// Computed output rows
    output_rows: Option<Vec<Row>>,
    /// Stats
    rows_in: usize,
    rows_out: usize,
    timer: OperatorTimer,
}

impl WindowFunctionOperator {
    pub fn new(input: Box<dyn Operator>, projections: Vec<Projection>) -> Self {
        Self {
            input,
            projections,
            buffered_rows: Vec::new(),
            input_exhausted: false,
            output_position: 0,
            output_rows: None,
            rows_in: 0,
            rows_out: 0,
            timer: OperatorTimer::new(),
        }
    }

    /// Buffer all input rows
    async fn buffer_input(&mut self) -> Result<()> {
        while let Some(batch) = self.input.next_batch().await? {
            self.rows_in += batch.len();
            self.buffered_rows.extend(batch);
        }
        self.input_exhausted = true;
        Ok(())
    }

    /// Compute window function values and produce output rows
    fn compute_window_values(&mut self) {
        self.timer.start();

        // Find all window function expressions in projections
        let window_exprs: Vec<(usize, &WindowFunctionExpr)> = self
            .projections
            .iter()
            .enumerate()
            .filter_map(|(idx, proj)| {
                if let Expr::WindowFunction(wf) = &proj.expr {
                    Some((idx, wf.as_ref()))
                } else {
                    None
                }
            })
            .collect();

        // If no window functions, just copy rows
        if window_exprs.is_empty() {
            self.output_rows = Some(self.buffered_rows.clone());
            self.timer.stop();
            return;
        }

        let mut output_rows = Vec::with_capacity(self.buffered_rows.len());

        // Process each window function
        for (proj_idx, wf_expr) in &window_exprs {
            let alias = self.projections[*proj_idx].output_name();

            // Group rows by partition
            let partitions = self.partition_rows(wf_expr);

            // For each partition, compute window values
            for (_, partition_indices) in partitions {
                // Sort partition by ORDER BY
                let sorted_indices = self.sort_partition(&partition_indices, wf_expr);

                // Compute window values for each row in sorted order
                for (pos_in_partition, &row_idx) in sorted_indices.iter().enumerate() {
                    let value = self.compute_single_window_value(
                        wf_expr,
                        &sorted_indices,
                        pos_in_partition,
                    );

                    // Ensure output row exists
                    while output_rows.len() <= row_idx {
                        output_rows.push(self.buffered_rows[output_rows.len()].clone());
                    }

                    // Add the window value to the row
                    output_rows[row_idx].insert(Cow::Owned(alias.clone()), value);
                }
            }
        }

        // Fill in remaining rows if any
        while output_rows.len() < self.buffered_rows.len() {
            output_rows.push(self.buffered_rows[output_rows.len()].clone());
        }

        // Now evaluate non-window projections
        let final_rows: Vec<Row> = output_rows
            .iter()
            .map(|row| {
                let mut new_row = Row::new();
                for proj in &self.projections {
                    let value = if let Expr::WindowFunction(_) = &proj.expr {
                        // Already computed
                        row.get(&Cow::Owned(proj.output_name()))
                            .cloned()
                            .unwrap_or(Value::Null)
                    } else {
                        // Evaluate non-window expression
                        self.evaluate_projection_row(&proj.expr, row)
                    };
                    new_row.insert(Cow::Owned(proj.output_name()), value);
                }
                new_row
            })
            .collect();

        self.output_rows = Some(final_rows);
        self.timer.stop();
    }

    /// Partition rows by PARTITION BY expressions
    fn partition_rows(&self, wf_expr: &WindowFunctionExpr) -> HashMap<String, Vec<usize>> {
        let mut partitions: HashMap<String, Vec<usize>> = HashMap::new();

        for (idx, row) in self.buffered_rows.iter().enumerate() {
            let key = self.compute_partition_key(&wf_expr.partition_by, row);
            partitions.entry(key).or_default().push(idx);
        }

        partitions
    }

    /// Compute partition key for a row
    fn compute_partition_key(&self, partition_by: &[Expr], row: &Row) -> String {
        if partition_by.is_empty() {
            return String::new();
        }

        partition_by
            .iter()
            .map(|expr| {
                let val = self.evaluate_projection_row(expr, row);
                format!("{:?}", val)
            })
            .collect::<Vec<_>>()
            .join("|")
    }

    /// Sort partition indices by ORDER BY
    fn sort_partition(&self, indices: &[usize], wf_expr: &WindowFunctionExpr) -> Vec<usize> {
        let mut sorted = indices.to_vec();

        // Parse ORDER BY from JSON
        let order_by: Vec<SortKey> =
            serde_json::from_value(wf_expr.order_by_json.clone()).unwrap_or_default();

        if order_by.is_empty() {
            return sorted;
        }

        sorted.sort_by(|&a, &b| {
            for key in &order_by {
                let val_a = self.evaluate_projection_row(&key.expr, &self.buffered_rows[a]);
                let val_b = self.evaluate_projection_row(&key.expr, &self.buffered_rows[b]);
                let cmp = compare_values(&val_a, &val_b);
                if cmp != Ordering::Equal {
                    return match key.order {
                        SortOrder::Ascending => cmp,
                        SortOrder::Descending => cmp.reverse(),
                    };
                }
            }
            Ordering::Equal
        });

        sorted
    }

    /// Compute a single window function value
    fn compute_single_window_value(
        &self,
        wf_expr: &WindowFunctionExpr,
        sorted_partition: &[usize],
        pos: usize,
    ) -> Value {
        let frame = wf_expr.frame.as_ref();
        let partition_size = sorted_partition.len();

        match &wf_expr.function {
            WindowFunctionKind::RowNumber => Value::Int((pos + 1) as i64),

            WindowFunctionKind::Rank => {
                // Rank = 1 + number of rows strictly preceding
                let current_order = self.get_order_key(wf_expr, sorted_partition[pos]);
                let rank = sorted_partition[..pos]
                    .iter()
                    .filter(|&&idx| self.get_order_key(wf_expr, idx) != current_order)
                    .count()
                    + 1;
                Value::Int(rank as i64)
            }

            WindowFunctionKind::DenseRank => {
                // Dense rank = number of distinct order keys before current + 1
                let current_order = self.get_order_key(wf_expr, sorted_partition[pos]);
                let mut seen: HashSet<String> = HashSet::new();
                for &idx in &sorted_partition[..pos] {
                    let key = self.get_order_key(wf_expr, idx);
                    if key != current_order {
                        seen.insert(key);
                    }
                }
                Value::Int((seen.len() + 1) as i64)
            }

            WindowFunctionKind::Ntile(n) => {
                let bucket =
                    ((pos as f64 / partition_size as f64) * (*n as f64)).floor() as i64 + 1;
                Value::Int(bucket.min(*n as i64))
            }

            WindowFunctionKind::Lag => {
                let offset = self.get_offset_arg(&wf_expr.args, 1);
                if pos >= offset {
                    let target_idx = sorted_partition[pos - offset];
                    self.evaluate_arg(&wf_expr.args, 0, target_idx)
                } else {
                    self.get_default_arg(&wf_expr.args, 2)
                }
            }

            WindowFunctionKind::Lead => {
                let offset = self.get_offset_arg(&wf_expr.args, 1);
                if pos + offset < partition_size {
                    let target_idx = sorted_partition[pos + offset];
                    self.evaluate_arg(&wf_expr.args, 0, target_idx)
                } else {
                    self.get_default_arg(&wf_expr.args, 2)
                }
            }

            WindowFunctionKind::FirstValue => {
                let frame_rows = self.get_frame_rows(sorted_partition, pos, frame);
                if let Some(&first_idx) = frame_rows.first() {
                    self.evaluate_arg(&wf_expr.args, 0, first_idx)
                } else {
                    Value::Null
                }
            }

            WindowFunctionKind::LastValue => {
                let frame_rows = self.get_frame_rows(sorted_partition, pos, frame);
                if let Some(&last_idx) = frame_rows.last() {
                    self.evaluate_arg(&wf_expr.args, 0, last_idx)
                } else {
                    Value::Null
                }
            }

            WindowFunctionKind::NthValue(n) => {
                let frame_rows = self.get_frame_rows(sorted_partition, pos, frame);
                let n = *n as usize;
                if n > 0 && n <= frame_rows.len() {
                    self.evaluate_arg(&wf_expr.args, 0, frame_rows[n - 1])
                } else {
                    Value::Null
                }
            }

            WindowFunctionKind::Aggregate(agg_kind) => {
                let frame_rows = self.get_frame_rows(sorted_partition, pos, frame);
                self.compute_aggregate_over_frame(agg_kind, &wf_expr.args, &frame_rows)
            }
        }
    }

    /// Get ORDER BY key for a row
    fn get_order_key(&self, wf_expr: &WindowFunctionExpr, row_idx: usize) -> String {
        let order_by: Vec<SortKey> =
            serde_json::from_value(wf_expr.order_by_json.clone()).unwrap_or_default();

        order_by
            .iter()
            .map(|key| {
                let val = self.evaluate_projection_row(&key.expr, &self.buffered_rows[row_idx]);
                format!("{:?}", val)
            })
            .collect::<Vec<_>>()
            .join("|")
    }

    /// Get frame rows for the current position
    fn get_frame_rows(
        &self,
        sorted_partition: &[usize],
        current_pos: usize,
        frame: Option<&WindowFrame>,
    ) -> Vec<usize> {
        let partition_size = sorted_partition.len();

        // Default frame: RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW
        let default_frame = WindowFrame {
            mode: crate::ast::FrameMode::Range,
            start: FrameBound::UnboundedPreceding,
            end: Some(FrameBound::CurrentRow),
        };
        let frame = frame.unwrap_or(&default_frame);

        let start = match &frame.start {
            FrameBound::UnboundedPreceding => 0,
            FrameBound::Preceding(n) => current_pos.saturating_sub(*n as usize),
            FrameBound::CurrentRow => current_pos,
            FrameBound::Following(n) => (current_pos + *n as usize).min(partition_size - 1),
            FrameBound::UnboundedFollowing => partition_size - 1,
        };

        let end = match frame.end.as_ref().unwrap_or(&FrameBound::CurrentRow) {
            FrameBound::UnboundedPreceding => 0,
            FrameBound::Preceding(n) => current_pos.saturating_sub(*n as usize),
            FrameBound::CurrentRow => current_pos,
            FrameBound::Following(n) => (current_pos + *n as usize).min(partition_size - 1),
            FrameBound::UnboundedFollowing => partition_size - 1,
        };

        if start <= end && end < partition_size {
            sorted_partition[start..=end].to_vec()
        } else {
            Vec::new()
        }
    }

    /// Get offset argument (for LAG/LEAD)
    fn get_offset_arg(&self, args: &[Expr], arg_idx: usize) -> usize {
        if let Some(arg) = args.get(arg_idx) {
            if let Expr::Literal(lit) = arg {
                if let crate::ast::LiteralKind::Int(n) = &lit.kind {
                    return *n as usize;
                }
            }
        }
        1 // Default offset
    }

    /// Get default argument value (for LAG/LEAD)
    fn get_default_arg(&self, args: &[Expr], arg_idx: usize) -> Value {
        if let Some(arg) = args.get(arg_idx) {
            if let Expr::Literal(lit) = arg {
                return match &lit.kind {
                    crate::ast::LiteralKind::Null => Value::Null,
                    crate::ast::LiteralKind::Bool(b) => Value::Bool(*b),
                    crate::ast::LiteralKind::Int(n) => Value::Int(*n),
                    crate::ast::LiteralKind::Float(f) => Value::Float(*f),
                    crate::ast::LiteralKind::String(s) => Value::String(s.clone()),
                    crate::ast::LiteralKind::Duration(d) => Value::Duration(*d),
                };
            }
        }
        Value::Null
    }

    /// Evaluate argument at given row index
    fn evaluate_arg(&self, args: &[Expr], arg_idx: usize, row_idx: usize) -> Value {
        if let Some(arg) = args.get(arg_idx) {
            self.evaluate_projection_row(arg, &self.buffered_rows[row_idx])
        } else {
            Value::Null
        }
    }

    /// Compute aggregate over frame rows
    fn compute_aggregate_over_frame(
        &self,
        agg_kind: &AggregateKind,
        args: &[Expr],
        frame_rows: &[usize],
    ) -> Value {
        if frame_rows.is_empty() {
            return Value::Null;
        }

        let values: Vec<Value> = frame_rows
            .iter()
            .map(|&idx| self.evaluate_arg(args, 0, idx))
            .collect();

        match agg_kind {
            AggregateKind::Count => {
                Value::Int(values.iter().filter(|v| !matches!(v, Value::Null)).count() as i64)
            }
            AggregateKind::Sum => {
                let mut sum = 0.0f64;
                for v in &values {
                    match v {
                        Value::Int(n) => sum += *n as f64,
                        Value::Float(f) => sum += *f,
                        _ => {}
                    }
                }
                Value::Float(sum)
            }
            AggregateKind::Avg => {
                let mut sum = 0.0f64;
                let mut count = 0;
                for v in &values {
                    match v {
                        Value::Int(n) => {
                            sum += *n as f64;
                            count += 1;
                        }
                        Value::Float(f) => {
                            sum += *f;
                            count += 1;
                        }
                        _ => {}
                    }
                }
                if count > 0 {
                    Value::Float(sum / count as f64)
                } else {
                    Value::Null
                }
            }
            AggregateKind::Min => values
                .iter()
                .filter(|v| !matches!(v, Value::Null))
                .min_by(|a, b| compare_values(a, b))
                .cloned()
                .unwrap_or(Value::Null),
            AggregateKind::Max => values
                .iter()
                .filter(|v| !matches!(v, Value::Null))
                .max_by(|a, b| compare_values(a, b))
                .cloned()
                .unwrap_or(Value::Null),
            _ => Value::Null, // Other aggregates not commonly used with window frames
        }
    }

    /// Evaluate an expression against a row (simplified evaluator for projections)
    fn evaluate_projection_row(&self, expr: &Expr, row: &Row) -> Value {
        match expr {
            Expr::Literal(lit) => match &lit.kind {
                crate::ast::LiteralKind::Null => Value::Null,
                crate::ast::LiteralKind::Bool(b) => Value::Bool(*b),
                crate::ast::LiteralKind::Int(n) => Value::Int(*n),
                crate::ast::LiteralKind::Float(f) => Value::Float(*f),
                crate::ast::LiteralKind::String(s) => Value::String(s.clone()),
                crate::ast::LiteralKind::Duration(d) => Value::Duration(*d),
            },
            Expr::FieldRef(field) => {
                // Look up in row
                let field_name = field.parts.join(".");
                row.get(&Cow::Owned(field_name.clone()))
                    .or_else(|| row.get(&Cow::Borrowed(field_name.as_str())))
                    .cloned()
                    .unwrap_or_else(|| {
                        // Try span. prefix
                        let with_prefix = format!("span.{}", field_name);
                        row.get(&Cow::Owned(with_prefix))
                            .cloned()
                            .unwrap_or(Value::Null)
                    })
            }
            // For other expressions, use the span evaluator if _span is present
            _ => {
                if let Some(Value::Span(span)) = row.get("_span") {
                    Evaluator::evaluate(expr, span)
                } else {
                    Value::Null
                }
            }
        }
    }
}

#[async_trait]
impl Operator for WindowFunctionOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        // First, buffer all input if not done
        if !self.input_exhausted {
            self.buffer_input().await?;
            self.compute_window_values();
        }

        // Return batches from output
        if let Some(ref rows) = self.output_rows {
            if self.output_position >= rows.len() {
                return Ok(None);
            }

            let batch_size = 1000;
            let end = (self.output_position + batch_size).min(rows.len());
            let batch = rows[self.output_position..end].to_vec();
            self.rows_out += batch.len();
            self.output_position = end;
            Ok(Some(batch))
        } else {
            Ok(None)
        }
    }

    fn stats(&self) -> Option<OperatorStats> {
        Some(OperatorStats {
            rows_in: self.rows_in,
            rows_out: self.rows_out,
            elapsed: self.timer.elapsed(),
            details: Some(format!(
                "{} window functions",
                self.projections
                    .iter()
                    .filter(|p| matches!(p.expr, Expr::WindowFunction(_)))
                    .count()
            )),
        })
    }

    fn operator_name(&self) -> &'static str {
        "WindowFunction"
    }

    fn operator_type(&self) -> &'static str {
        "Window"
    }

    fn children(&self) -> Vec<&dyn Operator> {
        vec![self.input.as_ref()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{FieldRef, SortOrder};
    use crate::lexer::Span;

    fn make_row(pairs: Vec<(&'static str, Value)>) -> Row {
        pairs
            .into_iter()
            .map(|(k, v)| (Cow::Borrowed(k), v))
            .collect()
    }

    struct MockOperator {
        batches: Vec<Vec<Row>>,
        position: usize,
    }

    impl MockOperator {
        fn new(batches: Vec<Vec<Row>>) -> Self {
            Self {
                batches,
                position: 0,
            }
        }
    }

    #[async_trait]
    impl Operator for MockOperator {
        async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
            if self.position >= self.batches.len() {
                return Ok(None);
            }
            let batch = self.batches[self.position].clone();
            self.position += 1;
            Ok(Some(batch))
        }
    }

    #[tokio::test]
    async fn test_row_number() {
        let rows = vec![
            make_row(vec![
                ("name", Value::String("a".into())),
                ("val", Value::Int(1)),
            ]),
            make_row(vec![
                ("name", Value::String("a".into())),
                ("val", Value::Int(2)),
            ]),
            make_row(vec![
                ("name", Value::String("b".into())),
                ("val", Value::Int(3)),
            ]),
        ];

        let input = Box::new(MockOperator::new(vec![rows]));

        // Create ROW_NUMBER() OVER (PARTITION BY name ORDER BY val)
        let wf = WindowFunctionExpr::new(
            WindowFunctionKind::RowNumber,
            vec![],
            vec![Expr::FieldRef(FieldRef::new(
                vec!["name".to_string()],
                Span::default(),
            ))],
            serde_json::to_value(vec![SortKey {
                expr: Expr::FieldRef(FieldRef::new(vec!["val".to_string()], Span::default())),
                order: SortOrder::Ascending,
            }])
            .unwrap(),
            None,
            Span::default(),
        );

        let projection = Projection {
            expr: Expr::WindowFunction(Box::new(wf)),
            alias: Some("rn".to_string()),
            span: Span::default(),
        };

        let mut op = WindowFunctionOperator::new(input, vec![projection]);
        let result = op.next_batch().await.unwrap().unwrap();

        // Partition "a" has 2 rows, "b" has 1 row
        // Row numbers should be 1, 2 for "a" and 1 for "b"
        assert_eq!(result.len(), 3);
    }
}
