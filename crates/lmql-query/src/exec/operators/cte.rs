//! Common Table Expression (CTE) operators
//!
//! CTEs allow naming subqueries for reuse within a query:
//! ```sql
//! WITH error_traces AS (
//!     SELECT trace_id FROM spans WHERE status = 'error'
//! )
//! SELECT * FROM spans WHERE trace_id IN (SELECT trace_id FROM error_traces)
//! ```

use async_trait::async_trait;
use lmql_core::Result;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

use super::{Operator, OperatorStats, OperatorTimer};
use crate::exec::Row;

/// Shared context containing materialized CTE results
#[derive(Debug, Default)]
pub struct CTEContext {
    /// Materialized CTE results keyed by CTE name
    materialized: HashMap<String, Arc<Vec<Row>>>,
}

impl CTEContext {
    pub fn new() -> Self {
        Self {
            materialized: HashMap::new(),
        }
    }

    /// Store materialized CTE results
    pub fn store(&mut self, name: String, rows: Vec<Row>) {
        self.materialized.insert(name, Arc::new(rows));
    }

    /// Get materialized CTE results
    pub fn get(&self, name: &str) -> Option<Arc<Vec<Row>>> {
        self.materialized.get(name).cloned()
    }

    /// Check if a CTE has been materialized
    pub fn contains(&self, name: &str) -> bool {
        self.materialized.contains_key(name)
    }
}

/// Operator that scans from a materialized CTE
pub struct CTEScanOperator {
    /// Name of the CTE to read from
    name: String,
    /// Shared CTE context
    cte_context: Arc<RwLock<CTEContext>>,
    /// Current read position in the CTE data
    position: usize,
    /// Batch size for reading
    batch_size: usize,
    /// Cached CTE data (loaded on first read)
    cached_data: Option<Arc<Vec<Row>>>,
    /// Statistics
    rows_out: usize,
    timer: OperatorTimer,
}

impl CTEScanOperator {
    pub fn new(name: String, cte_context: Arc<RwLock<CTEContext>>) -> Self {
        Self {
            name,
            cte_context,
            position: 0,
            batch_size: 1000,
            cached_data: None,
            rows_out: 0,
            timer: OperatorTimer::new(),
        }
    }
}

#[async_trait]
impl Operator for CTEScanOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        self.timer.start();

        // Load the CTE data on first access
        if self.cached_data.is_none() {
            let ctx = self.cte_context.read().await;
            self.cached_data = ctx.get(&self.name);
        }

        let result = match &self.cached_data {
            Some(data) => {
                if self.position >= data.len() {
                    None
                } else {
                    let end = (self.position + self.batch_size).min(data.len());
                    let batch: Vec<Row> = data[self.position..end].to_vec();
                    self.position = end;
                    self.rows_out += batch.len();
                    Some(batch)
                }
            }
            None => {
                // CTE not found - return empty
                None
            }
        };

        self.timer.stop();
        Ok(result)
    }

    fn stats(&self) -> Option<OperatorStats> {
        Some(OperatorStats {
            rows_in: 0,
            rows_out: self.rows_out,
            elapsed: self.timer.elapsed(),
            details: Some(format!("CTE: {}", self.name)),
        })
    }

    fn operator_name(&self) -> &'static str {
        "CTEScan"
    }

    fn operator_type(&self) -> &'static str {
        "scan"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::Value;
    use std::borrow::Cow;

    fn make_row(pairs: Vec<(&'static str, Value)>) -> Row {
        pairs
            .into_iter()
            .map(|(k, v)| (Cow::Borrowed(k), v))
            .collect()
    }

    #[tokio::test]
    async fn test_cte_scan_reads_materialized_data() {
        // Create and populate a CTE context
        let ctx = Arc::new(RwLock::new(CTEContext::new()));

        let rows = vec![
            make_row(vec![
                ("id", Value::Int(1)),
                ("name", Value::String("a".into())),
            ]),
            make_row(vec![
                ("id", Value::Int(2)),
                ("name", Value::String("b".into())),
            ]),
            make_row(vec![
                ("id", Value::Int(3)),
                ("name", Value::String("c".into())),
            ]),
        ];

        {
            let mut ctx_write = ctx.write().await;
            ctx_write.store("test_cte".to_string(), rows);
        }

        // Create CTEScanOperator
        let mut op = CTEScanOperator::new("test_cte".to_string(), ctx.clone());

        // Read the data
        let batch = op.next_batch().await.unwrap();
        assert!(batch.is_some());
        let batch = batch.unwrap();
        assert_eq!(batch.len(), 3);

        // Verify first row
        assert_eq!(batch[0].get("id"), Some(&Value::Int(1)));
        assert_eq!(batch[0].get("name"), Some(&Value::String("a".into())));

        // Next batch should be empty
        let batch2 = op.next_batch().await.unwrap();
        assert!(batch2.is_none());
    }

    #[tokio::test]
    async fn test_cte_scan_missing_cte() {
        let ctx = Arc::new(RwLock::new(CTEContext::new()));

        let mut op = CTEScanOperator::new("nonexistent".to_string(), ctx);

        // Should return None for missing CTE
        let batch = op.next_batch().await.unwrap();
        assert!(batch.is_none());
    }

    #[tokio::test]
    async fn test_cte_scan_batching() {
        let ctx = Arc::new(RwLock::new(CTEContext::new()));

        // Create many rows
        let rows: Vec<Row> = (0..2500)
            .map(|i| make_row(vec![("id", Value::Int(i))]))
            .collect();

        {
            let mut ctx_write = ctx.write().await;
            ctx_write.store("big_cte".to_string(), rows);
        }

        let mut op = CTEScanOperator::new("big_cte".to_string(), ctx);

        // First batch: 1000 rows
        let batch1 = op.next_batch().await.unwrap().unwrap();
        assert_eq!(batch1.len(), 1000);

        // Second batch: 1000 rows
        let batch2 = op.next_batch().await.unwrap().unwrap();
        assert_eq!(batch2.len(), 1000);

        // Third batch: 500 rows
        let batch3 = op.next_batch().await.unwrap().unwrap();
        assert_eq!(batch3.len(), 500);

        // Fourth call: None
        let batch4 = op.next_batch().await.unwrap();
        assert!(batch4.is_none());
    }
}
