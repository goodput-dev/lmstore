//! Scan of stored records: `from events()` and `from metrics()`.
//!
//! Rows are keyed by column path under the source's root (`event.` or
//! `metric.`), so expressions resolve fields by name (see
//! [`RowFields`](crate::exec::eval::RowFields)):
//!
//! - promoted columns: `event.name`, `event.time`, `event.session_id`,
//!   `metric.name`, `metric.value`, `metric.temporality`, ...
//! - record attributes: `event.attributes.<key>` (the full dotted key, e.g.
//!   `event.attributes.session.id`)
//! - resource attributes: `event.resource.<key>` (e.g.
//!   `event.resource.service.name`)

use async_trait::async_trait;
use lmql_core::Result;
use lmql_storage::records::{Attributes, RecordScanBounds, TelemetryRecord};
use lmql_storage::{EventRecord, MetricRecord, RecordKind};
use std::borrow::Cow;
use std::sync::Arc;

use crate::exec::context::ExecutionContext;
use crate::exec::operators::{Operator, OperatorStats, OperatorTimer};
use crate::exec::{Row, Value};
use crate::plan::TimeRange;

/// Column paths of `events()` rows besides attributes.
pub const EVENT_FIELDS: &[&str] = &[
    "event.time",
    "event.observed_time",
    "event.project",
    "event.service_name",
    "event.scope_name",
    "event.name",
    "event.severity",
    "event.severity_number",
    "event.trace_id",
    "event.span_id",
    "event.session_id",
    "event.turn_id",
    "event.harness",
    "event.model",
    "event.tokens_in",
    "event.tokens_out",
    "event.tokens_cache_read",
    "event.tokens_cache_write",
    "event.tokens_reasoning",
    "event.cost_usd",
    "event.tool_name",
    "event.tool_decision",
    "event.duration_ms",
    "event.event_uid",
    "event.body",
];

/// Column paths of `metrics()` rows besides attributes.
pub const METRIC_FIELDS: &[&str] = &[
    "metric.time",
    "metric.start_time",
    "metric.project",
    "metric.service_name",
    "metric.scope_name",
    "metric.name",
    "metric.description",
    "metric.unit",
    "metric.kind",
    "metric.temporality",
    "metric.is_monotonic",
    "metric.value",
    "metric.count",
    "metric.sum",
    "metric.min",
    "metric.max",
    "metric.bucket_counts",
    "metric.explicit_bounds",
    "metric.raw",
    "metric.session_id",
    "metric.harness",
    "metric.model",
    "metric.type",
];

fn text(v: &Option<String>) -> Value {
    v.as_ref().map_or(Value::Null, |s| Value::String(s.clone()))
}

fn int(v: Option<i64>) -> Value {
    v.map_or(Value::Null, Value::Int)
}

fn float(v: Option<f64>) -> Value {
    v.map_or(Value::Null, Value::Float)
}

fn time(v: Option<chrono::DateTime<chrono::Utc>>) -> Value {
    v.map_or(Value::Null, Value::Timestamp)
}

/// A JSON value as a query value: scalars map directly, arrays and objects
/// become their JSON text.
pub fn json_to_value(v: &serde_json::Value) -> Value {
    match v {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(b) => Value::Bool(*b),
        serde_json::Value::Number(n) => match n.as_i64() {
            Some(i) => Value::Int(i),
            None => n.as_f64().map_or(Value::Null, Value::Float),
        },
        serde_json::Value::String(s) => Value::String(s.clone()),
        other => Value::String(other.to_string()),
    }
}

fn json_text<T: serde::Serialize>(v: &Option<T>) -> Value {
    v.as_ref()
        .and_then(|v| serde_json::to_string(v).ok())
        .map_or(Value::Null, Value::String)
}

fn insert_attributes(row: &mut Row, prefix: &str, attrs: &Attributes) {
    for (key, value) in attrs {
        row.insert(
            Cow::Owned(format!("{}{}", prefix, key)),
            json_to_value(value),
        );
    }
}

/// The row of an event record.
pub fn event_row(e: &EventRecord) -> Row {
    let values = [
        Value::Timestamp(e.time),
        time(e.observed_time),
        Value::String(e.project.clone()),
        text(&e.service_name),
        text(&e.scope_name),
        text(&e.event_name),
        text(&e.severity),
        int(e.severity_number.map(i64::from)),
        text(&e.trace_id),
        text(&e.span_id),
        text(&e.session_id),
        text(&e.turn_id),
        text(&e.harness),
        text(&e.model),
        int(e.tokens_in),
        int(e.tokens_out),
        int(e.tokens_cache_read),
        int(e.tokens_cache_write),
        int(e.tokens_reasoning),
        float(e.cost_usd),
        text(&e.tool_name),
        text(&e.tool_decision),
        float(e.duration_ms),
        text(&e.event_uid),
        e.body.as_ref().map_or(Value::Null, json_to_value),
    ];
    let mut row = Row::with_capacity(EVENT_FIELDS.len() + e.attributes.len());
    for (field, value) in EVENT_FIELDS.iter().zip(values) {
        row.insert(Cow::Borrowed(*field), value);
    }
    insert_attributes(&mut row, "event.attributes.", &e.attributes);
    insert_attributes(&mut row, "event.resource.", &e.resource_attributes);
    row
}

/// The row of a metric data point.
pub fn metric_row(m: &MetricRecord) -> Row {
    let values = [
        Value::Timestamp(m.time),
        time(m.start_time),
        Value::String(m.project.clone()),
        text(&m.service_name),
        text(&m.scope_name),
        Value::String(m.metric.clone()),
        text(&m.description),
        text(&m.unit),
        Value::String(m.kind.clone()),
        text(&m.temporality),
        m.is_monotonic.map_or(Value::Null, Value::Bool),
        float(m.value),
        int(m.count),
        float(m.sum),
        float(m.min),
        float(m.max),
        json_text(&m.bucket_counts),
        json_text(&m.explicit_bounds),
        json_text(&m.raw),
        text(&m.session_id),
        text(&m.harness),
        text(&m.model),
        text(&m.metric_type),
    ];
    let mut row = Row::with_capacity(METRIC_FIELDS.len() + m.attributes.len());
    for (field, value) in METRIC_FIELDS.iter().zip(values) {
        row.insert(Cow::Borrowed(*field), value);
    }
    insert_attributes(&mut row, "metric.attributes.", &m.attributes);
    insert_attributes(&mut row, "metric.resource.", &m.resource_attributes);
    row
}

/// Operator that scans the records of one kind.
pub struct RecordScanOperator {
    ctx: Arc<ExecutionContext>,
    kind: RecordKind,
    project: Option<String>,
    time_range: Option<TimeRange>,
    rows: Option<std::vec::IntoIter<Row>>,
    batch_size: usize,
    segments_scanned: usize,
    rows_out: usize,
    cancelled: bool,
    timer: OperatorTimer,
}

impl RecordScanOperator {
    pub fn new(
        ctx: Arc<ExecutionContext>,
        kind: RecordKind,
        project: Option<String>,
        time_range: Option<TimeRange>,
    ) -> Self {
        Self {
            ctx,
            kind,
            project,
            time_range,
            rows: None,
            batch_size: 1000,
            segments_scanned: 0,
            rows_out: 0,
            cancelled: false,
            timer: OperatorTimer::new(),
        }
    }

    async fn scan<R: TelemetryRecord>(&mut self, to_row: fn(&R) -> Row) -> Result<Vec<Row>> {
        let bounds = RecordScanBounds {
            start: self.time_range.as_ref().map(|t| t.start),
            end: self.time_range.as_ref().map(|t| t.end),
        };
        let project = self.project.as_deref();
        let include_archive = self.ctx.include_archive;
        // Through the ingest buffers when this node ingests (unflushed
        // records are visible), else from storage only.
        let (records, segments) = match self.ctx.records.as_ref() {
            Some(pipelines) => match R::KIND {
                RecordKind::Events => {
                    let (r, n) = pipelines
                        .events
                        .scan(project, bounds, include_archive)
                        .await?;
                    (r.iter().map(event_row).collect::<Vec<_>>(), n)
                }
                RecordKind::Metrics => {
                    let (r, n) = pipelines
                        .metrics
                        .scan(project, bounds, include_archive)
                        .await?;
                    (r.iter().map(metric_row).collect::<Vec<_>>(), n)
                }
            },
            None => {
                let (r, n) = lmql_storage::records::scan_records::<R>(
                    self.ctx.storage.clone(),
                    project,
                    bounds,
                    include_archive,
                )
                .await?;
                (r.iter().map(to_row).collect(), n)
            }
        };
        self.segments_scanned = segments;
        Ok(records)
    }
}

#[async_trait]
impl Operator for RecordScanOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        if self.cancelled {
            return Ok(None);
        }
        if self.rows.is_none() {
            self.timer.start();
            let rows = match self.kind {
                RecordKind::Events => self.scan::<EventRecord>(event_row).await?,
                RecordKind::Metrics => self.scan::<MetricRecord>(metric_row).await?,
            };
            self.rows = Some(rows.into_iter());
            self.timer.stop();
        }
        let rows = self.rows.as_mut().expect("loaded");
        let batch: Vec<Row> = rows.by_ref().take(self.batch_size).collect();
        if batch.is_empty() {
            return Ok(None);
        }
        self.rows_out += batch.len();
        Ok(Some(batch))
    }

    fn segments_scanned(&self) -> usize {
        self.segments_scanned
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    fn cancel(&mut self) {
        self.cancelled = true;
    }

    fn stats(&self) -> Option<OperatorStats> {
        Some(OperatorStats {
            rows_in: 0,
            rows_out: self.rows_out,
            elapsed: self.timer.elapsed(),
            details: Some(format!(
                "kind={} segments: {} scanned",
                self.kind, self.segments_scanned
            )),
        })
    }

    fn operator_name(&self) -> &'static str {
        "RecordScan"
    }

    fn operator_type(&self) -> &'static str {
        "Scan"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn event_rows_use_column_paths() {
        let mut e = EventRecord {
            project: "p".into(),
            event_name: Some("claude_code.api_request".into()),
            cost_usd: Some(0.5),
            body: Some(json!({"k": 1})),
            ..Default::default()
        };
        e.attributes.insert("session.id".into(), json!("s1"));
        e.attributes.insert("input_tokens".into(), json!(10));
        e.resource_attributes
            .insert("service.name".into(), json!("claude-code"));
        let row = event_row(&e);
        assert_eq!(
            row["event.name"],
            Value::String("claude_code.api_request".into())
        );
        assert_eq!(row["event.cost_usd"], Value::Float(0.5));
        assert_eq!(row["event.session_id"], Value::Null);
        assert_eq!(
            row["event.attributes.session.id"],
            Value::String("s1".into())
        );
        assert_eq!(row["event.attributes.input_tokens"], Value::Int(10));
        assert_eq!(
            row["event.resource.service.name"],
            Value::String("claude-code".into())
        );
        assert_eq!(row["event.body"], Value::String(r#"{"k":1}"#.into()));
    }

    #[test]
    fn metric_rows_use_column_paths() {
        let m = MetricRecord {
            metric: "m".into(),
            kind: "histogram".into(),
            bucket_counts: Some(vec![1, 2]),
            count: Some(3),
            ..Default::default()
        };
        let row = metric_row(&m);
        assert_eq!(row["metric.name"], Value::String("m".into()));
        assert_eq!(row["metric.count"], Value::Int(3));
        assert_eq!(row["metric.bucket_counts"], Value::String("[1,2]".into()));
        assert_eq!(row["metric.value"], Value::Null);
    }
}
