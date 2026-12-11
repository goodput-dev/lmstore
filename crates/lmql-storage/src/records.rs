//! Telemetry record kinds stored next to spans: `events` (OTLP log records)
//! and `metrics` (OTLP metric data points).
//!
//! Each kind has its own key space under `records/{kind}/` in the same object
//! store (see [`PrefixedStorage`]). Inside it, the layout and protocols are
//! the span ones: immutable Vortex segment files at
//! `segments/{project_hash}/YYYY/MM/DD/{id}.vortex`, one project per file,
//! committed through a [`ManifestManager`] of their own, and subject to the
//! same retention machinery ([`crate::retention::apply_retention`] works on
//! the prefixed store). Span segments and the span manifest never see these
//! files.
//!
//! Rows have a fixed set of promoted columns (the ones LMQL filters and
//! groups on) plus JSON columns for everything else: `attributes`,
//! `resource_attributes` and, for events, `body`. Promoted columns that a
//! harness profile fills in (`session_id`, `model`, token counts, ...) are
//! part of the schema already and stay null until a profile sets them.

use arrow::array::{
    Array, ArrayRef, BooleanArray, Float64Array, Int64Array, RecordBatch, StringArray,
    TimestampNanosecondArray,
};
use arrow::datatypes::{DataType, Field, Schema, SchemaRef, TimeUnit};
use bytes::Bytes;
use chrono::{DateTime, TimeZone, Utc};
use lmql_core::{Error, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use crate::backend::ObjectStorage;
use crate::manifest::{ManifestManager, SegmentEntry, StorageTier};
use crate::segment::{hex, project_hash, SegmentId};
use crate::vortex_io;

/// Attribute map of a record (OTLP `AnyValue`s as plain JSON values; nested
/// key/value lists become JSON objects).
pub type Attributes = BTreeMap<String, serde_json::Value>;

/// The record kinds stored besides spans.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecordKind {
    /// OTLP log records (`from events()`).
    Events,
    /// OTLP metric data points (`from metrics()`).
    Metrics,
}

impl RecordKind {
    /// Every record kind.
    pub const ALL: [RecordKind; 2] = [RecordKind::Events, RecordKind::Metrics];

    /// The kind's name (`events`, `metrics`).
    pub fn as_str(self) -> &'static str {
        match self {
            RecordKind::Events => "events",
            RecordKind::Metrics => "metrics",
        }
    }

    /// The key prefix of the kind's storage (`records/{kind}/`).
    pub fn storage_prefix(self) -> String {
        format!("records/{}/", self.as_str())
    }

    /// The kind's own view of `root`: every key is under
    /// [`storage_prefix`](Self::storage_prefix).
    pub fn storage(self, root: Arc<dyn ObjectStorage>) -> Arc<dyn ObjectStorage> {
        Arc::new(PrefixedStorage::new(root, self.storage_prefix()))
    }
}

impl std::fmt::Display for RecordKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

// ---------------------------------------------------------------------------
// Prefixed storage
// ---------------------------------------------------------------------------

/// An [`ObjectStorage`] view that puts every key under `prefix`.
///
/// Lets record kinds reuse the manifest, segment and retention code, which
/// use fixed key layouts (`manifests/`, `segments/`, `archive/`), without
/// sharing a key space with spans.
pub struct PrefixedStorage {
    inner: Arc<dyn ObjectStorage>,
    prefix: String,
}

impl PrefixedStorage {
    /// A view of `inner` under `prefix` (which should end in `/`).
    pub fn new(inner: Arc<dyn ObjectStorage>, prefix: impl Into<String>) -> Self {
        Self {
            inner,
            prefix: prefix.into(),
        }
    }

    fn key(&self, key: &str) -> String {
        format!("{}{}", self.prefix, key)
    }
}

#[async_trait::async_trait]
impl ObjectStorage for PrefixedStorage {
    async fn put(&self, key: &str, data: Bytes) -> Result<()> {
        self.inner.put(&self.key(key), data).await
    }

    async fn put_if_absent(&self, key: &str, data: Bytes) -> Result<bool> {
        self.inner.put_if_absent(&self.key(key), data).await
    }

    async fn get(&self, key: &str) -> Result<Bytes> {
        self.inner.get(&self.key(key)).await
    }

    async fn delete(&self, key: &str) -> Result<()> {
        self.inner.delete(&self.key(key)).await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let keys = self.inner.list(&self.key(prefix)).await?;
        Ok(keys
            .into_iter()
            .filter_map(|k| k.strip_prefix(&self.prefix).map(str::to_string))
            .collect())
    }

    async fn exists(&self, key: &str) -> Result<bool> {
        self.inner.exists(&self.key(key)).await
    }

    async fn get_range(&self, key: &str, range: std::ops::Range<u64>) -> Result<Bytes> {
        self.inner.get_range(&self.key(key), range).await
    }

    async fn size(&self, key: &str) -> Result<u64> {
        self.inner.size(&self.key(key)).await
    }

    async fn last_modified(&self, key: &str) -> Result<Option<DateTime<Utc>>> {
        self.inner.last_modified(&self.key(key)).await
    }

    async fn copy(&self, src: &str, dst: &str) -> Result<()> {
        self.inner.copy(&self.key(src), &self.key(dst)).await
    }

    async fn put_with_class(
        &self,
        key: &str,
        data: Bytes,
        storage_class: Option<&str>,
    ) -> Result<()> {
        self.inner
            .put_with_class(&self.key(key), data, storage_class)
            .await
    }

    async fn copy_with_class(
        &self,
        src: &str,
        dst: &str,
        storage_class: Option<&str>,
    ) -> Result<()> {
        self.inner
            .copy_with_class(&self.key(src), &self.key(dst), storage_class)
            .await
    }
}

// ---------------------------------------------------------------------------
// Record types
// ---------------------------------------------------------------------------

/// Column names of the `events` kind.
pub mod event_col {
    pub const TIME: &str = "time";
    pub const OBSERVED_TIME: &str = "observed_time";
    pub const PROJECT: &str = "project";
    pub const SERVICE_NAME: &str = "service_name";
    pub const SCOPE_NAME: &str = "scope_name";
    pub const EVENT_NAME: &str = "event_name";
    pub const SEVERITY: &str = "severity";
    pub const SEVERITY_NUMBER: &str = "severity_number";
    pub const TRACE_ID: &str = "trace_id";
    pub const SPAN_ID: &str = "span_id";
    pub const SESSION_ID: &str = "session_id";
    pub const TURN_ID: &str = "turn_id";
    pub const HARNESS: &str = "harness";
    pub const MODEL: &str = "model";
    pub const TOKENS_IN: &str = "tokens_in";
    pub const TOKENS_OUT: &str = "tokens_out";
    pub const TOKENS_CACHE_READ: &str = "tokens_cache_read";
    pub const TOKENS_CACHE_WRITE: &str = "tokens_cache_write";
    pub const TOKENS_REASONING: &str = "tokens_reasoning";
    pub const COST_USD: &str = "cost_usd";
    pub const TOOL_NAME: &str = "tool_name";
    pub const TOOL_DECISION: &str = "tool_decision";
    pub const DURATION_MS: &str = "duration_ms";
    pub const EVENT_UID: &str = "event_uid";
    pub const ATTRIBUTES: &str = "attributes";
    pub const RESOURCE_ATTRIBUTES: &str = "resource_attributes";
    pub const BODY: &str = "body";
}

/// Column names of the `metrics` kind.
pub mod metric_col {
    pub const TIME: &str = "time";
    pub const START_TIME: &str = "start_time";
    pub const PROJECT: &str = "project";
    pub const SERVICE_NAME: &str = "service_name";
    pub const SCOPE_NAME: &str = "scope_name";
    pub const METRIC: &str = "metric";
    pub const DESCRIPTION: &str = "description";
    pub const UNIT: &str = "unit";
    pub const KIND: &str = "kind";
    pub const TEMPORALITY: &str = "temporality";
    pub const IS_MONOTONIC: &str = "is_monotonic";
    pub const VALUE: &str = "value";
    pub const COUNT: &str = "count";
    pub const SUM: &str = "sum";
    pub const MIN: &str = "min";
    pub const MAX: &str = "max";
    pub const BUCKET_COUNTS: &str = "bucket_counts";
    pub const EXPLICIT_BOUNDS: &str = "explicit_bounds";
    pub const RAW: &str = "raw";
    pub const SESSION_ID: &str = "session_id";
    pub const HARNESS: &str = "harness";
    pub const MODEL: &str = "model";
    pub const TYPE: &str = "type";
    pub const ATTRIBUTES: &str = "attributes";
    pub const RESOURCE_ATTRIBUTES: &str = "resource_attributes";
}

/// One OTLP log record (an "event").
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EventRecord {
    /// Event time (`time_unix_nano`, or the observed time when unset)
    pub time: DateTime<Utc>,
    /// When the collector/SDK observed the event
    pub observed_time: Option<DateTime<Utc>>,
    pub project: String,
    /// Resource `service.name`
    pub service_name: Option<String>,
    /// Instrumentation scope name
    pub scope_name: Option<String>,
    /// `event_name` field, `event.name` attribute, or a string body
    pub event_name: Option<String>,
    /// Severity text (or the name of the severity number)
    pub severity: Option<String>,
    pub severity_number: Option<i32>,
    /// Hex trace id, when the record is correlated with a trace
    pub trace_id: Option<String>,
    /// Hex span id
    pub span_id: Option<String>,
    // Canonical columns filled in by harness profiles.
    pub session_id: Option<String>,
    pub turn_id: Option<String>,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub tokens_in: Option<i64>,
    pub tokens_out: Option<i64>,
    pub tokens_cache_read: Option<i64>,
    pub tokens_cache_write: Option<i64>,
    pub tokens_reasoning: Option<i64>,
    pub cost_usd: Option<f64>,
    pub tool_name: Option<String>,
    pub tool_decision: Option<String>,
    pub duration_ms: Option<f64>,
    /// Deduplication key
    pub event_uid: Option<String>,
    /// Record attributes
    pub attributes: Attributes,
    /// Resource attributes
    pub resource_attributes: Attributes,
    /// Record body (`AnyValue` as JSON)
    pub body: Option<serde_json::Value>,
}

/// One OTLP metric data point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MetricRecord {
    /// Data point time (`time_unix_nano`)
    pub time: DateTime<Utc>,
    /// Start of the aggregation interval (`start_time_unix_nano`)
    pub start_time: Option<DateTime<Utc>>,
    pub project: String,
    pub service_name: Option<String>,
    pub scope_name: Option<String>,
    /// Metric name
    pub metric: String,
    pub description: Option<String>,
    pub unit: Option<String>,
    /// `gauge`, `sum`, `histogram`, `exponential_histogram` or `summary`
    pub kind: String,
    /// `delta` or `cumulative` (sums and histograms)
    pub temporality: Option<String>,
    /// Sums only
    pub is_monotonic: Option<bool>,
    /// Value of a gauge or sum point
    pub value: Option<f64>,
    /// Histogram/summary count
    pub count: Option<i64>,
    pub sum: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    /// Explicit-bucket histogram counts
    pub bucket_counts: Option<Vec<u64>>,
    /// Explicit-bucket histogram bounds
    pub explicit_bounds: Option<Vec<f64>>,
    /// Exponential-histogram buckets or summary quantiles, as JSON
    pub raw: Option<serde_json::Value>,
    // Canonical columns filled in by harness profiles.
    pub session_id: Option<String>,
    pub harness: Option<String>,
    pub model: Option<String>,
    /// Dimension such as the token type (`input`, `output`, ...)
    pub metric_type: Option<String>,
    pub attributes: Attributes,
    pub resource_attributes: Attributes,
}

/// A record kind's row type: its schema and Arrow conversion.
pub trait TelemetryRecord:
    Clone + std::fmt::Debug + Send + Sync + Serialize + DeserializeOwned + 'static
{
    /// The kind these records are stored as.
    const KIND: RecordKind;

    /// Project the record belongs to.
    fn project(&self) -> &str;

    /// Time used for partitioning, pruning and retention.
    fn time(&self) -> DateTime<Utc>;

    /// The Arrow schema of a batch of these records.
    fn schema() -> SchemaRef;

    /// Convert records to a batch with [`schema`](Self::schema).
    fn to_batch(records: &[Self]) -> Result<RecordBatch>;

    /// Convert a batch back to records. Missing columns decode as null.
    fn from_batch(batch: &RecordBatch) -> Result<Vec<Self>>;
}

fn ts_type() -> DataType {
    DataType::Timestamp(TimeUnit::Nanosecond, Some("UTC".into()))
}

fn ts_ns(ts: &DateTime<Utc>) -> Result<i64> {
    crate::columnar::ts_to_ns(ts)
}

fn ns_ts(ns: i64) -> DateTime<Utc> {
    Utc.timestamp_nanos(ns)
}

fn json_text<T: Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|e| Error::Serialization(e.to_string()))
}

fn strs<'a>(values: impl Iterator<Item = Option<&'a str>>) -> ArrayRef {
    Arc::new(StringArray::from_iter(values))
}

fn i64s(values: impl Iterator<Item = Option<i64>>) -> ArrayRef {
    Arc::new(Int64Array::from_iter(values))
}

fn f64s(values: impl Iterator<Item = Option<f64>>) -> ArrayRef {
    Arc::new(Float64Array::from_iter(values))
}

fn times(values: Vec<Option<i64>>) -> ArrayRef {
    Arc::new(TimestampNanosecondArray::from(values).with_timezone("UTC"))
}

fn json_strings(values: Vec<Option<String>>) -> ArrayRef {
    Arc::new(StringArray::from(values))
}

/// Typed, optional access to a batch's columns by name.
struct Columns<'a> {
    batch: &'a RecordBatch,
}

impl<'a> Columns<'a> {
    fn column<T: 'static>(&self, name: &str) -> Result<Option<&'a T>> {
        match self.batch.column_by_name(name) {
            None => Ok(None),
            Some(c) => c.as_any().downcast_ref::<T>().map(Some).ok_or_else(|| {
                Error::Serialization(format!(
                    "record column {} has unexpected type {}",
                    name,
                    c.data_type()
                ))
            }),
        }
    }

    fn str(&self, name: &str) -> Result<impl Fn(usize) -> Option<String> + 'a> {
        let col = self.column::<StringArray>(name)?;
        Ok(move |i| {
            col.filter(|c| c.is_valid(i))
                .map(|c| c.value(i).to_string())
        })
    }

    fn i64(&self, name: &str) -> Result<impl Fn(usize) -> Option<i64> + 'a> {
        let col = self.column::<Int64Array>(name)?;
        Ok(move |i| col.filter(|c| c.is_valid(i)).map(|c| c.value(i)))
    }

    fn f64(&self, name: &str) -> Result<impl Fn(usize) -> Option<f64> + 'a> {
        let col = self.column::<Float64Array>(name)?;
        Ok(move |i| col.filter(|c| c.is_valid(i)).map(|c| c.value(i)))
    }

    fn bool(&self, name: &str) -> Result<impl Fn(usize) -> Option<bool> + 'a> {
        let col = self.column::<BooleanArray>(name)?;
        Ok(move |i| col.filter(|c| c.is_valid(i)).map(|c| c.value(i)))
    }

    fn time(&self, name: &str) -> Result<impl Fn(usize) -> Option<DateTime<Utc>> + 'a> {
        let col = self.column::<TimestampNanosecondArray>(name)?;
        Ok(move |i| col.filter(|c| c.is_valid(i)).map(|c| ns_ts(c.value(i))))
    }

    fn json<T: DeserializeOwned + 'a>(
        &self,
        name: &str,
    ) -> Result<impl Fn(usize) -> Result<Option<T>> + 'a> {
        let col = self.column::<StringArray>(name)?;
        let name = name.to_string();
        Ok(move |i| match col.filter(|c| c.is_valid(i)) {
            None => Ok(None),
            Some(c) => serde_json::from_str(c.value(i)).map(Some).map_err(|e| {
                Error::Serialization(format!("record column {}: invalid JSON: {}", name, e))
            }),
        })
    }
}

fn batch(schema: SchemaRef, columns: Vec<ArrayRef>) -> Result<RecordBatch> {
    RecordBatch::try_new(schema, columns).map_err(|e| Error::Serialization(e.to_string()))
}

impl TelemetryRecord for EventRecord {
    const KIND: RecordKind = RecordKind::Events;

    fn project(&self) -> &str {
        &self.project
    }

    fn time(&self) -> DateTime<Utc> {
        self.time
    }

    fn schema() -> SchemaRef {
        use event_col as c;
        static SCHEMA: OnceLock<SchemaRef> = OnceLock::new();
        SCHEMA
            .get_or_init(|| {
                let s = |name| Field::new(name, DataType::Utf8, true);
                let i = |name| Field::new(name, DataType::Int64, true);
                let f = |name| Field::new(name, DataType::Float64, true);
                Arc::new(Schema::new(vec![
                    Field::new(c::TIME, ts_type(), false),
                    Field::new(c::OBSERVED_TIME, ts_type(), true),
                    Field::new(c::PROJECT, DataType::Utf8, false),
                    s(c::SERVICE_NAME),
                    s(c::SCOPE_NAME),
                    s(c::EVENT_NAME),
                    s(c::SEVERITY),
                    i(c::SEVERITY_NUMBER),
                    s(c::TRACE_ID),
                    s(c::SPAN_ID),
                    s(c::SESSION_ID),
                    s(c::TURN_ID),
                    s(c::HARNESS),
                    s(c::MODEL),
                    i(c::TOKENS_IN),
                    i(c::TOKENS_OUT),
                    i(c::TOKENS_CACHE_READ),
                    i(c::TOKENS_CACHE_WRITE),
                    i(c::TOKENS_REASONING),
                    f(c::COST_USD),
                    s(c::TOOL_NAME),
                    s(c::TOOL_DECISION),
                    f(c::DURATION_MS),
                    s(c::EVENT_UID),
                    Field::new(c::ATTRIBUTES, DataType::Utf8, false),
                    Field::new(c::RESOURCE_ATTRIBUTES, DataType::Utf8, false),
                    s(c::BODY),
                ]))
            })
            .clone()
    }

    fn to_batch(records: &[Self]) -> Result<RecordBatch> {
        let r = records;
        let s = |f: fn(&EventRecord) -> &Option<String>| strs(r.iter().map(|e| f(e).as_deref()));
        let i = |f: fn(&EventRecord) -> Option<i64>| i64s(r.iter().map(f));
        let fl = |f: fn(&EventRecord) -> Option<f64>| f64s(r.iter().map(f));
        let time = r
            .iter()
            .map(|e| ts_ns(&e.time).map(Some))
            .collect::<Result<Vec<_>>>()?;
        let observed = r
            .iter()
            .map(|e| e.observed_time.as_ref().map(ts_ns).transpose())
            .collect::<Result<Vec<_>>>()?;
        let attrs = r
            .iter()
            .map(|e| json_text(&e.attributes).map(Some))
            .collect::<Result<Vec<_>>>()?;
        let res_attrs = r
            .iter()
            .map(|e| json_text(&e.resource_attributes).map(Some))
            .collect::<Result<Vec<_>>>()?;
        let body = r
            .iter()
            .map(|e| e.body.as_ref().map(json_text).transpose())
            .collect::<Result<Vec<_>>>()?;
        batch(
            Self::schema(),
            vec![
                times(time),
                times(observed),
                strs(r.iter().map(|e| Some(e.project.as_str()))),
                s(|e| &e.service_name),
                s(|e| &e.scope_name),
                s(|e| &e.event_name),
                s(|e| &e.severity),
                i(|e| e.severity_number.map(i64::from)),
                s(|e| &e.trace_id),
                s(|e| &e.span_id),
                s(|e| &e.session_id),
                s(|e| &e.turn_id),
                s(|e| &e.harness),
                s(|e| &e.model),
                i(|e| e.tokens_in),
                i(|e| e.tokens_out),
                i(|e| e.tokens_cache_read),
                i(|e| e.tokens_cache_write),
                i(|e| e.tokens_reasoning),
                fl(|e| e.cost_usd),
                s(|e| &e.tool_name),
                s(|e| &e.tool_decision),
                fl(|e| e.duration_ms),
                s(|e| &e.event_uid),
                json_strings(attrs),
                json_strings(res_attrs),
                json_strings(body),
            ],
        )
    }

    fn from_batch(batch: &RecordBatch) -> Result<Vec<Self>> {
        use event_col as c;
        let cols = Columns { batch };
        let time = cols.time(c::TIME)?;
        let observed = cols.time(c::OBSERVED_TIME)?;
        let project = cols.str(c::PROJECT)?;
        let service = cols.str(c::SERVICE_NAME)?;
        let scope = cols.str(c::SCOPE_NAME)?;
        let name = cols.str(c::EVENT_NAME)?;
        let severity = cols.str(c::SEVERITY)?;
        let severity_number = cols.i64(c::SEVERITY_NUMBER)?;
        let trace_id = cols.str(c::TRACE_ID)?;
        let span_id = cols.str(c::SPAN_ID)?;
        let session_id = cols.str(c::SESSION_ID)?;
        let turn_id = cols.str(c::TURN_ID)?;
        let harness = cols.str(c::HARNESS)?;
        let model = cols.str(c::MODEL)?;
        let tokens_in = cols.i64(c::TOKENS_IN)?;
        let tokens_out = cols.i64(c::TOKENS_OUT)?;
        let cache_read = cols.i64(c::TOKENS_CACHE_READ)?;
        let cache_write = cols.i64(c::TOKENS_CACHE_WRITE)?;
        let reasoning = cols.i64(c::TOKENS_REASONING)?;
        let cost = cols.f64(c::COST_USD)?;
        let tool_name = cols.str(c::TOOL_NAME)?;
        let tool_decision = cols.str(c::TOOL_DECISION)?;
        let duration = cols.f64(c::DURATION_MS)?;
        let uid = cols.str(c::EVENT_UID)?;
        let attrs = cols.json::<Attributes>(c::ATTRIBUTES)?;
        let res_attrs = cols.json::<Attributes>(c::RESOURCE_ATTRIBUTES)?;
        let body = cols.json::<serde_json::Value>(c::BODY)?;

        (0..batch.num_rows())
            .map(|row| {
                Ok(EventRecord {
                    time: time(row).unwrap_or_default(),
                    observed_time: observed(row),
                    project: project(row).unwrap_or_default(),
                    service_name: service(row),
                    scope_name: scope(row),
                    event_name: name(row),
                    severity: severity(row),
                    severity_number: severity_number(row).map(|n| n as i32),
                    trace_id: trace_id(row),
                    span_id: span_id(row),
                    session_id: session_id(row),
                    turn_id: turn_id(row),
                    harness: harness(row),
                    model: model(row),
                    tokens_in: tokens_in(row),
                    tokens_out: tokens_out(row),
                    tokens_cache_read: cache_read(row),
                    tokens_cache_write: cache_write(row),
                    tokens_reasoning: reasoning(row),
                    cost_usd: cost(row),
                    tool_name: tool_name(row),
                    tool_decision: tool_decision(row),
                    duration_ms: duration(row),
                    event_uid: uid(row),
                    attributes: attrs(row)?.unwrap_or_default(),
                    resource_attributes: res_attrs(row)?.unwrap_or_default(),
                    body: body(row)?,
                })
            })
            .collect()
    }
}

impl TelemetryRecord for MetricRecord {
    const KIND: RecordKind = RecordKind::Metrics;

    fn project(&self) -> &str {
        &self.project
    }

    fn time(&self) -> DateTime<Utc> {
        self.time
    }

    fn schema() -> SchemaRef {
        use metric_col as c;
        static SCHEMA: OnceLock<SchemaRef> = OnceLock::new();
        SCHEMA
            .get_or_init(|| {
                let s = |name| Field::new(name, DataType::Utf8, true);
                let f = |name| Field::new(name, DataType::Float64, true);
                Arc::new(Schema::new(vec![
                    Field::new(c::TIME, ts_type(), false),
                    Field::new(c::START_TIME, ts_type(), true),
                    Field::new(c::PROJECT, DataType::Utf8, false),
                    s(c::SERVICE_NAME),
                    s(c::SCOPE_NAME),
                    Field::new(c::METRIC, DataType::Utf8, false),
                    s(c::DESCRIPTION),
                    s(c::UNIT),
                    Field::new(c::KIND, DataType::Utf8, false),
                    s(c::TEMPORALITY),
                    Field::new(c::IS_MONOTONIC, DataType::Boolean, true),
                    f(c::VALUE),
                    Field::new(c::COUNT, DataType::Int64, true),
                    f(c::SUM),
                    f(c::MIN),
                    f(c::MAX),
                    s(c::BUCKET_COUNTS),
                    s(c::EXPLICIT_BOUNDS),
                    s(c::RAW),
                    s(c::SESSION_ID),
                    s(c::HARNESS),
                    s(c::MODEL),
                    s(c::TYPE),
                    Field::new(c::ATTRIBUTES, DataType::Utf8, false),
                    Field::new(c::RESOURCE_ATTRIBUTES, DataType::Utf8, false),
                ]))
            })
            .clone()
    }

    fn to_batch(records: &[Self]) -> Result<RecordBatch> {
        let r = records;
        let s = |f: fn(&MetricRecord) -> &Option<String>| strs(r.iter().map(|m| f(m).as_deref()));
        let fl = |f: fn(&MetricRecord) -> Option<f64>| f64s(r.iter().map(f));
        let json_col = |f: &dyn Fn(&MetricRecord) -> Result<Option<String>>| {
            r.iter()
                .map(f)
                .collect::<Result<Vec<_>>>()
                .map(json_strings)
        };
        let time = r
            .iter()
            .map(|m| ts_ns(&m.time).map(Some))
            .collect::<Result<Vec<_>>>()?;
        let start = r
            .iter()
            .map(|m| m.start_time.as_ref().map(ts_ns).transpose())
            .collect::<Result<Vec<_>>>()?;
        batch(
            Self::schema(),
            vec![
                times(time),
                times(start),
                strs(r.iter().map(|m| Some(m.project.as_str()))),
                s(|m| &m.service_name),
                s(|m| &m.scope_name),
                strs(r.iter().map(|m| Some(m.metric.as_str()))),
                s(|m| &m.description),
                s(|m| &m.unit),
                strs(r.iter().map(|m| Some(m.kind.as_str()))),
                s(|m| &m.temporality),
                Arc::new(BooleanArray::from_iter(r.iter().map(|m| m.is_monotonic))),
                fl(|m| m.value),
                i64s(r.iter().map(|m| m.count)),
                fl(|m| m.sum),
                fl(|m| m.min),
                fl(|m| m.max),
                json_col(&|m| m.bucket_counts.as_ref().map(json_text).transpose())?,
                json_col(&|m| m.explicit_bounds.as_ref().map(json_text).transpose())?,
                json_col(&|m| m.raw.as_ref().map(json_text).transpose())?,
                s(|m| &m.session_id),
                s(|m| &m.harness),
                s(|m| &m.model),
                s(|m| &m.metric_type),
                json_col(&|m| json_text(&m.attributes).map(Some))?,
                json_col(&|m| json_text(&m.resource_attributes).map(Some))?,
            ],
        )
    }

    fn from_batch(batch: &RecordBatch) -> Result<Vec<Self>> {
        use metric_col as c;
        let cols = Columns { batch };
        let time = cols.time(c::TIME)?;
        let start = cols.time(c::START_TIME)?;
        let project = cols.str(c::PROJECT)?;
        let service = cols.str(c::SERVICE_NAME)?;
        let scope = cols.str(c::SCOPE_NAME)?;
        let metric = cols.str(c::METRIC)?;
        let description = cols.str(c::DESCRIPTION)?;
        let unit = cols.str(c::UNIT)?;
        let kind = cols.str(c::KIND)?;
        let temporality = cols.str(c::TEMPORALITY)?;
        let monotonic = cols.bool(c::IS_MONOTONIC)?;
        let value = cols.f64(c::VALUE)?;
        let count = cols.i64(c::COUNT)?;
        let sum = cols.f64(c::SUM)?;
        let min = cols.f64(c::MIN)?;
        let max = cols.f64(c::MAX)?;
        let buckets = cols.json::<Vec<u64>>(c::BUCKET_COUNTS)?;
        let bounds = cols.json::<Vec<f64>>(c::EXPLICIT_BOUNDS)?;
        let raw = cols.json::<serde_json::Value>(c::RAW)?;
        let session_id = cols.str(c::SESSION_ID)?;
        let harness = cols.str(c::HARNESS)?;
        let model = cols.str(c::MODEL)?;
        let metric_type = cols.str(c::TYPE)?;
        let attrs = cols.json::<Attributes>(c::ATTRIBUTES)?;
        let res_attrs = cols.json::<Attributes>(c::RESOURCE_ATTRIBUTES)?;

        (0..batch.num_rows())
            .map(|row| {
                Ok(MetricRecord {
                    time: time(row).unwrap_or_default(),
                    start_time: start(row),
                    project: project(row).unwrap_or_default(),
                    service_name: service(row),
                    scope_name: scope(row),
                    metric: metric(row).unwrap_or_default(),
                    description: description(row),
                    unit: unit(row),
                    kind: kind(row).unwrap_or_default(),
                    temporality: temporality(row),
                    is_monotonic: monotonic(row),
                    value: value(row),
                    count: count(row),
                    sum: sum(row),
                    min: min(row),
                    max: max(row),
                    bucket_counts: buckets(row)?,
                    explicit_bounds: bounds(row)?,
                    raw: raw(row)?,
                    session_id: session_id(row),
                    harness: harness(row),
                    model: model(row),
                    metric_type: metric_type(row),
                    attributes: attrs(row)?.unwrap_or_default(),
                    resource_attributes: res_attrs(row)?.unwrap_or_default(),
                })
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Segment files
// ---------------------------------------------------------------------------

/// Encode records as a Vortex file (the span segment encoder and
/// compression, without the span metadata segment).
pub fn encode_records<R: TelemetryRecord>(records: &[R]) -> Result<Vec<u8>> {
    let batch = R::to_batch(records)?;
    crate::segment::write_vortex_plain(&batch)
}

/// Decode a file written by [`encode_records`].
pub fn decode_records<R: TelemetryRecord>(data: &[u8]) -> Result<Vec<R>> {
    crate::segment::catch_decode_panic(|| {
        use vortex::file::OpenOptionsSessionExt;
        let file = vortex_io::blocking_session()
            .open_options()
            .open_buffer(vortex::buffer::ByteBuffer::copy_from(data))
            .map_err(|e| corrupted(format!("invalid vortex file: {}", e)))?;
        let reader = file
            .scan()
            .and_then(|scan| {
                scan.into_record_batch_reader(R::schema(), vortex_io::blocking_runtime())
            })
            .map_err(|e| corrupted(format!("scan: {}", e)))?;
        let mut records = Vec::new();
        for batch in reader {
            let batch = batch.map_err(|e| corrupted(format!("decode: {}", e)))?;
            records.extend(R::from_batch(&batch)?);
        }
        Ok(records)
    })
}

fn corrupted(reason: String) -> Error {
    Error::SegmentCorrupted {
        segment_id: "record segment".to_string(),
        reason,
    }
}

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// The segments and manifest of one record kind.
pub struct RecordStore {
    kind: RecordKind,
    storage: Arc<dyn ObjectStorage>,
    manifest: ManifestManager,
}

impl RecordStore {
    /// Open the store of `kind` inside `root` (the span object store).
    pub async fn open(root: Arc<dyn ObjectStorage>, kind: RecordKind) -> Result<Self> {
        let storage = kind.storage(root);
        let manifest = ManifestManager::new(storage.clone()).await?;
        Ok(Self {
            kind,
            storage,
            manifest,
        })
    }

    /// The kind this store holds.
    pub fn kind(&self) -> RecordKind {
        self.kind
    }

    /// The kind's (prefixed) object storage.
    pub fn storage(&self) -> Arc<dyn ObjectStorage> {
        self.storage.clone()
    }

    /// The kind's manifest.
    pub fn manifest(&self) -> &ManifestManager {
        &self.manifest
    }

    /// Write `records` as one segment per project and commit them in one
    /// manifest commit. Returns the committed entries.
    pub async fn write<R: TelemetryRecord>(&self, records: &[R]) -> Result<Vec<SegmentEntry>> {
        let entries = self.put_segments(records).await?;
        self.commit(entries.clone()).await?;
        Ok(entries)
    }

    /// Write `records` as one segment file per project, without committing
    /// them (see [`commit`](Self::commit)). Uncommitted files are invisible
    /// to scans.
    pub async fn put_segments<R: TelemetryRecord>(
        &self,
        records: &[R],
    ) -> Result<Vec<SegmentEntry>> {
        if R::KIND != self.kind {
            return Err(Error::Internal(format!(
                "cannot write {} into the {} store",
                R::KIND,
                self.kind
            )));
        }
        let mut by_project: BTreeMap<&str, Vec<R>> = BTreeMap::new();
        for record in records {
            by_project
                .entry(record.project())
                .or_default()
                .push(record.clone());
        }
        let mut entries = Vec::with_capacity(by_project.len());
        for (project, mut rows) in by_project {
            rows.sort_by_key(|r| r.time());
            let data = encode_records(&rows)?;
            let id = SegmentId::new();
            let created_at = Utc::now();
            let key = format!(
                "segments/{}/{}/{}.vortex",
                project_hash(project),
                created_at.format("%Y/%m/%d"),
                id
            );
            let entry = SegmentEntry {
                id,
                storage_key: key.clone(),
                created_at,
                span_count: rows.len(),
                min_timestamp: rows.first().map(R::time).unwrap_or(created_at),
                max_timestamp: rows.last().map(R::time).unwrap_or(created_at),
                size_bytes: data.len(),
                projects: vec![project.to_string()],
                checksum: sha256_hex(&data),
                tier: StorageTier::Hot,
                stats: None,
                footer_checksum: None,
            };
            self.storage.put(&key, Bytes::from(data)).await?;
            entries.push(entry);
        }
        Ok(entries)
    }

    /// Publish segments written by [`put_segments`](Self::put_segments).
    pub async fn commit(&self, entries: Vec<SegmentEntry>) -> Result<()> {
        if !entries.is_empty() {
            self.manifest.commit_segments(entries).await?;
        }
        Ok(())
    }
}

/// Time bounds of a record scan (inclusive).
#[derive(Clone, Copy, Debug, Default)]
pub struct RecordScanBounds {
    pub start: Option<DateTime<Utc>>,
    pub end: Option<DateTime<Utc>>,
}

/// Read the committed records of `R`'s kind from `root`, keeping only
/// `project` (when given) and records inside `bounds`. Archive-tier
/// segments are read only with `include_archive`.
///
/// Returns the records and the number of segments read. Opens the current
/// manifest, so commits by other writers are visible.
pub async fn scan_records<R: TelemetryRecord>(
    root: Arc<dyn ObjectStorage>,
    project: Option<&str>,
    bounds: RecordScanBounds,
    include_archive: bool,
) -> Result<(Vec<R>, usize)> {
    let entries =
        select_record_segments::<R>(root.clone(), project, bounds, include_archive).await?;
    let records = read_record_segments::<R>(root, &entries, project, bounds).await?;
    Ok((records, entries.len()))
}

/// The committed segments of `R`'s kind a scan must read (manifest-level
/// pruning by tier, project and time).
pub async fn select_record_segments<R: TelemetryRecord>(
    root: Arc<dyn ObjectStorage>,
    project: Option<&str>,
    bounds: RecordScanBounds,
    include_archive: bool,
) -> Result<Vec<SegmentEntry>> {
    let manifest = ManifestManager::new(R::KIND.storage(root)).await?;
    let current = manifest.current().await;
    Ok(current
        .segments()
        .iter()
        .filter(|e| include_archive || e.tier == StorageTier::Hot)
        .filter(|e| project.is_none_or(|p| e.projects.iter().any(|ep| ep == p)))
        .filter(|e| bounds.start.is_none_or(|s| e.max_timestamp >= s))
        .filter(|e| bounds.end.is_none_or(|end| e.min_timestamp <= end))
        .cloned()
        .collect())
}

/// Read and filter the records of `entries` (from
/// [`select_record_segments`]).
pub async fn read_record_segments<R: TelemetryRecord>(
    root: Arc<dyn ObjectStorage>,
    entries: &[SegmentEntry],
    project: Option<&str>,
    bounds: RecordScanBounds,
) -> Result<Vec<R>> {
    let storage = R::KIND.storage(root);
    let mut records = Vec::new();
    for entry in entries {
        let data = storage.get(&entry.storage_key).await?;
        if sha256_hex(&data) != entry.checksum {
            return Err(Error::SegmentCorrupted {
                segment_id: entry.id.to_string(),
                reason: "record segment checksum mismatch".into(),
            });
        }
        let rows = decode_records::<R>(&data)?;
        records.extend(rows.into_iter().filter(|r| bounds.matches(project, r)));
    }
    Ok(records)
}

impl RecordScanBounds {
    /// Whether `record` is in `project` (when given) and inside the bounds.
    pub fn matches<R: TelemetryRecord>(&self, project: Option<&str>, record: &R) -> bool {
        project.is_none_or(|p| record.project() == p)
            && self.start.is_none_or(|s| record.time() >= s)
            && self.end.is_none_or(|e| record.time() <= e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::MemoryBackend;
    use serde_json::json;

    fn event(project: &str, name: &str, secs: i64) -> EventRecord {
        let mut attributes = Attributes::new();
        attributes.insert("event.name".into(), json!(name));
        attributes.insert("input_tokens".into(), json!(42));
        attributes.insert("nested".into(), json!({"a": [1, 2.5, "x"]}));
        EventRecord {
            time: Utc.timestamp_opt(secs, 123).unwrap(),
            observed_time: Some(Utc.timestamp_opt(secs + 1, 0).unwrap()),
            project: project.into(),
            service_name: Some("claude-code".into()),
            event_name: Some(name.into()),
            severity: Some("INFO".into()),
            severity_number: Some(9),
            trace_id: Some("0af7651916cd43dd8448eb211c80319c".into()),
            cost_usd: Some(0.0123),
            attributes,
            body: Some(json!("claude_code.api_request")),
            ..Default::default()
        }
    }

    fn metric(project: &str, secs: i64) -> MetricRecord {
        MetricRecord {
            time: Utc.timestamp_opt(secs, 0).unwrap(),
            start_time: Some(Utc.timestamp_opt(secs - 60, 0).unwrap()),
            project: project.into(),
            metric: "claude_code.token.usage".into(),
            unit: Some("tokens".into()),
            kind: "sum".into(),
            temporality: Some("delta".into()),
            is_monotonic: Some(true),
            value: Some(1234.0),
            bucket_counts: Some(vec![1, 2, 3]),
            explicit_bounds: Some(vec![0.5, 1.0]),
            ..Default::default()
        }
    }

    #[test]
    fn event_batch_roundtrip() {
        let records = vec![event("p", "a", 100), event("p", "b", 200)];
        let batch = EventRecord::to_batch(&records).unwrap();
        assert_eq!(batch.schema(), EventRecord::schema());
        assert_eq!(EventRecord::from_batch(&batch).unwrap(), records);
    }

    #[test]
    fn metric_vortex_roundtrip() {
        let records = vec![metric("p", 100), MetricRecord::default()];
        let data = encode_records(&records).unwrap();
        assert_eq!(decode_records::<MetricRecord>(&data).unwrap(), records);
    }

    #[test]
    fn event_vortex_roundtrip() {
        let records = vec![event("p", "a", 100), EventRecord::default()];
        let data = encode_records(&records).unwrap();
        assert_eq!(decode_records::<EventRecord>(&data).unwrap(), records);
    }

    #[tokio::test]
    async fn store_writes_per_project_segments_and_scans_them() {
        let root: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let store = RecordStore::open(root.clone(), RecordKind::Events)
            .await
            .unwrap();
        let entries = store
            .write(&[
                event("a", "x", 100),
                event("b", "y", 200),
                event("a", "z", 300),
            ])
            .await
            .unwrap();
        assert_eq!(entries.len(), 2);

        // Everything lives under records/events/, nothing in the span key space
        let keys = root.list("").await.unwrap();
        assert!(
            keys.iter().all(|k| k.starts_with("records/events/")),
            "{keys:?}"
        );
        assert!(ManifestManager::new(root.clone())
            .await
            .unwrap()
            .current()
            .await
            .segments()
            .is_empty());

        let (all, segments) =
            scan_records::<EventRecord>(root.clone(), None, RecordScanBounds::default(), false)
                .await
                .unwrap();
        assert_eq!((all.len(), segments), (3, 2));
        let (a, segments) = scan_records::<EventRecord>(
            root.clone(),
            Some("a"),
            RecordScanBounds::default(),
            false,
        )
        .await
        .unwrap();
        assert_eq!((a.len(), segments), (2, 1));
        let bounds = RecordScanBounds {
            start: Some(Utc.timestamp_opt(150, 0).unwrap()),
            end: Some(Utc.timestamp_opt(250, 0).unwrap()),
        };
        let (mid, _) = scan_records::<EventRecord>(root.clone(), None, bounds, false)
            .await
            .unwrap();
        assert_eq!(mid.len(), 1);
        assert_eq!(mid[0].event_name.as_deref(), Some("y"));

        // The kind check guards against mixing stores up
        assert!(store.write(&[metric("a", 1)]).await.is_err());
    }

    #[tokio::test]
    async fn prefixed_storage_lists_relative_keys() {
        let root: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let view = PrefixedStorage::new(root.clone(), "records/metrics/");
        view.put("manifests/CURRENT", Bytes::from_static(b"1"))
            .await
            .unwrap();
        assert!(root
            .exists("records/metrics/manifests/CURRENT")
            .await
            .unwrap());
        assert_eq!(
            view.list("manifests/").await.unwrap(),
            vec!["manifests/CURRENT".to_string()]
        );
        assert_eq!(view.get("manifests/CURRENT").await.unwrap(), "1");
    }
}
