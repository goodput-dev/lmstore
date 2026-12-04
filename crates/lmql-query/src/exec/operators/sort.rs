//! Sort operator

use async_trait::async_trait;
use lmql_core::{Result, Span};

use crate::ast::{SortKey, SortOrder};
use crate::exec::eval::Evaluator;
use crate::exec::operators::Operator;
use crate::exec::{Row, Value};

/// Row with pre-computed sort keys to avoid re-evaluation during comparison
struct SortableRow {
    row: Row,
    /// Pre-computed sort key values (one per SortKey)
    sort_keys: Vec<Value>,
}

/// Operator that sorts rows by keys
///
/// This is a blocking operator that must read all input before producing output.
pub struct SortOperator {
    input: Box<dyn Operator>,
    keys: Vec<SortKey>,
    /// Buffered and sorted rows
    sorted: Option<Vec<Row>>,
    /// Position in sorted output
    position: usize,
    /// Batch size for output
    batch_size: usize,
}

impl SortOperator {
    pub fn new(input: Box<dyn Operator>, keys: Vec<SortKey>) -> Self {
        Self {
            input,
            keys,
            sorted: None,
            position: 0,
            batch_size: 1000,
        }
    }

    fn get_span_from_row(row: &Row) -> Option<Span> {
        if let Some(Value::Span(span)) = row.get("_span") {
            Some((**span).clone())
        } else {
            None
        }
    }

    /// Pre-compute sort keys for a row (called once per row)
    fn precompute_sort_keys(&self, row: &Row) -> Vec<Value> {
        let span = Self::get_span_from_row(row);
        self.keys
            .iter()
            .map(|key| {
                span.as_ref()
                    .map(|s| Evaluator::evaluate(&key.expr, s))
                    .unwrap_or(Value::Null)
            })
            .collect()
    }

    /// Compare two sortable rows using pre-computed keys (fast path)
    fn compare_sortable(&self, a: &SortableRow, b: &SortableRow) -> std::cmp::Ordering {
        for (i, key) in self.keys.iter().enumerate() {
            let ord = Self::compare_values(&a.sort_keys[i], &b.sort_keys[i]);
            if ord != std::cmp::Ordering::Equal {
                return match key.order {
                    SortOrder::Ascending => ord,
                    SortOrder::Descending => ord.reverse(),
                };
            }
        }
        std::cmp::Ordering::Equal
    }

    fn compare_values(a: &Value, b: &Value) -> std::cmp::Ordering {
        match (a, b) {
            (Value::Null, Value::Null) => std::cmp::Ordering::Equal,
            (Value::Null, _) => std::cmp::Ordering::Less,
            (_, Value::Null) => std::cmp::Ordering::Greater,
            (Value::Int(a), Value::Int(b)) => a.cmp(b),
            (Value::Float(a), Value::Float(b)) => {
                a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
            }
            (Value::String(a), Value::String(b)) => a.cmp(b),
            (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
            (Value::Duration(a), Value::Duration(b)) => a.cmp(b),
            (Value::Timestamp(a), Value::Timestamp(b)) => a.cmp(b),
            _ => std::cmp::Ordering::Equal,
        }
    }

    async fn load_and_sort(&mut self) -> Result<()> {
        // Read all input
        let mut all_rows = Vec::new();
        while let Some(batch) = self.input.next_batch().await? {
            all_rows.extend(batch);
        }

        // Pre-compute sort keys for each row (O(N) evaluations instead of O(N log N))
        let mut sortable: Vec<SortableRow> = all_rows
            .into_iter()
            .map(|row| {
                let sort_keys = self.precompute_sort_keys(&row);
                SortableRow { row, sort_keys }
            })
            .collect();

        // Sort using pre-computed keys (no expression evaluation during sort)
        sortable.sort_by(|a, b| self.compare_sortable(a, b));

        // Extract sorted rows
        self.sorted = Some(sortable.into_iter().map(|s| s.row).collect());
        Ok(())
    }
}

#[async_trait]
impl Operator for SortOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        // Load and sort on first call
        if self.sorted.is_none() {
            self.load_and_sort().await?;
        }

        let sorted = self.sorted.as_ref().unwrap();

        if self.position >= sorted.len() {
            return Ok(None);
        }

        let end = (self.position + self.batch_size).min(sorted.len());
        let batch: Vec<Row> = sorted[self.position..end].to_vec();
        self.position = end;

        Ok(Some(batch))
    }

    fn segments_scanned(&self) -> usize {
        self.input.segments_scanned()
    }

    fn segments_skipped(&self) -> usize {
        self.input.segments_skipped()
    }

    fn children(&self) -> Vec<&dyn Operator> {
        vec![self.input.as_ref()]
    }
}
