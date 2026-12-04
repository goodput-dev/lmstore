//! Set operation operators (UNION, INTERSECT, EXCEPT)

use async_trait::async_trait;
use lmql_core::Result;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use crate::exec::operators::{Operator, OperatorStats, OperatorTimer};
use crate::exec::{Row, Value};

// =============================================================================
// Shared Row Hashing (similar to DistinctOperator)
// =============================================================================

/// Compute hash of a row by directly hashing values
fn row_hash(row: &Row) -> u64 {
    use std::collections::hash_map::DefaultHasher;

    let mut hasher = DefaultHasher::new();

    // Sort keys for stable ordering
    let mut keys: Vec<&Cow<'static, str>> = row.keys().collect();
    keys.sort();

    for key in keys {
        // Skip internal keys (like _span, _trace)
        if key.starts_with('_') {
            continue;
        }
        // Hash the key
        key.as_ref().hash(&mut hasher);

        // Hash the value directly
        if let Some(value) = row.get(key) {
            hash_value(value, &mut hasher);
        }
    }

    hasher.finish()
}

/// Hash a Value directly without string conversion
fn hash_value<H: Hasher>(value: &Value, state: &mut H) {
    // Hash discriminant first for type distinction
    std::mem::discriminant(value).hash(state);

    match value {
        Value::Null => {}
        Value::Bool(b) => b.hash(state),
        Value::Int(n) => n.hash(state),
        Value::Float(f) => f.to_bits().hash(state),
        Value::String(s) => s.hash(state),
        Value::Duration(ns) => ns.hash(state),
        Value::Timestamp(ts) => ts.timestamp_nanos_opt().hash(state),
        Value::Span(span) => span.span_id().hash(state),
        Value::Trace(trace) => trace.trace_id.hash(state),
    }
}

// =============================================================================
// Union Operator
// =============================================================================

/// Phase of union execution
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnionPhase {
    Left,
    Right,
    Done,
}

/// UNION operator - combines results from two inputs
///
/// For UNION ALL: simply concatenates all rows from both inputs
/// For UNION: removes duplicate rows using hash-based deduplication
pub struct UnionOperator {
    left: Box<dyn Operator>,
    right: Box<dyn Operator>,
    /// Whether to keep all rows (UNION ALL) or remove duplicates (UNION)
    all: bool,
    /// Set of seen row hashes (for UNION without ALL)
    seen: HashSet<u64>,
    /// Current phase of execution
    phase: UnionPhase,
    /// Stats
    rows_in: usize,
    rows_out: usize,
    timer: OperatorTimer,
}

impl UnionOperator {
    pub fn new(left: Box<dyn Operator>, right: Box<dyn Operator>, all: bool) -> Self {
        Self {
            left,
            right,
            all,
            seen: HashSet::new(),
            phase: UnionPhase::Left,
            rows_in: 0,
            rows_out: 0,
            timer: OperatorTimer::new(),
        }
    }

    fn filter_duplicates(&mut self, batch: Vec<Row>) -> Vec<Row> {
        if self.all {
            batch
        } else {
            batch
                .into_iter()
                .filter(|row| {
                    let hash = row_hash(row);
                    self.seen.insert(hash)
                })
                .collect()
        }
    }
}

#[async_trait]
impl Operator for UnionOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        loop {
            match self.phase {
                UnionPhase::Left => {
                    match self.left.next_batch().await? {
                        Some(batch) => {
                            self.timer.start();
                            self.rows_in += batch.len();
                            let filtered = self.filter_duplicates(batch);
                            self.rows_out += filtered.len();
                            self.timer.stop();

                            if !filtered.is_empty() {
                                return Ok(Some(filtered));
                            }
                            // Continue to get more from left
                        }
                        None => {
                            // Left exhausted, move to right
                            self.phase = UnionPhase::Right;
                        }
                    }
                }
                UnionPhase::Right => {
                    match self.right.next_batch().await? {
                        Some(batch) => {
                            self.timer.start();
                            self.rows_in += batch.len();
                            let filtered = self.filter_duplicates(batch);
                            self.rows_out += filtered.len();
                            self.timer.stop();

                            if !filtered.is_empty() {
                                return Ok(Some(filtered));
                            }
                            // Continue to get more from right
                        }
                        None => {
                            // Right exhausted, done
                            self.phase = UnionPhase::Done;
                            return Ok(None);
                        }
                    }
                }
                UnionPhase::Done => return Ok(None),
            }
        }
    }

    fn segments_scanned(&self) -> usize {
        self.left.segments_scanned() + self.right.segments_scanned()
    }

    fn segments_skipped(&self) -> usize {
        self.left.segments_skipped() + self.right.segments_skipped()
    }

    fn cancel(&mut self) {
        self.left.cancel();
        self.right.cancel();
    }

    fn is_cancelled(&self) -> bool {
        self.left.is_cancelled() || self.right.is_cancelled()
    }

    fn stats(&self) -> Option<OperatorStats> {
        Some(OperatorStats {
            rows_in: self.rows_in,
            rows_out: self.rows_out,
            elapsed: self.timer.elapsed(),
            details: Some(format!(
                "union{}, unique_hashes: {}",
                if self.all { " all" } else { "" },
                self.seen.len()
            )),
        })
    }

    fn operator_name(&self) -> &'static str {
        "Union"
    }

    fn operator_type(&self) -> &'static str {
        if self.all {
            "UnionAll"
        } else {
            "Union"
        }
    }

    fn children(&self) -> Vec<&dyn Operator> {
        vec![self.left.as_ref(), self.right.as_ref()]
    }
}

// =============================================================================
// Intersect Operator
// =============================================================================

/// INTERSECT operator - returns rows that appear in both inputs
///
/// For INTERSECT ALL: preserves duplicates based on minimum count in both inputs
/// For INTERSECT: removes duplicates from result
pub struct IntersectOperator {
    left: Box<dyn Operator>,
    right: Box<dyn Operator>,
    /// Whether to preserve duplicates (INTERSECT ALL) or not (INTERSECT)
    all: bool,
    /// Hash -> count of occurrences in right input
    right_counts: HashMap<u64, usize>,
    /// Full right rows by hash (for returning)
    right_rows: HashMap<u64, Row>,
    /// Build phase completed
    build_done: bool,
    /// For INTERSECT (not ALL), track what we've already output
    output_seen: HashSet<u64>,
    /// Stats
    rows_in: usize,
    rows_out: usize,
    timer: OperatorTimer,
}

impl IntersectOperator {
    pub fn new(left: Box<dyn Operator>, right: Box<dyn Operator>, all: bool) -> Self {
        Self {
            left,
            right,
            all,
            right_counts: HashMap::new(),
            right_rows: HashMap::new(),
            build_done: false,
            output_seen: HashSet::new(),
            rows_in: 0,
            rows_out: 0,
            timer: OperatorTimer::new(),
        }
    }

    /// Build phase: materialize right input into hash map
    async fn build(&mut self) -> Result<()> {
        if self.build_done {
            return Ok(());
        }

        while let Some(batch) = self.right.next_batch().await? {
            for row in batch {
                let hash = row_hash(&row);
                *self.right_counts.entry(hash).or_insert(0) += 1;
                // Store one representative row per hash
                self.right_rows.entry(hash).or_insert(row);
            }
        }

        self.build_done = true;
        Ok(())
    }
}

#[async_trait]
impl Operator for IntersectOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        // Build phase first
        self.build().await?;

        loop {
            match self.left.next_batch().await? {
                None => return Ok(None),
                Some(batch) => {
                    self.timer.start();
                    self.rows_in += batch.len();

                    let mut output = Vec::new();

                    for row in batch {
                        let hash = row_hash(&row);

                        // Check if this hash exists in right side
                        if let Some(count) = self.right_counts.get_mut(&hash) {
                            if *count > 0 {
                                if self.all {
                                    // For INTERSECT ALL, decrement count and output
                                    *count -= 1;
                                    output.push(row);
                                } else {
                                    // For INTERSECT, only output once per unique hash
                                    if self.output_seen.insert(hash) {
                                        output.push(row);
                                    }
                                }
                            }
                        }
                    }

                    self.rows_out += output.len();
                    self.timer.stop();

                    if !output.is_empty() {
                        return Ok(Some(output));
                    }
                    // Continue to next batch
                }
            }
        }
    }

    fn segments_scanned(&self) -> usize {
        self.left.segments_scanned() + self.right.segments_scanned()
    }

    fn segments_skipped(&self) -> usize {
        self.left.segments_skipped() + self.right.segments_skipped()
    }

    fn cancel(&mut self) {
        self.left.cancel();
        self.right.cancel();
    }

    fn is_cancelled(&self) -> bool {
        self.left.is_cancelled() || self.right.is_cancelled()
    }

    fn stats(&self) -> Option<OperatorStats> {
        Some(OperatorStats {
            rows_in: self.rows_in,
            rows_out: self.rows_out,
            elapsed: self.timer.elapsed(),
            details: Some(format!(
                "intersect{}, right_unique: {}",
                if self.all { " all" } else { "" },
                self.right_counts.len()
            )),
        })
    }

    fn operator_name(&self) -> &'static str {
        "Intersect"
    }

    fn operator_type(&self) -> &'static str {
        if self.all {
            "IntersectAll"
        } else {
            "Intersect"
        }
    }

    fn children(&self) -> Vec<&dyn Operator> {
        vec![self.left.as_ref(), self.right.as_ref()]
    }
}

// =============================================================================
// Except Operator
// =============================================================================

/// EXCEPT operator - returns rows from left that don't appear in right
///
/// For EXCEPT ALL: removes one occurrence from left for each in right
/// For EXCEPT: removes all occurrences of rows that appear in right
pub struct ExceptOperator {
    left: Box<dyn Operator>,
    right: Box<dyn Operator>,
    /// Whether to handle duplicates (EXCEPT ALL) or not (EXCEPT)
    all: bool,
    /// Hash -> count of occurrences in right input (for EXCEPT ALL)
    right_counts: HashMap<u64, usize>,
    /// Set of hashes in right input (for EXCEPT)
    right_set: HashSet<u64>,
    /// Build phase completed
    build_done: bool,
    /// Stats
    rows_in: usize,
    rows_out: usize,
    timer: OperatorTimer,
}

impl ExceptOperator {
    pub fn new(left: Box<dyn Operator>, right: Box<dyn Operator>, all: bool) -> Self {
        Self {
            left,
            right,
            all,
            right_counts: HashMap::new(),
            right_set: HashSet::new(),
            build_done: false,
            rows_in: 0,
            rows_out: 0,
            timer: OperatorTimer::new(),
        }
    }

    /// Build phase: materialize right input
    async fn build(&mut self) -> Result<()> {
        if self.build_done {
            return Ok(());
        }

        while let Some(batch) = self.right.next_batch().await? {
            for row in batch {
                let hash = row_hash(&row);
                if self.all {
                    *self.right_counts.entry(hash).or_insert(0) += 1;
                } else {
                    self.right_set.insert(hash);
                }
            }
        }

        self.build_done = true;
        Ok(())
    }
}

#[async_trait]
impl Operator for ExceptOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        // Build phase first
        self.build().await?;

        loop {
            match self.left.next_batch().await? {
                None => return Ok(None),
                Some(batch) => {
                    self.timer.start();
                    self.rows_in += batch.len();

                    let mut output = Vec::new();

                    for row in batch {
                        let hash = row_hash(&row);

                        if self.all {
                            // For EXCEPT ALL, check if count allows output
                            if let Some(count) = self.right_counts.get_mut(&hash) {
                                if *count > 0 {
                                    // Still have copies in right, don't output
                                    *count -= 1;
                                    continue;
                                }
                            }
                            // Not in right or count exhausted, output
                            output.push(row);
                        } else {
                            // For EXCEPT, exclude if hash exists in right at all
                            if !self.right_set.contains(&hash) {
                                output.push(row);
                            }
                        }
                    }

                    self.rows_out += output.len();
                    self.timer.stop();

                    if !output.is_empty() {
                        return Ok(Some(output));
                    }
                    // Continue to next batch
                }
            }
        }
    }

    fn segments_scanned(&self) -> usize {
        self.left.segments_scanned() + self.right.segments_scanned()
    }

    fn segments_skipped(&self) -> usize {
        self.left.segments_skipped() + self.right.segments_skipped()
    }

    fn cancel(&mut self) {
        self.left.cancel();
        self.right.cancel();
    }

    fn is_cancelled(&self) -> bool {
        self.left.is_cancelled() || self.right.is_cancelled()
    }

    fn stats(&self) -> Option<OperatorStats> {
        Some(OperatorStats {
            rows_in: self.rows_in,
            rows_out: self.rows_out,
            elapsed: self.timer.elapsed(),
            details: Some(format!(
                "except{}, right_unique: {}",
                if self.all { " all" } else { "" },
                if self.all {
                    self.right_counts.len()
                } else {
                    self.right_set.len()
                }
            )),
        })
    }

    fn operator_name(&self) -> &'static str {
        "Except"
    }

    fn operator_type(&self) -> &'static str {
        if self.all {
            "ExceptAll"
        } else {
            "Except"
        }
    }

    fn children(&self) -> Vec<&dyn Operator> {
        vec![self.left.as_ref(), self.right.as_ref()]
    }
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    /// Mock operator that returns predefined batches
    struct MockOperator {
        batches: Arc<Mutex<Vec<Vec<Row>>>>,
    }

    impl MockOperator {
        fn new(batches: Vec<Vec<Row>>) -> Self {
            Self {
                batches: Arc::new(Mutex::new(batches)),
            }
        }

        fn from_rows(rows: Vec<Row>) -> Self {
            Self::new(vec![rows])
        }
    }

    #[async_trait]
    impl Operator for MockOperator {
        async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
            let mut batches = self.batches.lock().await;
            if batches.is_empty() {
                Ok(None)
            } else {
                Ok(Some(batches.remove(0)))
            }
        }
    }

    fn make_row(id: i64, name: &str) -> Row {
        let mut row = Row::new();
        row.insert(Cow::Borrowed("id"), Value::Int(id));
        row.insert(Cow::Borrowed("name"), Value::String(name.to_string()));
        row
    }

    #[tokio::test]
    async fn test_union_all() {
        let left = MockOperator::from_rows(vec![make_row(1, "a"), make_row(2, "b")]);
        let right = MockOperator::from_rows(vec![make_row(2, "b"), make_row(3, "c")]);

        let mut op = UnionOperator::new(Box::new(left), Box::new(right), true);

        let mut all_rows = Vec::new();
        while let Some(batch) = op.next_batch().await.unwrap() {
            all_rows.extend(batch);
        }

        // UNION ALL keeps all 4 rows
        assert_eq!(all_rows.len(), 4);
    }

    #[tokio::test]
    async fn test_union_distinct() {
        let left = MockOperator::from_rows(vec![make_row(1, "a"), make_row(2, "b")]);
        let right = MockOperator::from_rows(vec![make_row(2, "b"), make_row(3, "c")]);

        let mut op = UnionOperator::new(Box::new(left), Box::new(right), false);

        let mut all_rows = Vec::new();
        while let Some(batch) = op.next_batch().await.unwrap() {
            all_rows.extend(batch);
        }

        // UNION removes duplicate (2, "b")
        assert_eq!(all_rows.len(), 3);
    }

    #[tokio::test]
    async fn test_intersect() {
        let left =
            MockOperator::from_rows(vec![make_row(1, "a"), make_row(2, "b"), make_row(3, "c")]);
        let right =
            MockOperator::from_rows(vec![make_row(2, "b"), make_row(3, "c"), make_row(4, "d")]);

        let mut op = IntersectOperator::new(Box::new(left), Box::new(right), false);

        let mut all_rows = Vec::new();
        while let Some(batch) = op.next_batch().await.unwrap() {
            all_rows.extend(batch);
        }

        // INTERSECT returns (2, "b") and (3, "c")
        assert_eq!(all_rows.len(), 2);
    }

    #[tokio::test]
    async fn test_except() {
        let left =
            MockOperator::from_rows(vec![make_row(1, "a"), make_row(2, "b"), make_row(3, "c")]);
        let right = MockOperator::from_rows(vec![make_row(2, "b")]);

        let mut op = ExceptOperator::new(Box::new(left), Box::new(right), false);

        let mut all_rows = Vec::new();
        while let Some(batch) = op.next_batch().await.unwrap() {
            all_rows.extend(batch);
        }

        // EXCEPT removes (2, "b"), keeps (1, "a") and (3, "c")
        assert_eq!(all_rows.len(), 2);
    }

    #[tokio::test]
    async fn test_except_all() {
        // Left has two (2, "b"), right has one (2, "b")
        let left = MockOperator::from_rows(vec![
            make_row(1, "a"),
            make_row(2, "b"),
            make_row(2, "b"),
            make_row(3, "c"),
        ]);
        let right = MockOperator::from_rows(vec![make_row(2, "b")]);

        let mut op = ExceptOperator::new(Box::new(left), Box::new(right), true);

        let mut all_rows = Vec::new();
        while let Some(batch) = op.next_batch().await.unwrap() {
            all_rows.extend(batch);
        }

        // EXCEPT ALL removes one (2, "b"), keeps (1, "a"), (2, "b"), (3, "c")
        assert_eq!(all_rows.len(), 3);
    }
}
