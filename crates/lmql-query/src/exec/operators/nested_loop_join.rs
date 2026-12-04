//! Nested Loop Join operator for complex join conditions
//!
//! Used for:
//! - Theta joins (non-equi conditions like t1.x > t2.y)
//! - Complex ON conditions that can't be converted to equi-join
//! - Fallback when hash join is not applicable

use async_trait::async_trait;
use lmql_core::Result;
use std::borrow::Cow;

use crate::ast::{Expr, JoinType};
use crate::exec::operators::{HavingFilterOperator, Operator, OperatorStats, OperatorTimer};
use crate::exec::{Row, Value};

/// Nested Loop Join operator
///
/// Implements nested loop join for all join types:
/// - INNER: Only matching rows
/// - LEFT OUTER: All left rows + matching right
/// - RIGHT OUTER: All right rows + matching left
/// - FULL OUTER: All rows from both sides
/// - CROSS: Cartesian product (no condition)
/// - SEMI: Left rows that have at least one match (for EXISTS subqueries)
/// - ANTI: Left rows that have no match (for NOT EXISTS subqueries)
///
/// Algorithm:
/// 1. Build phase: Materialize right side into memory
/// 2. Probe phase: For each left row, iterate all right rows
/// 3. Evaluate condition for each (left, right) pair
pub struct NestedLoopJoinOperator {
    /// Left input operator
    left: Box<dyn Operator>,
    /// Right input operator
    right: Box<dyn Operator>,
    /// Join type
    join_type: JoinType,
    /// Join condition (evaluated for each row pair)
    condition: Option<Expr>,

    // Build phase state
    /// All rows from right side (materialized)
    right_rows: Vec<Row>,
    /// Right side column names
    right_columns: Vec<String>,
    /// Build phase complete
    build_done: bool,

    // Probe phase state
    /// Buffered left rows
    left_buffer: Vec<Row>,
    /// Current position in left buffer
    left_idx: usize,
    /// Current position in right rows
    right_idx: usize,
    /// Left side column names
    left_columns: Vec<String>,
    /// Probe input exhausted
    left_exhausted: bool,

    // Outer join tracking
    /// Which left rows have been matched
    left_matched: Vec<bool>,
    /// Which right rows have been matched (for FULL OUTER)
    right_matched: Vec<bool>,
    /// Output unmatched right rows (for FULL OUTER)
    right_output_idx: usize,
    /// Whether we've started outputting unmatched
    outputting_unmatched: bool,

    // Stats
    rows_in: usize,
    rows_out: usize,
    timer: OperatorTimer,
}

impl NestedLoopJoinOperator {
    pub fn new(
        left: Box<dyn Operator>,
        right: Box<dyn Operator>,
        join_type: JoinType,
        condition: Option<Expr>,
    ) -> Self {
        Self {
            left,
            right,
            join_type,
            condition,
            right_rows: Vec::new(),
            right_columns: Vec::new(),
            build_done: false,
            left_buffer: Vec::new(),
            left_idx: 0,
            right_idx: 0,
            left_columns: Vec::new(),
            left_exhausted: false,
            left_matched: Vec::new(),
            right_matched: Vec::new(),
            right_output_idx: 0,
            outputting_unmatched: false,
            rows_in: 0,
            rows_out: 0,
            timer: OperatorTimer::new(),
        }
    }

    /// Build phase: materialize right side
    async fn build(&mut self) -> Result<()> {
        if self.build_done {
            return Ok(());
        }

        self.timer.start();

        // Determine build side based on join type
        let build_input = if self.join_type == JoinType::RightOuter {
            &mut self.left
        } else {
            &mut self.right
        };

        let mut columns: Option<Vec<String>> = None;

        while let Some(batch) = build_input.next_batch().await? {
            // Capture column names from first batch
            if columns.is_none() && !batch.is_empty() {
                columns = Some(
                    batch[0]
                        .keys()
                        .filter(|k| !k.starts_with('_'))
                        .map(|k| k.to_string())
                        .collect(),
                );
            }

            self.rows_in += batch.len();

            if self.join_type == JoinType::RightOuter {
                // For RIGHT OUTER, we build from left
                self.left_buffer.extend(batch);
            } else {
                self.right_rows.extend(batch);
            }
        }

        // Store columns
        if let Some(cols) = columns {
            if self.join_type == JoinType::RightOuter {
                self.left_columns = cols;
            } else {
                self.right_columns = cols;
            }
        }

        // Initialize match tracking
        if self.join_type == JoinType::FullOuter {
            self.right_matched = vec![false; self.right_rows.len()];
        }

        self.build_done = true;
        self.timer.stop();

        Ok(())
    }

    /// Load probe side rows
    async fn load_probe_rows(&mut self) -> Result<bool> {
        if self.left_exhausted {
            return Ok(false);
        }

        self.timer.start();

        // For RIGHT OUTER, probe from right side
        let probe_input = if self.join_type == JoinType::RightOuter {
            &mut self.right
        } else {
            &mut self.left
        };

        if let Some(batch) = probe_input.next_batch().await? {
            // Capture column names from first batch
            if self.left_columns.is_empty() && !batch.is_empty() {
                let cols: Vec<String> = batch[0]
                    .keys()
                    .filter(|k| !k.starts_with('_'))
                    .map(|k| k.to_string())
                    .collect();

                if self.join_type == JoinType::RightOuter {
                    self.right_columns = cols;
                } else {
                    self.left_columns = cols;
                }
            }

            self.rows_in += batch.len();

            // Initialize match tracking for this batch
            let batch_len = batch.len();
            if self.join_type == JoinType::RightOuter {
                self.right_rows = batch;
                self.right_matched = vec![false; batch_len];
            } else {
                self.left_buffer = batch;
                self.left_matched = vec![false; batch_len];
            }

            self.left_idx = 0;
            self.right_idx = 0;
            self.timer.stop();
            return Ok(true);
        }

        self.left_exhausted = true;
        self.timer.stop();
        Ok(false)
    }

    /// Evaluate join condition for a pair of rows
    fn evaluate_condition(&self, left_row: &Row, right_row: &Row) -> bool {
        match &self.condition {
            None => true, // CROSS JOIN or no condition
            Some(expr) => {
                // Merge rows for evaluation
                let mut merged = left_row.clone();
                for (k, v) in right_row.iter() {
                    let key = if merged.contains_key(k.as_ref()) && !k.starts_with('_') {
                        Cow::Owned(format!("right_{}", k))
                    } else {
                        k.clone()
                    };
                    merged.insert(key, v.clone());
                }

                // Evaluate condition using merged row
                // Reuse HavingFilterOperator's row evaluation logic
                match HavingFilterOperator::eval_expr(expr, &merged) {
                    Value::Bool(true) => true,
                    _ => false,
                }
            }
        }
    }

    /// Merge left and right rows
    fn merge_rows(&self, left: &Row, right: Option<&Row>) -> Row {
        let mut result = Row::new();

        // Add left columns
        for (k, v) in left.iter() {
            result.insert(k.clone(), v.clone());
        }

        // Add right columns
        if let Some(r) = right {
            for (k, v) in r.iter() {
                let key = if result.contains_key(k.as_ref()) && !k.starts_with('_') {
                    Cow::Owned(format!("right_{}", k))
                } else {
                    k.clone()
                };
                result.insert(key, v.clone());
            }
        } else {
            // Fill right columns with NULL
            for col in &self.right_columns {
                let key: Cow<'static, str> = Cow::Owned(col.clone());
                result.insert(key, Value::Null);
            }
        }

        result
    }

    /// Create row with left side NULLs (for RIGHT OUTER unmatched)
    fn merge_rows_null_left(&self, right: &Row) -> Row {
        let mut result = Row::new();

        // Fill left columns with NULL
        for col in &self.left_columns {
            let key: Cow<'static, str> = Cow::Owned(col.clone());
            result.insert(key, Value::Null);
        }

        // Add right columns
        for (k, v) in right.iter() {
            let key = if result.contains_key(k.as_ref()) && !k.starts_with('_') {
                Cow::Owned(format!("right_{}", k))
            } else {
                k.clone()
            };
            result.insert(key, v.clone());
        }

        result
    }

    /// Process probe phase - nested loop
    fn probe_batch(&mut self) -> Option<Vec<Row>> {
        let batch_size = 1000;
        let mut output = Vec::new();

        // Handle RIGHT OUTER by swapping roles
        let (probe_rows, build_rows) = if self.join_type == JoinType::RightOuter {
            (&self.right_rows, &self.left_buffer)
        } else {
            (&self.left_buffer, &self.right_rows)
        };

        while output.len() < batch_size {
            // Check if we've processed all probe rows
            if self.left_idx >= probe_rows.len() {
                break;
            }

            let probe_row = &probe_rows[self.left_idx];

            // Handle SEMI and ANTI joins differently
            match self.join_type {
                JoinType::Semi => {
                    // SEMI JOIN: output left row if it has at least one match
                    let mut found_match = false;
                    while self.right_idx < build_rows.len() {
                        let build_row = &build_rows[self.right_idx];
                        self.right_idx += 1;

                        if self.evaluate_condition(probe_row, build_row) {
                            found_match = true;
                            break;
                        }
                    }
                    if found_match {
                        output.push(probe_row.clone());
                    }
                    // Move to next probe row
                    self.left_idx += 1;
                    self.right_idx = 0;
                }
                JoinType::Anti => {
                    // ANTI JOIN: output left row only if it has NO match
                    let mut found_match = false;
                    for build_row in build_rows.iter() {
                        if self.evaluate_condition(probe_row, build_row) {
                            found_match = true;
                            break;
                        }
                    }
                    if !found_match {
                        output.push(probe_row.clone());
                    }
                    // Move to next probe row
                    self.left_idx += 1;
                    self.right_idx = 0;
                }
                _ => {
                    // Standard join types (INNER, LEFT, RIGHT, FULL, CROSS)
                    // Check against all build rows starting from right_idx
                    while self.right_idx < build_rows.len() {
                        let build_row = &build_rows[self.right_idx];

                        // For RIGHT OUTER, probe is right, build is left
                        let (left_row, right_row) = if self.join_type == JoinType::RightOuter {
                            (build_row, probe_row)
                        } else {
                            (probe_row, build_row)
                        };

                        let matches = self.evaluate_condition(left_row, right_row);

                        if matches {
                            // Mark as matched
                            if self.join_type == JoinType::RightOuter {
                                if self.left_idx < self.right_matched.len() {
                                    self.right_matched[self.left_idx] = true;
                                }
                            } else {
                                if self.left_idx < self.left_matched.len() {
                                    self.left_matched[self.left_idx] = true;
                                }
                                if self.join_type == JoinType::FullOuter
                                    && self.right_idx < self.right_matched.len()
                                {
                                    self.right_matched[self.right_idx] = true;
                                }
                            }

                            let row = self.merge_rows(left_row, Some(right_row));
                            output.push(row);
                        }

                        self.right_idx += 1;

                        if output.len() >= batch_size {
                            return Some(output);
                        }
                    }

                    // Done with this probe row
                    // For LEFT OUTER: output unmatched left row with NULLs
                    if matches!(self.join_type, JoinType::LeftOuter | JoinType::FullOuter) {
                        if self.left_idx < self.left_matched.len()
                            && !self.left_matched[self.left_idx]
                        {
                            let row = self.merge_rows(probe_row, None);
                            output.push(row);
                        }
                    }

                    // Move to next probe row
                    self.left_idx += 1;
                    self.right_idx = 0;
                }
            }
        }

        if output.is_empty() {
            None
        } else {
            Some(output)
        }
    }

    /// Output unmatched right rows for FULL OUTER join
    fn output_unmatched_right(&mut self) -> Option<Vec<Row>> {
        if self.join_type != JoinType::FullOuter {
            return None;
        }

        let batch_size = 1000;
        let mut output = Vec::new();

        while self.right_output_idx < self.right_rows.len() && output.len() < batch_size {
            if !self.right_matched[self.right_output_idx] {
                let row = self.merge_rows_null_left(&self.right_rows[self.right_output_idx]);
                output.push(row);
            }
            self.right_output_idx += 1;
        }

        if output.is_empty() {
            None
        } else {
            Some(output)
        }
    }
}

#[async_trait]
impl Operator for NestedLoopJoinOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        // Build phase: materialize build side
        self.build().await?;

        self.timer.start();

        loop {
            // If we have probe rows, process them
            if !self.left_buffer.is_empty() || !self.right_rows.is_empty() {
                if let Some(batch) = self.probe_batch() {
                    self.rows_out += batch.len();
                    self.timer.stop();
                    return Ok(Some(batch));
                }
            }

            // If we're outputting unmatched for FULL OUTER
            if self.outputting_unmatched {
                if let Some(batch) = self.output_unmatched_right() {
                    self.rows_out += batch.len();
                    self.timer.stop();
                    return Ok(Some(batch));
                }
                self.timer.stop();
                return Ok(None);
            }

            // Load more probe rows
            if self.load_probe_rows().await? {
                continue;
            }

            // Probe exhausted, start outputting unmatched for FULL OUTER
            if self.join_type == JoinType::FullOuter && !self.outputting_unmatched {
                self.outputting_unmatched = true;
                continue;
            }

            self.timer.stop();
            return Ok(None);
        }
    }

    fn segments_scanned(&self) -> usize {
        self.left.segments_scanned() + self.right.segments_scanned()
    }

    fn segments_skipped(&self) -> usize {
        self.left.segments_skipped() + self.right.segments_skipped()
    }

    fn stats(&self) -> Option<OperatorStats> {
        Some(OperatorStats {
            rows_in: self.rows_in,
            rows_out: self.rows_out,
            elapsed: self.timer.elapsed(),
            details: Some(format!(
                "type={}, build_rows={}, algorithm=nested_loop",
                self.join_type,
                self.right_rows.len()
            )),
        })
    }

    fn operator_name(&self) -> &'static str {
        "NestedLoopJoin"
    }

    fn operator_type(&self) -> &'static str {
        "Join"
    }

    fn children(&self) -> Vec<&dyn Operator> {
        vec![self.left.as_ref(), self.right.as_ref()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::BinaryOp;
    use crate::exec::operators::Operator;

    /// Simple test operator that yields pre-defined rows
    struct MockOperator {
        rows: Vec<Vec<Row>>,
        idx: usize,
    }

    impl MockOperator {
        fn new(rows: Vec<Vec<Row>>) -> Self {
            Self { rows, idx: 0 }
        }
    }

    #[async_trait]
    impl Operator for MockOperator {
        async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
            if self.idx >= self.rows.len() {
                return Ok(None);
            }
            let batch = self.rows[self.idx].clone();
            self.idx += 1;
            Ok(Some(batch))
        }
    }

    fn make_row(pairs: Vec<(&str, Value)>) -> Row {
        let mut row = Row::new();
        for (k, v) in pairs {
            row.insert(Cow::Owned(k.to_string()), v);
        }
        row
    }

    #[tokio::test]
    async fn test_nested_loop_cross_join() {
        let left = vec![vec![
            make_row(vec![("a", Value::Int(1))]),
            make_row(vec![("a", Value::Int(2))]),
        ]];

        let right = vec![vec![
            make_row(vec![("b", Value::Int(10))]),
            make_row(vec![("b", Value::Int(20))]),
        ]];

        let mut join = NestedLoopJoinOperator::new(
            Box::new(MockOperator::new(left)),
            Box::new(MockOperator::new(right)),
            JoinType::Cross,
            None,
        );

        let mut all_rows = Vec::new();
        while let Some(batch) = join.next_batch().await.unwrap() {
            all_rows.extend(batch);
        }

        // Should have 4 rows (2 * 2 = cartesian product)
        assert_eq!(all_rows.len(), 4);
    }

    #[tokio::test]
    async fn test_nested_loop_theta_join() {
        // Test: t1.x > t2.y (theta join)
        let left = vec![vec![
            make_row(vec![("x", Value::Int(10))]),
            make_row(vec![("x", Value::Int(5))]),
            make_row(vec![("x", Value::Int(15))]),
        ]];

        let right = vec![vec![
            make_row(vec![("y", Value::Int(7))]),
            make_row(vec![("y", Value::Int(12))]),
        ]];

        // Condition: x > y
        let condition = Expr::Binary(Box::new(crate::ast::BinaryExpr {
            left: Expr::FieldRef(crate::ast::FieldRef {
                parts: vec!["x".to_string()],
                span: Default::default(),
            }),
            op: BinaryOp::Gt,
            right: Expr::FieldRef(crate::ast::FieldRef {
                parts: vec!["y".to_string()],
                span: Default::default(),
            }),
            span: Default::default(),
        }));

        let mut join = NestedLoopJoinOperator::new(
            Box::new(MockOperator::new(left)),
            Box::new(MockOperator::new(right)),
            JoinType::Inner,
            Some(condition),
        );

        let mut all_rows = Vec::new();
        while let Some(batch) = join.next_batch().await.unwrap() {
            all_rows.extend(batch);
        }

        // Expected matches:
        // x=10 > y=7 ✓
        // x=5 > y=7 ✗
        // x=15 > y=7 ✓
        // x=15 > y=12 ✓
        // Total: 3 matches
        assert_eq!(all_rows.len(), 3);
    }

    #[tokio::test]
    async fn test_nested_loop_left_outer() {
        let left = vec![vec![
            make_row(vec![("id", Value::Int(1))]),
            make_row(vec![("id", Value::Int(2))]),
            make_row(vec![("id", Value::Int(3))]),
        ]];

        let right = vec![vec![make_row(vec![
            ("id", Value::Int(1)),
            ("val", Value::Int(100)),
        ])]];

        // Condition: left.id = right.id (simulated with field comparison)
        // For simplicity, we'll use a condition that checks id equality
        let condition = Expr::Binary(Box::new(crate::ast::BinaryExpr {
            left: Expr::FieldRef(crate::ast::FieldRef {
                parts: vec!["id".to_string()],
                span: Default::default(),
            }),
            op: BinaryOp::Eq,
            right: Expr::FieldRef(crate::ast::FieldRef {
                parts: vec!["right_id".to_string()],
                span: Default::default(),
            }),
            span: Default::default(),
        }));

        let mut join = NestedLoopJoinOperator::new(
            Box::new(MockOperator::new(left)),
            Box::new(MockOperator::new(right)),
            JoinType::LeftOuter,
            Some(condition),
        );

        let mut all_rows = Vec::new();
        while let Some(batch) = join.next_batch().await.unwrap() {
            all_rows.extend(batch);
        }

        // Should have 3 rows:
        // - id=1 matches with right (val=100)
        // - id=2 unmatched (val=NULL)
        // - id=3 unmatched (val=NULL)
        assert_eq!(all_rows.len(), 3);
    }

    #[tokio::test]
    async fn test_nested_loop_semi_join() {
        // Test SEMI JOIN: returns left rows that have at least one match
        let left = vec![vec![
            make_row(vec![("x", Value::Int(5))]),
            make_row(vec![("x", Value::Int(10))]),
            make_row(vec![("x", Value::Int(15))]),
        ]];

        let right = vec![vec![
            make_row(vec![("y", Value::Int(7))]),  // x=10 > y=7, x=15 > y=7
            make_row(vec![("y", Value::Int(12))]), // x=15 > y=12
        ]];

        // Condition: x > y (theta join)
        let condition = Expr::Binary(Box::new(crate::ast::BinaryExpr {
            left: Expr::FieldRef(crate::ast::FieldRef {
                parts: vec!["x".to_string()],
                span: Default::default(),
            }),
            op: BinaryOp::Gt,
            right: Expr::FieldRef(crate::ast::FieldRef {
                parts: vec!["y".to_string()],
                span: Default::default(),
            }),
            span: Default::default(),
        }));

        let mut join = NestedLoopJoinOperator::new(
            Box::new(MockOperator::new(left)),
            Box::new(MockOperator::new(right)),
            JoinType::Semi,
            Some(condition),
        );

        let mut all_rows = Vec::new();
        while let Some(batch) = join.next_batch().await.unwrap() {
            all_rows.extend(batch);
        }

        // SEMI JOIN should return:
        // - x=5 has no match (5 > 7 false, 5 > 12 false) - excluded
        // - x=10 has match (10 > 7 true) - included once
        // - x=15 has matches (15 > 7 true, 15 > 12 true) - included once
        assert_eq!(
            all_rows.len(),
            2,
            "SEMI join should return left rows with at least one match"
        );

        let x_values: Vec<_> = all_rows
            .iter()
            .map(|r| r.get("x").unwrap().clone())
            .collect();
        assert!(x_values.contains(&Value::Int(10)));
        assert!(x_values.contains(&Value::Int(15)));
    }

    #[tokio::test]
    async fn test_nested_loop_anti_join() {
        // Test ANTI JOIN: returns left rows that have NO match
        let left = vec![vec![
            make_row(vec![("x", Value::Int(5))]),
            make_row(vec![("x", Value::Int(10))]),
            make_row(vec![("x", Value::Int(15))]),
        ]];

        let right = vec![vec![
            make_row(vec![("y", Value::Int(7))]),  // x=10 > y=7, x=15 > y=7
            make_row(vec![("y", Value::Int(12))]), // x=15 > y=12
        ]];

        // Condition: x > y (theta join)
        let condition = Expr::Binary(Box::new(crate::ast::BinaryExpr {
            left: Expr::FieldRef(crate::ast::FieldRef {
                parts: vec!["x".to_string()],
                span: Default::default(),
            }),
            op: BinaryOp::Gt,
            right: Expr::FieldRef(crate::ast::FieldRef {
                parts: vec!["y".to_string()],
                span: Default::default(),
            }),
            span: Default::default(),
        }));

        let mut join = NestedLoopJoinOperator::new(
            Box::new(MockOperator::new(left)),
            Box::new(MockOperator::new(right)),
            JoinType::Anti,
            Some(condition),
        );

        let mut all_rows = Vec::new();
        while let Some(batch) = join.next_batch().await.unwrap() {
            all_rows.extend(batch);
        }

        // ANTI JOIN should return only:
        // - x=5 has no match (5 > 7 false, 5 > 12 false) - included
        // - x=10 has match (10 > 7 true) - excluded
        // - x=15 has matches (15 > 7 true, 15 > 12 true) - excluded
        assert_eq!(
            all_rows.len(),
            1,
            "ANTI join should return left rows WITHOUT matches"
        );

        assert_eq!(all_rows[0].get("x").unwrap(), &Value::Int(5));
    }
}
