//! Hash Join operator for efficient equi-joins

use async_trait::async_trait;
use lmql_core::Result;
use std::borrow::Cow;
use std::collections::HashMap;

use crate::ast::{BinaryOp, Expr, JoinCondition, JoinType};
use crate::exec::eval::Evaluator;
use crate::exec::operators::{Operator, OperatorStats, OperatorTimer};
use crate::exec::{Row, Value};

/// Hash Join operator
///
/// Implements hash join for all join types:
/// - INNER: Only matching rows
/// - LEFT OUTER: All left rows + matching right
/// - RIGHT OUTER: All right rows + matching left
/// - FULL OUTER: All rows from both sides
/// - CROSS: Cartesian product (no condition)
/// - SEMI: Left rows that have at least one match (for EXISTS subqueries)
/// - ANTI: Left rows that have no match (for NOT EXISTS subqueries)
pub struct HashJoinOperator {
    /// Left input operator
    left: Box<dyn Operator>,
    /// Right input operator
    right: Box<dyn Operator>,
    /// Join type
    join_type: JoinType,
    /// Join condition
    condition: Option<JoinCondition>,
    /// Build phase complete
    build_done: bool,
    /// Hash table built from right side (for INNER/LEFT) or left side (for RIGHT)
    hash_table: HashMap<String, Vec<Row>>,
    /// All rows from the build side (for FULL OUTER, track unmatched)
    build_rows: Vec<Row>,
    /// Track which build rows were matched (for FULL OUTER)
    matched_build: Vec<bool>,
    /// Buffered left rows for probe phase
    left_rows: Vec<Row>,
    /// Current position in left rows
    left_idx: usize,
    /// Whether we've output unmatched rows
    unmatched_output: bool,
    /// Stats
    rows_in: usize,
    rows_out: usize,
    timer: OperatorTimer,
    /// Right side column names (for null filling)
    right_columns: Vec<String>,
    /// Left side column names (for null filling in RIGHT join)
    left_columns: Vec<String>,
    /// Common columns for NATURAL JOIN (computed during probe phase)
    natural_join_columns: Option<Vec<String>>,
}

impl HashJoinOperator {
    pub fn new(
        left: Box<dyn Operator>,
        right: Box<dyn Operator>,
        join_type: JoinType,
        condition: Option<JoinCondition>,
    ) -> Self {
        Self {
            left,
            right,
            join_type,
            condition,
            build_done: false,
            hash_table: HashMap::new(),
            build_rows: Vec::new(),
            matched_build: Vec::new(),
            left_rows: Vec::new(),
            left_idx: 0,
            unmatched_output: false,
            rows_in: 0,
            rows_out: 0,
            timer: OperatorTimer::new(),
            right_columns: Vec::new(),
            left_columns: Vec::new(),
            natural_join_columns: None,
        }
    }

    /// Build phase: load right side into hash table
    async fn build(&mut self) -> Result<()> {
        if self.build_done {
            return Ok(());
        }

        self.timer.start();

        // First, collect all rows from build side
        let is_right_outer = self.join_type == JoinType::RightOuter;
        let mut collected_rows: Vec<Row> = Vec::new();
        let mut columns: Option<Vec<String>> = None;

        {
            // For RIGHT join, we build from left side
            let build_input: &mut Box<dyn Operator> = if is_right_outer {
                &mut self.left
            } else {
                &mut self.right
            };

            // Collect all rows from build side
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
                collected_rows.extend(batch);
            }
        }

        self.rows_in += collected_rows.len();

        // Store columns
        if let Some(cols) = columns {
            if is_right_outer {
                self.left_columns = cols;
            } else {
                self.right_columns = cols;
            }
        }

        // Now compute keys and build hash table
        // For NATURAL JOIN, we defer hash table building until we know common columns
        let is_natural = matches!(self.condition, Some(JoinCondition::Natural));

        for row in collected_rows {
            if !is_natural {
                // For non-NATURAL joins, we can compute keys now
                let key = self.compute_key(&row, is_right_outer);
                self.hash_table
                    .entry(key)
                    .or_insert_with(Vec::new)
                    .push(row.clone());
            }
            self.build_rows.push(row);
        }

        // Initialize matched tracking for FULL OUTER
        if self.join_type == JoinType::FullOuter {
            self.matched_build = vec![false; self.build_rows.len()];
        }

        self.build_done = true;
        self.timer.stop();

        Ok(())
    }

    /// Compute hash key from row based on join condition
    fn compute_key(&self, row: &Row, is_left: bool) -> String {
        match &self.condition {
            Some(JoinCondition::On(expr)) => {
                // Extract key fields from ON condition
                self.extract_key_from_expr(expr, row, is_left)
            }
            Some(JoinCondition::Using(columns)) => {
                // Use specified columns
                columns
                    .iter()
                    .map(|c| {
                        row.get(c.as_str())
                            .map(|v| format!("{}", v))
                            .unwrap_or_else(|| "NULL".to_string())
                    })
                    .collect::<Vec<_>>()
                    .join("||")
            }
            Some(JoinCondition::Natural) => {
                // Use common columns (computed after we have both sides)
                if let Some(ref common_cols) = self.natural_join_columns {
                    common_cols
                        .iter()
                        .map(|c| {
                            row.get(c.as_str())
                                .map(|v| format!("{}", v))
                                .unwrap_or_else(|| "NULL".to_string())
                        })
                        .collect::<Vec<_>>()
                        .join("||")
                } else {
                    // Fallback: use all non-internal columns (shouldn't happen after fix)
                    row.iter()
                        .filter(|(k, _)| !k.starts_with('_'))
                        .map(|(k, v)| format!("{}={}", k, v))
                        .collect::<Vec<_>>()
                        .join("||")
                }
            }
            None => {
                // CROSS JOIN - all rows match
                String::new()
            }
        }
    }

    /// Extract key value from an equality expression
    fn extract_key_from_expr(&self, expr: &Expr, row: &Row, is_left: bool) -> String {
        match expr {
            Expr::Binary(bin) if bin.op == BinaryOp::Eq => {
                // For a.x = b.x, extract the appropriate side
                let (left_key, right_key) = self.extract_join_fields(&bin.left, &bin.right);
                let field = if is_left { &left_key } else { &right_key };

                if let Some(field_name) = field {
                    row.get(field_name.as_str())
                        .map(|v| format!("{}", v))
                        .unwrap_or_else(|| "NULL".to_string())
                } else {
                    // Evaluate expression directly
                    if let Some(Value::Span(span)) = row.get("_span") {
                        let val = if is_left {
                            Evaluator::evaluate(&bin.left, span)
                        } else {
                            Evaluator::evaluate(&bin.right, span)
                        };
                        format!("{}", val)
                    } else {
                        "NULL".to_string()
                    }
                }
            }
            Expr::Binary(bin) if bin.op == BinaryOp::And => {
                // Multiple conditions - combine keys
                let left_key = self.extract_key_from_expr(&bin.left, row, is_left);
                let right_key = self.extract_key_from_expr(&bin.right, row, is_left);
                format!("{}||{}", left_key, right_key)
            }
            _ => {
                // Can't extract key - fall back to evaluating
                "".to_string()
            }
        }
    }

    /// Extract field names from join equality condition
    fn extract_join_fields(&self, left: &Expr, right: &Expr) -> (Option<String>, Option<String>) {
        let left_field = match left {
            Expr::FieldRef(fr) => Some(fr.parts.join(".")),
            _ => None,
        };
        let right_field = match right {
            Expr::FieldRef(fr) => Some(fr.parts.join(".")),
            _ => None,
        };
        (left_field, right_field)
    }

    /// Probe phase: match left rows against hash table
    fn probe_batch(&mut self) -> Option<Vec<Row>> {
        let batch_size = 1000;
        let mut output = Vec::new();

        while output.len() < batch_size && self.left_idx < self.left_rows.len() {
            let left_row = &self.left_rows[self.left_idx];
            let key = self.compute_key(left_row, true);

            let matches = if self.join_type == JoinType::Cross {
                // Cross join: match all build rows
                self.build_rows.iter().enumerate().collect::<Vec<_>>()
            } else {
                // Hash lookup
                self.hash_table
                    .get(&key)
                    .map(|rows| {
                        rows.iter()
                            .enumerate()
                            .map(|(_i, r)| {
                                // Find global index in build_rows
                                let global_idx =
                                    self.build_rows.iter().position(|br| br == r).unwrap_or(0);
                                (global_idx, r)
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            };

            match self.join_type {
                JoinType::Semi => {
                    // SEMI JOIN: output left row if it has at least one match
                    if !matches.is_empty() {
                        // Clone left row only (no right columns)
                        output.push(left_row.clone());
                    }
                }
                JoinType::Anti => {
                    // ANTI JOIN: output left row only if it has NO match
                    if matches.is_empty() {
                        output.push(left_row.clone());
                    }
                }
                _ => {
                    if matches.is_empty() {
                        // No match
                        match self.join_type {
                            JoinType::LeftOuter | JoinType::FullOuter => {
                                // Output left row with NULLs for right columns
                                let row = self.merge_rows(left_row, None);
                                output.push(row);
                            }
                            _ => {
                                // INNER/RIGHT/CROSS: skip unmatched left rows
                            }
                        }
                    } else {
                        // Has matches
                        for (build_idx, right_row) in matches {
                            // Mark as matched for FULL OUTER
                            if self.join_type == JoinType::FullOuter
                                && build_idx < self.matched_build.len()
                            {
                                self.matched_build[build_idx] = true;
                            }

                            let row = self.merge_rows(left_row, Some(right_row));
                            output.push(row);
                        }
                    }
                }
            }

            self.left_idx += 1;
        }

        if output.is_empty() {
            None
        } else {
            Some(output)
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
                // Avoid key collision - prefix with right_ if exists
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

    /// Get unmatched build rows for FULL OUTER join
    fn get_unmatched_batch(&mut self) -> Option<Vec<Row>> {
        if self.unmatched_output || self.join_type != JoinType::FullOuter {
            return None;
        }

        let mut output = Vec::new();

        for (i, row) in self.build_rows.iter().enumerate() {
            if !self.matched_build[i] {
                // Create row with NULLs for left columns
                let mut result = Row::new();

                // Fill left columns with NULL
                for col in &self.left_columns {
                    let key: Cow<'static, str> = Cow::Owned(col.clone());
                    result.insert(key, Value::Null);
                }

                // Add right columns
                for (k, v) in row.iter() {
                    result.insert(k.clone(), v.clone());
                }

                output.push(result);
            }
        }

        self.unmatched_output = true;

        if output.is_empty() {
            None
        } else {
            Some(output)
        }
    }
}

#[async_trait]
impl Operator for HashJoinOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        // Build phase
        self.build().await?;

        // Load probe side if not done
        if self.left_rows.is_empty() && self.left_idx == 0 {
            self.timer.start();

            let probe_input = if self.join_type == JoinType::RightOuter {
                &mut self.right
            } else {
                &mut self.left
            };

            while let Some(batch) = probe_input.next_batch().await? {
                self.rows_in += batch.len();

                // Capture column names
                if self.left_rows.is_empty() && !batch.is_empty() {
                    let columns: Vec<String> = batch[0]
                        .keys()
                        .filter(|k| !k.starts_with('_'))
                        .map(|k| k.to_string())
                        .collect();
                    if self.join_type == JoinType::RightOuter {
                        self.right_columns = columns;
                    } else {
                        self.left_columns = columns;
                    }
                }

                self.left_rows.extend(batch);
            }

            // For NATURAL JOIN, now we can compute common columns and build hash table
            if matches!(self.condition, Some(JoinCondition::Natural))
                && self.natural_join_columns.is_none()
            {
                // Compute intersection of left and right columns
                let common: Vec<String> = self
                    .left_columns
                    .iter()
                    .filter(|c| self.right_columns.contains(c))
                    .cloned()
                    .collect();

                // Also include right columns that are in left (for RIGHT OUTER)
                let common = if self.join_type == JoinType::RightOuter {
                    self.right_columns
                        .iter()
                        .filter(|c| self.left_columns.contains(c))
                        .cloned()
                        .collect()
                } else {
                    common
                };

                self.natural_join_columns = Some(common);

                // Rebuild hash table with correct keys
                let is_right_outer = self.join_type == JoinType::RightOuter;
                for row in &self.build_rows {
                    let key = self.compute_key(row, is_right_outer);
                    self.hash_table
                        .entry(key)
                        .or_insert_with(Vec::new)
                        .push(row.clone());
                }
            }

            self.timer.stop();
        }

        self.timer.start();

        // Probe phase
        if let Some(batch) = self.probe_batch() {
            self.rows_out += batch.len();
            self.timer.stop();
            return Ok(Some(batch));
        }

        // For FULL OUTER, output unmatched build rows
        if let Some(batch) = self.get_unmatched_batch() {
            self.rows_out += batch.len();
            self.timer.stop();
            return Ok(Some(batch));
        }

        self.timer.stop();
        Ok(None)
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
                "type={}, build_rows={}, probe_rows={}",
                self.join_type,
                self.build_rows.len(),
                self.left_rows.len()
            )),
        })
    }

    fn operator_name(&self) -> &'static str {
        "HashJoin"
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
    use crate::exec::operators::Operator;
    use std::borrow::Cow;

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
    async fn test_inner_join() {
        let left = vec![vec![
            make_row(vec![
                ("id", Value::Int(1)),
                ("name", Value::String("Alice".to_string())),
            ]),
            make_row(vec![
                ("id", Value::Int(2)),
                ("name", Value::String("Bob".to_string())),
            ]),
            make_row(vec![
                ("id", Value::Int(3)),
                ("name", Value::String("Charlie".to_string())),
            ]),
        ]];

        let right = vec![vec![
            make_row(vec![("id", Value::Int(1)), ("value", Value::Int(100))]),
            make_row(vec![("id", Value::Int(3)), ("value", Value::Int(300))]),
        ]];

        let mut join = HashJoinOperator::new(
            Box::new(MockOperator::new(left)),
            Box::new(MockOperator::new(right)),
            JoinType::Inner,
            Some(JoinCondition::Using(vec!["id".to_string()])),
        );

        let mut all_rows = Vec::new();
        while let Some(batch) = join.next_batch().await.unwrap() {
            all_rows.extend(batch);
        }

        // Should have 2 matching rows (id=1 and id=3)
        assert_eq!(all_rows.len(), 2);
    }

    #[tokio::test]
    async fn test_left_join() {
        let left = vec![vec![
            make_row(vec![
                ("id", Value::Int(1)),
                ("name", Value::String("Alice".to_string())),
            ]),
            make_row(vec![
                ("id", Value::Int(2)),
                ("name", Value::String("Bob".to_string())),
            ]),
        ]];

        let right = vec![vec![make_row(vec![
            ("id", Value::Int(1)),
            ("value", Value::Int(100)),
        ])]];

        let mut join = HashJoinOperator::new(
            Box::new(MockOperator::new(left)),
            Box::new(MockOperator::new(right)),
            JoinType::LeftOuter,
            Some(JoinCondition::Using(vec!["id".to_string()])),
        );

        let mut all_rows = Vec::new();
        while let Some(batch) = join.next_batch().await.unwrap() {
            all_rows.extend(batch);
        }

        // Should have 2 rows (Alice matched, Bob with NULLs)
        assert_eq!(all_rows.len(), 2);
    }

    #[tokio::test]
    async fn test_cross_join() {
        let left = vec![vec![
            make_row(vec![("a", Value::Int(1))]),
            make_row(vec![("a", Value::Int(2))]),
        ]];

        let right = vec![vec![
            make_row(vec![("b", Value::Int(10))]),
            make_row(vec![("b", Value::Int(20))]),
        ]];

        let mut join = HashJoinOperator::new(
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
    async fn test_natural_join() {
        // Left table: id, name
        let left = vec![vec![
            make_row(vec![
                ("id", Value::Int(1)),
                ("name", Value::String("Alice".to_string())),
            ]),
            make_row(vec![
                ("id", Value::Int(2)),
                ("name", Value::String("Bob".to_string())),
            ]),
            make_row(vec![
                ("id", Value::Int(3)),
                ("name", Value::String("Charlie".to_string())),
            ]),
        ]];

        // Right table: id, value (shares "id" column with left)
        let right = vec![vec![
            make_row(vec![("id", Value::Int(1)), ("value", Value::Int(100))]),
            make_row(vec![("id", Value::Int(3)), ("value", Value::Int(300))]),
        ]];

        let mut join = HashJoinOperator::new(
            Box::new(MockOperator::new(left)),
            Box::new(MockOperator::new(right)),
            JoinType::Inner,
            Some(JoinCondition::Natural),
        );

        let mut all_rows = Vec::new();
        while let Some(batch) = join.next_batch().await.unwrap() {
            all_rows.extend(batch);
        }

        // Should have 2 matching rows (id=1 and id=3)
        assert_eq!(all_rows.len(), 2);

        // Verify the joined data
        for row in &all_rows {
            let id = row.get("id").unwrap();
            let value = row.get("value").unwrap();
            match id {
                Value::Int(1) => assert_eq!(value, &Value::Int(100)),
                Value::Int(3) => assert_eq!(value, &Value::Int(300)),
                _ => panic!("Unexpected id: {:?}", id),
            }
        }
    }

    #[tokio::test]
    async fn test_natural_left_join() {
        // Left table: id, name
        let left = vec![vec![
            make_row(vec![
                ("id", Value::Int(1)),
                ("name", Value::String("Alice".to_string())),
            ]),
            make_row(vec![
                ("id", Value::Int(2)),
                ("name", Value::String("Bob".to_string())),
            ]),
        ]];

        // Right table: id, value
        let right = vec![vec![make_row(vec![
            ("id", Value::Int(1)),
            ("value", Value::Int(100)),
        ])]];

        let mut join = HashJoinOperator::new(
            Box::new(MockOperator::new(left)),
            Box::new(MockOperator::new(right)),
            JoinType::LeftOuter,
            Some(JoinCondition::Natural),
        );

        let mut all_rows = Vec::new();
        while let Some(batch) = join.next_batch().await.unwrap() {
            all_rows.extend(batch);
        }

        // Should have 2 rows (Alice matched, Bob with NULLs)
        assert_eq!(all_rows.len(), 2);
    }

    #[tokio::test]
    async fn test_semi_join() {
        // Left table: id, name
        let left = vec![vec![
            make_row(vec![
                ("id", Value::Int(1)),
                ("name", Value::String("Alice".to_string())),
            ]),
            make_row(vec![
                ("id", Value::Int(2)),
                ("name", Value::String("Bob".to_string())),
            ]),
            make_row(vec![
                ("id", Value::Int(3)),
                ("name", Value::String("Charlie".to_string())),
            ]),
        ]];

        // Right table: id, value (multiple matches for id=1)
        let right = vec![vec![
            make_row(vec![("id", Value::Int(1)), ("value", Value::Int(100))]),
            make_row(vec![("id", Value::Int(1)), ("value", Value::Int(200))]), // Duplicate match
            make_row(vec![("id", Value::Int(3)), ("value", Value::Int(300))]),
        ]];

        let mut join = HashJoinOperator::new(
            Box::new(MockOperator::new(left)),
            Box::new(MockOperator::new(right)),
            JoinType::Semi,
            Some(JoinCondition::Using(vec!["id".to_string()])),
        );

        let mut all_rows = Vec::new();
        while let Some(batch) = join.next_batch().await.unwrap() {
            all_rows.extend(batch);
        }

        // SEMI join should return 2 rows (id=1 and id=3) even though id=1 has 2 matches
        // Bob (id=2) has no match so is excluded
        assert_eq!(
            all_rows.len(),
            2,
            "SEMI join should return left rows with matches, but only once per left row"
        );

        // Should only have left columns (no value column from right)
        for row in &all_rows {
            assert!(row.contains_key("name"), "Should have left column 'name'");
            // Verify the IDs are 1 and 3
            let id = row.get("id").unwrap();
            assert!(
                matches!(id, Value::Int(1) | Value::Int(3)),
                "IDs should be 1 or 3"
            );
        }
    }

    #[tokio::test]
    async fn test_anti_join() {
        // Left table: id, name
        let left = vec![vec![
            make_row(vec![
                ("id", Value::Int(1)),
                ("name", Value::String("Alice".to_string())),
            ]),
            make_row(vec![
                ("id", Value::Int(2)),
                ("name", Value::String("Bob".to_string())),
            ]),
            make_row(vec![
                ("id", Value::Int(3)),
                ("name", Value::String("Charlie".to_string())),
            ]),
        ]];

        // Right table: id, value
        let right = vec![vec![
            make_row(vec![("id", Value::Int(1)), ("value", Value::Int(100))]),
            make_row(vec![("id", Value::Int(3)), ("value", Value::Int(300))]),
        ]];

        let mut join = HashJoinOperator::new(
            Box::new(MockOperator::new(left)),
            Box::new(MockOperator::new(right)),
            JoinType::Anti,
            Some(JoinCondition::Using(vec!["id".to_string()])),
        );

        let mut all_rows = Vec::new();
        while let Some(batch) = join.next_batch().await.unwrap() {
            all_rows.extend(batch);
        }

        // ANTI join should return only Bob (id=2) who has no match
        assert_eq!(
            all_rows.len(),
            1,
            "ANTI join should return left rows WITHOUT matches"
        );

        let row = &all_rows[0];
        assert_eq!(row.get("id").unwrap(), &Value::Int(2));
        assert_eq!(row.get("name").unwrap(), &Value::String("Bob".to_string()));
    }
}
