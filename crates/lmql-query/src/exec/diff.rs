//! Diff query execution
//!
//! Executes diff queries that compare two sub-queries and compute deltas.

use std::collections::HashMap;
use std::sync::Arc;

use crate::ast::DiffQuery;
use crate::exec::context::ExecutionContext;
use crate::exec::{QueryExecutor, QueryResult, Row, Value};
use lmql_core::Result;

/// Executor for diff queries
pub struct DiffExecutor {
    ctx: Arc<ExecutionContext>,
}

impl DiffExecutor {
    pub fn new(ctx: Arc<ExecutionContext>) -> Self {
        Self { ctx }
    }

    /// Execute a diff query
    ///
    /// Steps:
    /// 1. Execute baseline query
    /// 2. Execute comparison query
    /// 3. Join results on matching columns
    /// 4. Compute delta columns for numeric values
    /// 5. Apply post-diff pipeline stages
    pub async fn execute(&self, diff: &DiffQuery) -> Result<QueryResult> {
        // Execute both sub-queries
        let executor = QueryExecutor::new(self.ctx.clone());

        let baseline_result = executor.execute_query(&diff.baseline).await?;
        let comparison_result = executor.execute_query(&diff.comparison).await?;

        // Find the join keys (non-aggregate columns)
        let join_keys = self.find_join_keys(&baseline_result.rows, &comparison_result.rows);

        // Join the results
        let joined_rows =
            self.join_results(&baseline_result.rows, &comparison_result.rows, &join_keys);

        // Apply post-diff pipeline stages
        let final_rows = if diff.stages.is_empty() {
            joined_rows
        } else {
            // Execute post-diff stages on the joined results
            executor
                .execute_stages_on_rows(joined_rows, &diff.stages)
                .await?
        };

        Ok(QueryResult {
            rows: final_rows,
            stats: baseline_result.stats, // TODO: Combine stats from both queries
        })
    }

    /// Find columns that should be used as join keys
    /// (columns that appear in both result sets and are likely group-by keys)
    fn find_join_keys(&self, baseline: &[Row], comparison: &[Row]) -> Vec<String> {
        if baseline.is_empty() || comparison.is_empty() {
            return Vec::new();
        }

        let baseline_cols: std::collections::HashSet<_> = baseline[0].keys().cloned().collect();
        let comparison_cols: std::collections::HashSet<_> = comparison[0].keys().cloned().collect();

        // Find common columns that are likely group-by keys (non-numeric)
        let mut join_keys = Vec::new();
        for col in baseline_cols.intersection(&comparison_cols) {
            // Check if the column appears to be a group key (string/categorical)
            if let Some(Value::String(_)) = baseline[0].get(col.as_ref()) {
                join_keys.push(col.to_string());
            }
        }

        join_keys
    }

    /// Create a string key from join column values (for HashMap lookup)
    fn make_key(&self, row: &Row, join_keys: &[String]) -> String {
        join_keys
            .iter()
            .map(|k| {
                row.get(k.as_str())
                    .map(|v| format!("{}", v))
                    .unwrap_or_else(|| "NULL".to_string())
            })
            .collect::<Vec<_>>()
            .join("||")
    }

    /// Join baseline and comparison results, computing delta columns
    fn join_results(&self, baseline: &[Row], comparison: &[Row], join_keys: &[String]) -> Vec<Row> {
        // Build a lookup from join key values to comparison rows (using string keys)
        let mut comparison_map: HashMap<String, &Row> = HashMap::new();
        for row in comparison {
            let key = self.make_key(row, join_keys);
            comparison_map.insert(key, row);
        }

        // Track which comparison keys we've processed
        let mut processed_keys: std::collections::HashSet<String> =
            std::collections::HashSet::new();

        // Join baseline with comparison and compute deltas
        let mut result = Vec::new();
        for baseline_row in baseline {
            let key = self.make_key(baseline_row, join_keys);
            processed_keys.insert(key.clone());

            let comparison_row = comparison_map.get(&key);

            // Create output row with columns from both sides and delta columns
            let mut output_row = Row::new();

            // Add join key columns
            for k in join_keys {
                if let Some(v) = baseline_row.get(k.as_str()) {
                    output_row.insert(k.clone().into(), v.clone());
                }
            }

            // Add columns from baseline (with _baseline suffix for numeric)
            // and compute deltas for numeric columns
            for (col, baseline_val) in baseline_row.iter() {
                if join_keys.contains(&col.to_string()) {
                    continue; // Already added
                }

                let col_str = col.to_string();

                // Add baseline value
                output_row.insert(format!("{}_baseline", col_str).into(), baseline_val.clone());

                // Get comparison value if available
                let comp_val = comparison_row
                    .and_then(|r: &&Row| r.get(col.as_ref()))
                    .cloned()
                    .unwrap_or(Value::Null);

                // Add comparison value
                output_row.insert(format!("{}_comparison", col_str).into(), comp_val.clone());

                // Compute delta for numeric values
                if let (Value::Int(b), Value::Int(c)) = (baseline_val, &comp_val) {
                    let delta = c - b;
                    let delta_pct = if *b != 0 {
                        (delta as f64 / *b as f64) * 100.0
                    } else if *c != 0 {
                        100.0 // From 0 to something is 100% increase
                    } else {
                        0.0 // Both 0
                    };

                    output_row.insert(format!("{}_delta", col_str).into(), Value::Int(delta));
                    output_row.insert(
                        format!("{}_delta_pct", col_str).into(),
                        Value::Float(delta_pct),
                    );
                } else if let (Value::Float(b), Value::Float(c)) = (baseline_val, &comp_val) {
                    let delta = c - b;
                    let delta_pct = if b.abs() > f64::EPSILON {
                        (delta / b) * 100.0
                    } else if c.abs() > f64::EPSILON {
                        100.0
                    } else {
                        0.0
                    };

                    output_row.insert(format!("{}_delta", col_str).into(), Value::Float(delta));
                    output_row.insert(
                        format!("{}_delta_pct", col_str).into(),
                        Value::Float(delta_pct),
                    );
                }
            }

            result.push(output_row);
        }

        // Also add rows from comparison that don't exist in baseline (new items)
        for comp_row in comparison {
            let key = self.make_key(comp_row, join_keys);

            if !processed_keys.contains(&key) {
                // This is a new row in comparison, not in baseline
                let mut output_row = Row::new();

                for k in join_keys {
                    if let Some(v) = comp_row.get(k.as_str()) {
                        output_row.insert(k.clone().into(), v.clone());
                    }
                }

                for (col, comp_val) in comp_row.iter() {
                    if join_keys.contains(&col.to_string()) {
                        continue;
                    }

                    let col_str = col.to_string();
                    output_row.insert(format!("{}_baseline", col_str).into(), Value::Null);
                    output_row.insert(format!("{}_comparison", col_str).into(), comp_val.clone());

                    // Delta is undefined for new items, but we can still show values
                    if let Value::Int(c) = comp_val {
                        output_row.insert(format!("{}_delta", col_str).into(), Value::Int(*c));
                        output_row
                            .insert(format!("{}_delta_pct", col_str).into(), Value::Float(100.0));
                    // New is +100%
                    } else if let Value::Float(c) = comp_val {
                        output_row.insert(format!("{}_delta", col_str).into(), Value::Float(*c));
                        output_row
                            .insert(format!("{}_delta_pct", col_str).into(), Value::Float(100.0));
                    }
                }

                result.push(output_row);
            }
        }

        result
    }
}
