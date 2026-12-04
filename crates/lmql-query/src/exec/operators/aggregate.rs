//! Hash aggregate operator

use async_trait::async_trait;
use lmql_core::{Result, Span};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use tdigest::TDigest;

use crate::ast::{AggregateExpr, AggregateKind, Expr};
use crate::exec::eval::Evaluator;
use crate::exec::operators::Operator;
use crate::exec::{Row, Value};

/// Partial aggregate state for incremental aggregation
#[derive(Clone, Debug, Default)]
struct PartialAggregate {
    count: i64,
    sum: Option<f64>,
    min: Option<Value>,
    max: Option<Value>,
    /// For count distinct - set of seen values (as strings for hashing)
    distinct_values: Option<HashSet<String>>,
    /// For percentile calculations - streaming T-Digest with O(1) memory
    percentile_digest: Option<TDigest>,
}

impl PartialAggregate {
    fn new() -> Self {
        Self::default()
    }

    /// Update partial aggregate with a new value
    fn update(&mut self, kind: AggregateKind, value: &Value) {
        match kind {
            AggregateKind::Count => {
                // count() counts all rows, count(field) counts non-null
                if !value.is_null() {
                    self.count += 1;
                }
            }
            AggregateKind::CountDistinct => {
                if !value.is_null() {
                    let distinct = self.distinct_values.get_or_insert_with(HashSet::new);
                    distinct.insert(value.to_string());
                }
            }
            AggregateKind::Sum | AggregateKind::Avg => {
                if let Some(n) = value_to_f64(value) {
                    self.count += 1;
                    *self.sum.get_or_insert(0.0) += n;
                }
            }
            AggregateKind::Min => {
                if !value.is_null() {
                    if self.min.is_none()
                        || compare_values(value, self.min.as_ref().unwrap())
                            == std::cmp::Ordering::Less
                    {
                        self.min = Some(value.clone());
                    }
                }
            }
            AggregateKind::Max => {
                if !value.is_null() {
                    if self.max.is_none()
                        || compare_values(value, self.max.as_ref().unwrap())
                            == std::cmp::Ordering::Greater
                    {
                        self.max = Some(value.clone());
                    }
                }
            }
            AggregateKind::P50 | AggregateKind::P90 | AggregateKind::P95 | AggregateKind::P99 => {
                if let Some(n) = value_to_f64(value) {
                    // Use streaming T-Digest algorithm for O(1) memory percentile estimation
                    let digest = self
                        .percentile_digest
                        .get_or_insert_with(|| TDigest::new_with_size(100));
                    // Merge single value into the digest
                    *digest = digest.merge_unsorted(vec![n]);
                }
            }
        }
    }

    /// Finalize the partial aggregate to a final value
    fn finalize(&mut self, kind: AggregateKind) -> Value {
        match kind {
            AggregateKind::Count => Value::Int(self.count),
            AggregateKind::CountDistinct => {
                Value::Int(self.distinct_values.as_ref().map(|s| s.len()).unwrap_or(0) as i64)
            }
            AggregateKind::Sum => self.sum.map(Value::Float).unwrap_or(Value::Null),
            AggregateKind::Avg => {
                if self.count > 0 {
                    self.sum
                        .map(|s| Value::Float(s / self.count as f64))
                        .unwrap_or(Value::Null)
                } else {
                    Value::Null
                }
            }
            AggregateKind::Min => self.min.clone().unwrap_or(Value::Null),
            AggregateKind::Max => self.max.clone().unwrap_or(Value::Null),
            AggregateKind::P50 => self
                .percentile_digest
                .as_ref()
                .map(|d| Value::Float(d.estimate_quantile(0.50)))
                .unwrap_or(Value::Null),
            AggregateKind::P90 => self
                .percentile_digest
                .as_ref()
                .map(|d| Value::Float(d.estimate_quantile(0.90)))
                .unwrap_or(Value::Null),
            AggregateKind::P95 => self
                .percentile_digest
                .as_ref()
                .map(|d| Value::Float(d.estimate_quantile(0.95)))
                .unwrap_or(Value::Null),
            AggregateKind::P99 => self
                .percentile_digest
                .as_ref()
                .map(|d| Value::Float(d.estimate_quantile(0.99)))
                .unwrap_or(Value::Null),
        }
    }
}

/// Group key for hash aggregation (using string representation for hashing)
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct GroupKey(Vec<String>);

impl GroupKey {
    fn from_values(values: &[Value]) -> Self {
        Self(values.iter().map(|v| v.to_string()).collect())
    }

    fn to_values(&self) -> Vec<Value> {
        self.0.iter().map(|s| Value::String(s.clone())).collect()
    }

    /// Global group key (for aggregations without GROUP BY)
    fn global() -> Self {
        Self(vec!["__global__".to_string()])
    }
}

/// Hash aggregate operator
pub struct HashAggregateOperator {
    input: Box<dyn Operator>,
    group_by: Vec<Expr>,
    aggregates: Vec<(String, AggregateExpr)>,
    /// State: group_key -> partial aggregates (one per aggregate function)
    groups: HashMap<GroupKey, Vec<PartialAggregate>>,
    /// Whether we've consumed all input
    input_exhausted: bool,
    /// Output iterator state
    output_iter: Option<std::vec::IntoIter<Row>>,
}

impl HashAggregateOperator {
    pub fn new(
        input: Box<dyn Operator>,
        group_by: Vec<Expr>,
        aggregates: Vec<(String, AggregateExpr)>,
    ) -> Self {
        Self {
            input,
            group_by,
            aggregates,
            groups: HashMap::new(),
            input_exhausted: false,
            output_iter: None,
        }
    }

    fn get_span_from_row(row: &Row) -> Option<Span> {
        if let Some(Value::Span(span)) = row.get("_span") {
            Some((**span).clone())
        } else {
            None
        }
    }

    fn compute_group_key(&self, span: &Span) -> GroupKey {
        if self.group_by.is_empty() {
            GroupKey::global()
        } else {
            let values: Vec<Value> = self
                .group_by
                .iter()
                .map(|expr| Evaluator::evaluate(expr, span))
                .collect();
            GroupKey::from_values(&values)
        }
    }

    fn process_row(&mut self, row: &Row) {
        let span = match Self::get_span_from_row(row) {
            Some(s) => s,
            None => return,
        };

        let key = self.compute_group_key(&span);

        let partials = self.groups.entry(key).or_insert_with(|| {
            self.aggregates
                .iter()
                .map(|_| PartialAggregate::new())
                .collect()
        });

        for (i, (_, agg_expr)) in self.aggregates.iter().enumerate() {
            let value = if let Some(arg) = &agg_expr.arg {
                Evaluator::evaluate(arg, &span)
            } else {
                // count(*) or count() - use non-null value to increment counter
                Value::Int(1)
            };

            partials[i].update(agg_expr.kind, &value);
        }
    }

    fn build_output(&mut self) -> Vec<Row> {
        let mut rows = Vec::new();

        for (key, partials) in &mut self.groups {
            let mut row = Row::new();

            // Add group by values
            if !self.group_by.is_empty() {
                let key_values = key.to_values();
                for (i, expr) in self.group_by.iter().enumerate() {
                    let col_name = match expr {
                        Expr::FieldRef(field) => field.to_string(),
                        _ => format!("group_{}", i),
                    };
                    row.insert(
                        Cow::Owned(col_name),
                        key_values.get(i).cloned().unwrap_or(Value::Null),
                    );
                }
            }

            // Add aggregate columns
            for (i, (alias, agg_expr)) in self.aggregates.iter().enumerate() {
                let value = partials[i].finalize(agg_expr.kind);
                row.insert(Cow::Owned(alias.clone()), value);
            }

            rows.push(row);
        }

        rows
    }
}

#[async_trait]
impl Operator for HashAggregateOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        // If we have output to return, return it
        if let Some(iter) = &mut self.output_iter {
            let batch: Vec<Row> = iter.by_ref().take(1000).collect();
            if batch.is_empty() {
                return Ok(None);
            }
            return Ok(Some(batch));
        }

        // Consume all input first (aggregation is a blocking operation)
        if !self.input_exhausted {
            while let Some(batch) = self.input.next_batch().await? {
                for row in batch {
                    self.process_row(&row);
                }
            }
            self.input_exhausted = true;

            // Handle case where there's no input at all but we need a global aggregate
            if self.groups.is_empty() && self.group_by.is_empty() {
                // For global aggregation with no input, return zero counts
                let key = GroupKey::global();
                let partials: Vec<PartialAggregate> = self
                    .aggregates
                    .iter()
                    .map(|_| PartialAggregate::new())
                    .collect();
                self.groups.insert(key, partials);
            }

            // Build output
            let output = self.build_output();
            self.output_iter = Some(output.into_iter());

            // Return first batch
            return self.next_batch().await;
        }

        Ok(None)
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

// Helper functions

fn value_to_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Int(n) => Some(*n as f64),
        Value::Float(n) => Some(*n),
        Value::Duration(n) => Some(*n as f64),
        _ => None,
    }
}

pub fn compare_values(a: &Value, b: &Value) -> std::cmp::Ordering {
    match (a, b) {
        (Value::Int(a), Value::Int(b)) => a.cmp(b),
        (Value::Float(a), Value::Float(b)) => a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal),
        (Value::String(a), Value::String(b)) => a.cmp(b),
        (Value::Duration(a), Value::Duration(b)) => a.cmp(b),
        (Value::Timestamp(a), Value::Timestamp(b)) => a.cmp(b),
        // Cross-type comparisons: try to coerce to float
        (Value::Int(a), Value::Float(b)) => (*a as f64)
            .partial_cmp(b)
            .unwrap_or(std::cmp::Ordering::Equal),
        (Value::Float(a), Value::Int(b)) => a
            .partial_cmp(&(*b as f64))
            .unwrap_or(std::cmp::Ordering::Equal),
        _ => std::cmp::Ordering::Equal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_partial_aggregate_count() {
        let mut partial = PartialAggregate::new();
        partial.update(AggregateKind::Count, &Value::Int(1));
        partial.update(AggregateKind::Count, &Value::Int(2));
        partial.update(AggregateKind::Count, &Value::Int(3));

        assert_eq!(partial.finalize(AggregateKind::Count), Value::Int(3));
    }

    #[test]
    fn test_partial_aggregate_count_ignores_null() {
        let mut partial = PartialAggregate::new();
        partial.update(AggregateKind::Count, &Value::Int(1));
        partial.update(AggregateKind::Count, &Value::Null);
        partial.update(AggregateKind::Count, &Value::Int(3));

        assert_eq!(partial.finalize(AggregateKind::Count), Value::Int(2));
    }

    #[test]
    fn test_partial_aggregate_sum() {
        let mut partial = PartialAggregate::new();
        partial.update(AggregateKind::Sum, &Value::Int(10));
        partial.update(AggregateKind::Sum, &Value::Int(20));
        partial.update(AggregateKind::Sum, &Value::Float(5.5));

        if let Value::Float(sum) = partial.finalize(AggregateKind::Sum) {
            assert!((sum - 35.5).abs() < 0.001);
        } else {
            panic!("expected float");
        }
    }

    #[test]
    fn test_partial_aggregate_avg() {
        let mut partial = PartialAggregate::new();
        partial.update(AggregateKind::Avg, &Value::Int(10));
        partial.update(AggregateKind::Avg, &Value::Int(20));
        partial.update(AggregateKind::Avg, &Value::Int(30));

        if let Value::Float(avg) = partial.finalize(AggregateKind::Avg) {
            assert!((avg - 20.0).abs() < 0.001);
        } else {
            panic!("expected float");
        }
    }

    #[test]
    fn test_partial_aggregate_min_max() {
        let mut partial_min = PartialAggregate::new();
        partial_min.update(AggregateKind::Min, &Value::Int(50));
        partial_min.update(AggregateKind::Min, &Value::Int(10));
        partial_min.update(AggregateKind::Min, &Value::Int(30));

        assert_eq!(partial_min.finalize(AggregateKind::Min), Value::Int(10));

        let mut partial_max = PartialAggregate::new();
        partial_max.update(AggregateKind::Max, &Value::Int(50));
        partial_max.update(AggregateKind::Max, &Value::Int(10));
        partial_max.update(AggregateKind::Max, &Value::Int(30));

        assert_eq!(partial_max.finalize(AggregateKind::Max), Value::Int(50));
    }

    #[test]
    fn test_partial_aggregate_count_distinct() {
        let mut partial = PartialAggregate::new();
        partial.update(AggregateKind::CountDistinct, &Value::String("a".into()));
        partial.update(AggregateKind::CountDistinct, &Value::String("b".into()));
        partial.update(AggregateKind::CountDistinct, &Value::String("a".into()));
        partial.update(AggregateKind::CountDistinct, &Value::String("c".into()));

        assert_eq!(
            partial.finalize(AggregateKind::CountDistinct),
            Value::Int(3)
        );
    }

    #[test]
    fn test_group_key() {
        let key1 = GroupKey::from_values(&[Value::String("svc-a".into()), Value::Int(200)]);
        let key2 = GroupKey::from_values(&[Value::String("svc-a".into()), Value::Int(200)]);
        let key3 = GroupKey::from_values(&[Value::String("svc-b".into()), Value::Int(200)]);

        assert_eq!(key1, key2);
        assert_ne!(key1, key3);
    }

    #[test]
    fn test_partial_aggregate_p50() {
        let mut partial = PartialAggregate::new();
        // Values: 1, 2, 3, 4, 5 - median is 3
        partial.update(AggregateKind::P50, &Value::Int(1));
        partial.update(AggregateKind::P50, &Value::Int(2));
        partial.update(AggregateKind::P50, &Value::Int(3));
        partial.update(AggregateKind::P50, &Value::Int(4));
        partial.update(AggregateKind::P50, &Value::Int(5));

        if let Value::Float(p50) = partial.finalize(AggregateKind::P50) {
            assert!((p50 - 3.0).abs() < 0.001, "p50 was {}", p50);
        } else {
            panic!("expected float");
        }
    }

    #[test]
    fn test_partial_aggregate_p95() {
        let mut partial = PartialAggregate::new();
        // 100 values from 1 to 100
        for i in 1..=100 {
            partial.update(AggregateKind::P95, &Value::Int(i));
        }

        if let Value::Float(p95) = partial.finalize(AggregateKind::P95) {
            // p95 of 1-100 should be around 95.05
            assert!(p95 > 94.0 && p95 < 96.0, "p95 was {}", p95);
        } else {
            panic!("expected float");
        }
    }

    #[test]
    fn test_partial_aggregate_p99() {
        let mut partial = PartialAggregate::new();
        // 100 values from 1 to 100
        for i in 1..=100 {
            partial.update(AggregateKind::P99, &Value::Int(i));
        }

        if let Value::Float(p99) = partial.finalize(AggregateKind::P99) {
            // p99 of 1-100 should be around 99.01
            assert!(p99 > 98.0 && p99 < 100.0, "p99 was {}", p99);
        } else {
            panic!("expected float");
        }
    }

    #[test]
    fn test_percentile_ignores_null() {
        let mut partial = PartialAggregate::new();
        partial.update(AggregateKind::P50, &Value::Int(1));
        partial.update(AggregateKind::P50, &Value::Null);
        partial.update(AggregateKind::P50, &Value::Int(3));

        if let Value::Float(p50) = partial.finalize(AggregateKind::P50) {
            // [1, 3] - median is 2
            assert!((p50 - 2.0).abs() < 0.001, "p50 was {}", p50);
        } else {
            panic!("expected float");
        }
    }

    #[test]
    fn test_percentile_empty_returns_null() {
        let mut partial = PartialAggregate::new();
        assert_eq!(partial.finalize(AggregateKind::P50), Value::Null);
    }

    #[test]
    fn test_percentile_single_value() {
        let mut partial = PartialAggregate::new();
        partial.update(AggregateKind::P99, &Value::Float(42.5));

        if let Value::Float(p99) = partial.finalize(AggregateKind::P99) {
            assert!((p99 - 42.5).abs() < 0.001, "p99 was {}", p99);
        } else {
            panic!("expected float");
        }
    }

    #[test]
    fn test_partial_aggregate_p90() {
        let mut partial = PartialAggregate::new();
        // 10 values from 1 to 10
        for i in 1..=10 {
            partial.update(AggregateKind::P90, &Value::Int(i));
        }

        if let Value::Float(p90) = partial.finalize(AggregateKind::P90) {
            // p90 of 1-10 should be around 9.1
            assert!(p90 > 8.5 && p90 < 10.0, "p90 was {}", p90);
        } else {
            panic!("expected float");
        }
    }
}
