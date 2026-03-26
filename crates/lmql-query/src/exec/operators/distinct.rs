//! Distinct operator

use async_trait::async_trait;
use lmql_core::Result;
use std::borrow::Cow;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};

use crate::exec::operators::Operator;
use crate::exec::{Row, Value};

/// Operator that removes duplicate rows
pub struct DistinctOperator {
    input: Box<dyn Operator>,
    /// Set of seen row hashes
    seen: HashSet<u64>,
}

impl DistinctOperator {
    pub fn new(input: Box<dyn Operator>) -> Self {
        Self {
            input,
            seen: HashSet::new(),
        }
    }

    /// Compute hash of a row by directly hashing values (no string allocation)
    fn row_hash(row: &Row) -> u64 {
        use std::collections::hash_map::DefaultHasher;

        let mut hasher = DefaultHasher::new();

        // Sort keys for stable ordering
        let mut keys: Vec<&Cow<'static, str>> = row.keys().collect();
        keys.sort();

        for key in keys {
            // Hash the key
            key.as_ref().hash(&mut hasher);

            // Hash the value directly
            if let Some(value) = row.get(key) {
                Self::hash_value(value, &mut hasher);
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
}

#[async_trait]
impl Operator for DistinctOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        loop {
            match self.input.next_batch().await? {
                None => return Ok(None),
                Some(batch) => {
                    let unique: Vec<Row> = batch
                        .into_iter()
                        .filter(|row| {
                            let hash = Self::row_hash(row);
                            self.seen.insert(hash)
                        })
                        .collect();

                    if !unique.is_empty() {
                        return Ok(Some(unique));
                    }
                    // If all rows were duplicates, continue to next batch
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

    fn children(&self) -> Vec<&dyn Operator> {
        vec![self.input.as_ref()]
    }
}
