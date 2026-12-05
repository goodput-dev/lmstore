//! Columnar (Arrow) representation of spans: one row per span.
//!
//! This is the logical schema of the v2 segment format (see
//! `docs/segment-format-v2.md`). It is converted to Vortex on write; Parquet
//! and other Arrow consumers can use it directly.
//!
//! The mapping is lossless: [`record_batch_to_spans`] returns exactly the
//! spans given to [`spans_to_record_batch`] (including nanosecond timestamps
//! and every [`AttributeValue`] variant). Columns that duplicate data for
//! pushdown (`service_name`, the dedicated `gen_ai_*` columns, `error_message`)
//! are *moved* out of the attribute lists, never copied, so nothing is stored
//! twice and decode puts them back.
//!
//! Every column is optional on decode: a projected batch decodes into spans
//! with the missing parts left empty.

use arrow::array::{
    Array, ArrayRef, AsArray, BinaryArray, BooleanArray, FixedSizeBinaryArray, Float64Array,
    Int64Array, ListArray, StringArray, StructArray, TimestampNanosecondArray, UInt32Array,
    UInt64Array, UInt8Array,
};
use arrow::buffer::OffsetBuffer;
use arrow::datatypes::{DataType, Field, Fields, Int64Type, Schema, SchemaRef, TimeUnit};
use arrow::record_batch::{RecordBatch, RecordBatchOptions};
use chrono::{DateTime, TimeZone, Utc};
use lmql_core::{
    AttributeValue, Error, Resource, Result, Span, SpanContext, SpanEvent, SpanId, SpanKind,
    SpanLink, SpanStatus, TraceId,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use crate::media::{self, MediaRef};

/// Column names.
pub mod col {
    /// High 64 bits of the trace id (big-endian bytes 0..8), `UInt64`.
    pub const TRACE_ID_HI: &str = "trace_id_hi";
    /// Low 64 bits of the trace id (big-endian bytes 8..16), `UInt64`.
    pub const TRACE_ID_LO: &str = "trace_id_lo";
    /// Span id as a big-endian `UInt64`.
    pub const SPAN_ID: &str = "span_id";
    /// Parent span id as a nullable big-endian `UInt64`.
    pub const PARENT_SPAN_ID: &str = "parent_span_id";
    /// Legacy (format minor 0) physical column: the 16 trace id bytes as `Binary`.
    pub const LEGACY_TRACE_ID: &str = "trace_id";
    pub const TRACE_FLAGS: &str = "trace_flags";
    pub const TRACE_STATE: &str = "trace_state";
    pub const PROJECT: &str = "project";
    pub const SERVICE_NAME: &str = "service_name";
    pub const NAME: &str = "name";
    pub const KIND: &str = "kind";
    pub const STATUS_CODE: &str = "status_code";
    pub const STATUS_MESSAGE: &str = "status_message";
    pub const START_TIME_NS: &str = "start_time_ns";
    pub const END_TIME_NS: &str = "end_time_ns";
    pub const DURATION_NS: &str = "duration_ns";
    pub const GEN_AI_REQUEST_MODEL: &str = "gen_ai_request_model";
    pub const GEN_AI_RESPONSE_MODEL: &str = "gen_ai_response_model";
    pub const GEN_AI_INPUT_TOKENS: &str = "gen_ai_usage_input_tokens";
    pub const GEN_AI_OUTPUT_TOKENS: &str = "gen_ai_usage_output_tokens";
    pub const ERROR_MESSAGE: &str = "error_message";
    pub const ATTRIBUTES: &str = "attributes";
    pub const RESOURCE_ATTRIBUTES: &str = "resource_attributes";
    pub const EVENTS: &str = "events";
    pub const LINKS: &str = "links";
    pub const MODALITY: &str = "modality";
    pub const MEDIA: &str = "media";
}

/// Dedicated ("hot") attribute columns: (attribute key, column, is_int).
///
/// A value is moved to its column only when it has the column's type; any
/// other type stays in the generic attribute list.
pub const DEDICATED_ATTRIBUTES: &[(&str, &str, bool)] = &[
    ("gen_ai.request.model", col::GEN_AI_REQUEST_MODEL, false),
    ("gen_ai.response.model", col::GEN_AI_RESPONSE_MODEL, false),
    ("gen_ai.usage.input_tokens", col::GEN_AI_INPUT_TOKENS, true),
    (
        "gen_ai.usage.output_tokens",
        col::GEN_AI_OUTPUT_TOKENS,
        true,
    ),
    ("error.message", col::ERROR_MESSAGE, false),
];

/// Resource attribute extracted into the `service_name` column.
pub const SERVICE_NAME_KEY: &str = "service.name";

/// Attribute value kinds in the `kind` field of attribute structs.
pub mod attr_kind {
    pub const STRING: u8 = 0;
    pub const INT: u8 = 1;
    pub const FLOAT: u8 = 2;
    pub const BOOL: u8 = 3;
    pub const STRING_ARRAY: u8 = 4;
    pub const INT_ARRAY: u8 = 5;
    pub const FLOAT_ARRAY: u8 = 6;
    pub const BOOL_ARRAY: u8 = 7;
}

/// OTLP numbering for span kind.
pub fn kind_to_u8(kind: SpanKind) -> u8 {
    match kind {
        SpanKind::Internal => 1,
        SpanKind::Server => 2,
        SpanKind::Client => 3,
        SpanKind::Producer => 4,
        SpanKind::Consumer => 5,
    }
}

pub fn kind_from_u8(v: u8) -> SpanKind {
    match v {
        2 => SpanKind::Server,
        3 => SpanKind::Client,
        4 => SpanKind::Producer,
        5 => SpanKind::Consumer,
        _ => SpanKind::Internal,
    }
}

/// OTLP numbering for status code: 0 unset, 1 ok, 2 error.
pub fn status_code(status: &SpanStatus) -> u8 {
    match status {
        SpanStatus::Unset => 0,
        SpanStatus::Ok => 1,
        SpanStatus::Error { .. } => 2,
    }
}

fn attr_struct_fields() -> Fields {
    Fields::from(vec![
        Field::new("key", DataType::Utf8, false),
        Field::new("kind", DataType::UInt8, false),
        Field::new("s", DataType::Utf8, true),
        Field::new("i", DataType::Int64, true),
        Field::new("f", DataType::Float64, true),
        Field::new("b", DataType::Boolean, true),
        Field::new("arr_json", DataType::Utf8, true),
    ])
}

fn media_struct_fields() -> Fields {
    Fields::from(vec![
        Field::new("direction", DataType::UInt8, false),
        Field::new("modality", DataType::UInt8, false),
        Field::new("mime", DataType::Utf8, false),
        Field::new("size_bytes", DataType::UInt64, true),
        Field::new("sha256", DataType::FixedSizeBinary(32), true),
        Field::new("blob_key", DataType::Utf8, true),
        Field::new("width", DataType::UInt32, true),
        Field::new("height", DataType::UInt32, true),
        Field::new("duration_ms", DataType::UInt64, true),
    ])
}

fn list_item_field(fields: Fields) -> Arc<Field> {
    Arc::new(Field::new("item", DataType::Struct(fields), false))
}

fn ts_type() -> DataType {
    DataType::Timestamp(TimeUnit::Nanosecond, Some("UTC".into()))
}

/// The Arrow schema of a span batch.
pub fn span_schema() -> SchemaRef {
    static SCHEMA: OnceLock<SchemaRef> = OnceLock::new();
    SCHEMA
        .get_or_init(|| {
            Arc::new(Schema::new(vec![
                Field::new(col::TRACE_ID_HI, DataType::UInt64, false),
                Field::new(col::TRACE_ID_LO, DataType::UInt64, false),
                Field::new(col::SPAN_ID, DataType::UInt64, false),
                Field::new(col::PARENT_SPAN_ID, DataType::UInt64, true),
                Field::new(col::TRACE_FLAGS, DataType::UInt8, false),
                Field::new(col::TRACE_STATE, DataType::Utf8, false),
                Field::new(col::PROJECT, DataType::Utf8, false),
                Field::new(col::SERVICE_NAME, DataType::Utf8, true),
                Field::new(col::NAME, DataType::Utf8, false),
                Field::new(col::KIND, DataType::UInt8, false),
                Field::new(col::STATUS_CODE, DataType::UInt8, false),
                Field::new(col::STATUS_MESSAGE, DataType::Utf8, true),
                Field::new(col::START_TIME_NS, ts_type(), false),
                Field::new(col::END_TIME_NS, ts_type(), false),
                Field::new(col::DURATION_NS, DataType::Int64, false),
                Field::new(col::GEN_AI_REQUEST_MODEL, DataType::Utf8, true),
                Field::new(col::GEN_AI_RESPONSE_MODEL, DataType::Utf8, true),
                Field::new(col::GEN_AI_INPUT_TOKENS, DataType::Int64, true),
                Field::new(col::GEN_AI_OUTPUT_TOKENS, DataType::Int64, true),
                Field::new(col::ERROR_MESSAGE, DataType::Utf8, true),
                Field::new(
                    col::ATTRIBUTES,
                    DataType::List(list_item_field(attr_struct_fields())),
                    false,
                ),
                Field::new(
                    col::RESOURCE_ATTRIBUTES,
                    DataType::List(list_item_field(attr_struct_fields())),
                    false,
                ),
                Field::new(col::EVENTS, DataType::Utf8, true),
                Field::new(col::LINKS, DataType::Utf8, true),
                Field::new(col::MODALITY, DataType::UInt8, false),
                Field::new(
                    col::MEDIA,
                    DataType::List(list_item_field(media_struct_fields())),
                    false,
                ),
            ]))
        })
        .clone()
}

/// Convert a timestamp to i64 nanoseconds since the epoch.
pub fn ts_to_ns(ts: &DateTime<Utc>) -> Result<i64> {
    ts.timestamp_nanos_opt().ok_or_else(|| {
        Error::Serialization(format!(
            "timestamp {} is outside the i64 nanosecond range (1677..2262)",
            ts
        ))
    })
}

/// Convert i64 nanoseconds since the epoch to a timestamp.
pub fn ns_to_ts(ns: i64) -> DateTime<Utc> {
    Utc.timestamp_nanos(ns)
}

// ---------------------------------------------------------------------------
// JSON helpers for arrays, events and links
// ---------------------------------------------------------------------------

/// A float that survives JSON (non-finite values become strings).
fn float_to_json(f: f64) -> serde_json::Value {
    if f.is_finite() {
        serde_json::Number::from_f64(f)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null)
    } else if f.is_nan() {
        serde_json::Value::String("NaN".into())
    } else if f > 0.0 {
        serde_json::Value::String("inf".into())
    } else {
        serde_json::Value::String("-inf".into())
    }
}

fn float_from_json(v: &serde_json::Value) -> Option<f64> {
    match v {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => match s.as_str() {
            "NaN" => Some(f64::NAN),
            "inf" => Some(f64::INFINITY),
            "-inf" => Some(f64::NEG_INFINITY),
            _ => None,
        },
        _ => None,
    }
}

fn array_to_json(value: &AttributeValue) -> Option<String> {
    let v = match value {
        AttributeValue::StringArray(a) => serde_json::json!(a),
        AttributeValue::IntArray(a) => serde_json::json!(a),
        AttributeValue::BoolArray(a) => serde_json::json!(a),
        AttributeValue::FloatArray(a) => {
            serde_json::Value::Array(a.iter().map(|f| float_to_json(*f)).collect())
        }
        _ => return None,
    };
    Some(v.to_string())
}

fn array_from_json(kind: u8, json: &str) -> Result<AttributeValue> {
    let bad = |e: String| Error::Serialization(format!("invalid array attribute: {}", e));
    Ok(match kind {
        attr_kind::STRING_ARRAY => {
            AttributeValue::StringArray(serde_json::from_str(json).map_err(|e| bad(e.to_string()))?)
        }
        attr_kind::INT_ARRAY => {
            AttributeValue::IntArray(serde_json::from_str(json).map_err(|e| bad(e.to_string()))?)
        }
        attr_kind::BOOL_ARRAY => {
            AttributeValue::BoolArray(serde_json::from_str(json).map_err(|e| bad(e.to_string()))?)
        }
        attr_kind::FLOAT_ARRAY => {
            let vals: Vec<serde_json::Value> =
                serde_json::from_str(json).map_err(|e| bad(e.to_string()))?;
            AttributeValue::FloatArray(
                vals.iter()
                    .map(|v| float_from_json(v).ok_or_else(|| bad(v.to_string())))
                    .collect::<Result<_>>()?,
            )
        }
        k => return Err(bad(format!("unknown kind {}", k))),
    })
}

/// JSON form of a single attribute (used inside events and links).
#[derive(Serialize, Deserialize)]
struct AttrJson {
    k: String,
    t: u8,
    v: serde_json::Value,
}

fn attr_to_json(key: &str, value: &AttributeValue) -> AttrJson {
    let (t, v) = match value {
        AttributeValue::String(s) => (attr_kind::STRING, serde_json::json!(s)),
        AttributeValue::Int(i) => (attr_kind::INT, serde_json::json!(i)),
        AttributeValue::Float(f) => (attr_kind::FLOAT, float_to_json(*f)),
        AttributeValue::Bool(b) => (attr_kind::BOOL, serde_json::json!(b)),
        AttributeValue::StringArray(_) => (attr_kind::STRING_ARRAY, serde_json::Value::Null),
        AttributeValue::IntArray(_) => (attr_kind::INT_ARRAY, serde_json::Value::Null),
        AttributeValue::FloatArray(_) => (attr_kind::FLOAT_ARRAY, serde_json::Value::Null),
        AttributeValue::BoolArray(_) => (attr_kind::BOOL_ARRAY, serde_json::Value::Null),
    };
    let v = if t >= attr_kind::STRING_ARRAY {
        serde_json::Value::String(array_to_json(value).unwrap_or_default())
    } else {
        v
    };
    AttrJson {
        k: key.to_string(),
        t,
        v,
    }
}

fn attr_from_json(a: AttrJson) -> Result<(String, AttributeValue)> {
    let bad = || Error::Serialization(format!("invalid attribute '{}' in events/links", a.k));
    let value = match a.t {
        attr_kind::STRING => AttributeValue::String(a.v.as_str().ok_or_else(bad)?.to_string()),
        attr_kind::INT => AttributeValue::Int(a.v.as_i64().ok_or_else(bad)?),
        attr_kind::FLOAT => AttributeValue::Float(float_from_json(&a.v).ok_or_else(bad)?),
        attr_kind::BOOL => AttributeValue::Bool(a.v.as_bool().ok_or_else(bad)?),
        t => array_from_json(t, a.v.as_str().ok_or_else(bad)?)?,
    };
    Ok((a.k, value))
}

fn attrs_to_json(attrs: &HashMap<String, AttributeValue>) -> Vec<AttrJson> {
    let mut keys: Vec<&String> = attrs.keys().collect();
    keys.sort();
    keys.into_iter()
        .map(|k| attr_to_json(k, &attrs[k]))
        .collect()
}

fn attrs_from_json(attrs: Vec<AttrJson>) -> Result<HashMap<String, AttributeValue>> {
    attrs.into_iter().map(attr_from_json).collect()
}

#[derive(Serialize, Deserialize)]
struct EventJson {
    name: String,
    time_unix_nano: i64,
    #[serde(default)]
    attributes: Vec<AttrJson>,
}

#[derive(Serialize, Deserialize)]
struct LinkJson {
    trace_id: String,
    span_id: String,
    #[serde(default)]
    trace_flags: u8,
    #[serde(default)]
    trace_state: String,
    #[serde(default)]
    attributes: Vec<AttrJson>,
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0xf) as usize] as char);
    }
    s
}

fn hex_decode<const N: usize>(s: &str) -> Result<[u8; N]> {
    let err = || Error::Serialization(format!("invalid hex id '{}'", s));
    if s.len() != N * 2 {
        return Err(err());
    }
    let mut out = [0u8; N];
    for (i, chunk) in s.as_bytes().chunks(2).enumerate() {
        let c = std::str::from_utf8(chunk).map_err(|_| err())?;
        out[i] = u8::from_str_radix(c, 16).map_err(|_| err())?;
    }
    Ok(out)
}

fn events_to_json(events: &[SpanEvent]) -> Result<Option<String>> {
    if events.is_empty() {
        return Ok(None);
    }
    let v: Vec<EventJson> = events
        .iter()
        .map(|e| {
            Ok(EventJson {
                name: e.name.clone(),
                time_unix_nano: ts_to_ns(&e.timestamp)?,
                attributes: attrs_to_json(&e.attributes),
            })
        })
        .collect::<Result<_>>()?;
    serde_json::to_string(&v)
        .map(Some)
        .map_err(|e| Error::Serialization(e.to_string()))
}

fn events_from_json(json: &str) -> Result<Vec<SpanEvent>> {
    let v: Vec<EventJson> =
        serde_json::from_str(json).map_err(|e| Error::Serialization(format!("events: {}", e)))?;
    v.into_iter()
        .map(|e| {
            Ok(SpanEvent {
                name: e.name,
                timestamp: ns_to_ts(e.time_unix_nano),
                attributes: attrs_from_json(e.attributes)?,
            })
        })
        .collect()
}

fn links_to_json(links: &[SpanLink]) -> Result<Option<String>> {
    if links.is_empty() {
        return Ok(None);
    }
    let v: Vec<LinkJson> = links
        .iter()
        .map(|l| LinkJson {
            trace_id: hex_encode(l.context.trace_id.as_bytes()),
            span_id: hex_encode(l.context.span_id.as_bytes()),
            trace_flags: l.context.trace_flags,
            trace_state: l.context.trace_state.clone(),
            attributes: attrs_to_json(&l.attributes),
        })
        .collect();
    serde_json::to_string(&v)
        .map(Some)
        .map_err(|e| Error::Serialization(e.to_string()))
}

fn links_from_json(json: &str) -> Result<Vec<SpanLink>> {
    let v: Vec<LinkJson> =
        serde_json::from_str(json).map_err(|e| Error::Serialization(format!("links: {}", e)))?;
    v.into_iter()
        .map(|l| {
            Ok(SpanLink {
                context: SpanContext {
                    trace_id: TraceId::from_bytes(hex_decode::<16>(&l.trace_id)?),
                    span_id: SpanId::from_bytes(hex_decode::<8>(&l.span_id)?),
                    trace_flags: l.trace_flags,
                    trace_state: l.trace_state,
                },
                attributes: attrs_from_json(l.attributes)?,
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Encode
// ---------------------------------------------------------------------------

/// Columnar builder for `List<Struct{key, kind, s, i, f, b, arr_json}>`.
#[derive(Default)]
struct AttrListBuilder {
    offsets: Vec<usize>,
    key: Vec<String>,
    kind: Vec<u8>,
    s: Vec<Option<String>>,
    i: Vec<Option<i64>>,
    f: Vec<Option<f64>>,
    b: Vec<Option<bool>>,
    arr: Vec<Option<String>>,
}

impl AttrListBuilder {
    /// Append one row; keys are written in sorted order for determinism.
    fn push_row<'a>(&mut self, entries: impl Iterator<Item = (&'a String, &'a AttributeValue)>) {
        let mut entries: Vec<_> = entries.collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        self.offsets.push(entries.len());
        for (k, v) in entries {
            self.key.push(k.clone());
            let (kind, s, i, f, b, arr) = match v {
                AttributeValue::String(x) => {
                    (attr_kind::STRING, Some(x.clone()), None, None, None, None)
                }
                AttributeValue::Int(x) => (attr_kind::INT, None, Some(*x), None, None, None),
                AttributeValue::Float(x) => (attr_kind::FLOAT, None, None, Some(*x), None, None),
                AttributeValue::Bool(x) => (attr_kind::BOOL, None, None, None, Some(*x), None),
                AttributeValue::StringArray(_) => (
                    attr_kind::STRING_ARRAY,
                    None,
                    None,
                    None,
                    None,
                    array_to_json(v),
                ),
                AttributeValue::IntArray(_) => (
                    attr_kind::INT_ARRAY,
                    None,
                    None,
                    None,
                    None,
                    array_to_json(v),
                ),
                AttributeValue::FloatArray(_) => (
                    attr_kind::FLOAT_ARRAY,
                    None,
                    None,
                    None,
                    None,
                    array_to_json(v),
                ),
                AttributeValue::BoolArray(_) => (
                    attr_kind::BOOL_ARRAY,
                    None,
                    None,
                    None,
                    None,
                    array_to_json(v),
                ),
            };
            self.kind.push(kind);
            self.s.push(s);
            self.i.push(i);
            self.f.push(f);
            self.b.push(b);
            self.arr.push(arr);
        }
    }

    fn finish(self) -> ArrayRef {
        let fields = attr_struct_fields();
        let children: Vec<ArrayRef> = vec![
            Arc::new(StringArray::from(self.key)),
            Arc::new(UInt8Array::from(self.kind)),
            Arc::new(StringArray::from(self.s)),
            Arc::new(Int64Array::from(self.i)),
            Arc::new(Float64Array::from(self.f)),
            Arc::new(BooleanArray::from(self.b)),
            Arc::new(StringArray::from(self.arr)),
        ];
        let values = StructArray::new(fields.clone(), children, None);
        Arc::new(ListArray::new(
            list_item_field(fields),
            OffsetBuffer::from_lengths(self.offsets),
            Arc::new(values),
            None,
        ))
    }
}

#[derive(Default)]
struct MediaListBuilder {
    offsets: Vec<usize>,
    direction: Vec<u8>,
    modality: Vec<u8>,
    mime: Vec<String>,
    size_bytes: Vec<Option<u64>>,
    sha256: Vec<Option<[u8; 32]>>,
    blob_key: Vec<Option<String>>,
    width: Vec<Option<u32>>,
    height: Vec<Option<u32>>,
    duration_ms: Vec<Option<u64>>,
}

impl MediaListBuilder {
    fn push_row(&mut self, media: &[MediaRef]) {
        self.offsets.push(media.len());
        for m in media {
            self.direction.push(m.direction.as_u8());
            self.modality.push(m.effective_modality().as_u8());
            self.mime.push(m.mime.clone());
            self.size_bytes.push(m.size_bytes);
            self.sha256.push(m.sha256_bytes());
            self.blob_key.push(m.blob_key.clone());
            self.width.push(m.width);
            self.height.push(m.height);
            self.duration_ms.push(m.duration_ms);
        }
    }

    fn finish(self) -> Result<ArrayRef> {
        let fields = media_struct_fields();
        let sha = FixedSizeBinaryArray::try_from_sparse_iter_with_size(
            self.sha256.iter().map(|o| o.as_ref().map(|b| b.as_slice())),
            32,
        )
        .map_err(|e| Error::Serialization(e.to_string()))?;
        let children: Vec<ArrayRef> = vec![
            Arc::new(UInt8Array::from(self.direction)),
            Arc::new(UInt8Array::from(self.modality)),
            Arc::new(StringArray::from(self.mime)),
            Arc::new(UInt64Array::from(self.size_bytes)),
            Arc::new(sha),
            Arc::new(StringArray::from(self.blob_key)),
            Arc::new(UInt32Array::from(self.width)),
            Arc::new(UInt32Array::from(self.height)),
            Arc::new(UInt64Array::from(self.duration_ms)),
        ];
        let values = StructArray::new(fields.clone(), children, None);
        Ok(Arc::new(ListArray::new(
            list_item_field(fields),
            OffsetBuffer::from_lengths(self.offsets),
            Arc::new(values),
            None,
        )))
    }
}

/// Split a trace id into its big-endian `(hi, lo)` halves.
pub fn trace_id_to_u64s(id: &TraceId) -> (u64, u64) {
    let b = id.as_bytes();
    let mut hi = [0u8; 8];
    let mut lo = [0u8; 8];
    hi.copy_from_slice(&b[..8]);
    lo.copy_from_slice(&b[8..]);
    (u64::from_be_bytes(hi), u64::from_be_bytes(lo))
}

/// Rebuild a trace id from its big-endian halves.
pub fn trace_id_from_u64s(hi: u64, lo: u64) -> TraceId {
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&hi.to_be_bytes());
    b[8..].copy_from_slice(&lo.to_be_bytes());
    TraceId::from_bytes(b)
}

/// A span id as a big-endian `u64`.
pub fn span_id_to_u64(id: &SpanId) -> u64 {
    u64::from_be_bytes(*id.as_bytes())
}

/// Rebuild a span id from its big-endian `u64`.
pub fn span_id_from_u64(v: u64) -> SpanId {
    SpanId::from_bytes(v.to_be_bytes())
}

/// Convert spans to a record batch (row order is preserved).
pub fn spans_to_record_batch(spans: &[Span]) -> Result<RecordBatch> {
    let n = spans.len();
    let mut trace_hi = Vec::with_capacity(n);
    let mut trace_lo = Vec::with_capacity(n);
    let mut span_id = Vec::with_capacity(n);
    let mut parent = Vec::with_capacity(n);
    let mut flags = Vec::with_capacity(n);
    let mut state = Vec::with_capacity(n);
    let mut project = Vec::with_capacity(n);
    let mut service = Vec::with_capacity(n);
    let mut name = Vec::with_capacity(n);
    let mut kind = Vec::with_capacity(n);
    let mut status = Vec::with_capacity(n);
    let mut status_msg = Vec::with_capacity(n);
    let mut start = Vec::with_capacity(n);
    let mut end = Vec::with_capacity(n);
    let mut duration = Vec::with_capacity(n);
    let mut dedicated_str: Vec<Vec<Option<String>>> =
        (0..3).map(|_| Vec::with_capacity(n)).collect();
    let mut dedicated_int: Vec<Vec<Option<i64>>> = (0..2).map(|_| Vec::with_capacity(n)).collect();
    let mut attrs = AttrListBuilder::default();
    let mut res_attrs = AttrListBuilder::default();
    let mut events = Vec::with_capacity(n);
    let mut links = Vec::with_capacity(n);
    let mut modality = Vec::with_capacity(n);
    let mut media_list = MediaListBuilder::default();

    for span in spans {
        let (hi, lo) = trace_id_to_u64s(&span.context.trace_id);
        trace_hi.push(hi);
        trace_lo.push(lo);
        span_id.push(span_id_to_u64(&span.context.span_id));
        parent.push(span.parent_span_id.as_ref().map(span_id_to_u64));
        flags.push(span.context.trace_flags);
        state.push(span.context.trace_state.clone());
        project.push(span.project.clone());
        name.push(span.name.clone());
        kind.push(kind_to_u8(span.kind));
        status.push(status_code(&span.status));
        status_msg.push(match &span.status {
            SpanStatus::Error { message } => Some(message.clone()),
            _ => None,
        });
        let s = ts_to_ns(&span.start_time)?;
        let e = ts_to_ns(&span.end_time)?;
        start.push(s);
        end.push(e);
        duration.push(e.saturating_sub(s));

        // Dedicated columns: move typed values out of the attribute list.
        let mut moved: Vec<&str> = Vec::new();
        let (mut si, mut ii) = (0, 0);
        for (key, _col, is_int) in DEDICATED_ATTRIBUTES {
            let value = span.attributes.get(*key);
            if *is_int {
                match value {
                    Some(AttributeValue::Int(v)) => {
                        dedicated_int[ii].push(Some(*v));
                        moved.push(key);
                    }
                    _ => dedicated_int[ii].push(None),
                }
                ii += 1;
            } else {
                match value {
                    Some(AttributeValue::String(v)) => {
                        dedicated_str[si].push(Some(v.clone()));
                        moved.push(key);
                    }
                    _ => dedicated_str[si].push(None),
                }
                si += 1;
            }
        }
        attrs.push_row(
            span.attributes
                .iter()
                .filter(|(k, _)| !moved.contains(&k.as_str())),
        );

        match span.resource.attributes.get(SERVICE_NAME_KEY) {
            Some(AttributeValue::String(svc)) => {
                service.push(Some(svc.clone()));
                res_attrs.push_row(
                    span.resource
                        .attributes
                        .iter()
                        .filter(|(k, _)| k.as_str() != SERVICE_NAME_KEY),
                );
            }
            _ => {
                service.push(None);
                res_attrs.push_row(span.resource.attributes.iter());
            }
        }

        events.push(events_to_json(&span.events)?);
        links.push(links_to_json(&span.links)?);

        let media = media::span_media(span);
        modality.push(media::modality_of(&media).as_u8());
        media_list.push_row(&media);
    }

    // Dedicated column order follows DEDICATED_ATTRIBUTES: str, str, int, int, str.
    let mut ds = dedicated_str.into_iter();
    let mut di = dedicated_int.into_iter();
    let req_model = ds.next().unwrap_or_default();
    let resp_model = ds.next().unwrap_or_default();
    let err_msg = ds.next().unwrap_or_default();
    let in_tok = di.next().unwrap_or_default();
    let out_tok = di.next().unwrap_or_default();

    let columns: Vec<ArrayRef> = vec![
        Arc::new(UInt64Array::from(trace_hi)),
        Arc::new(UInt64Array::from(trace_lo)),
        Arc::new(UInt64Array::from(span_id)),
        Arc::new(UInt64Array::from(parent)),
        Arc::new(UInt8Array::from(flags)),
        Arc::new(StringArray::from(state)),
        Arc::new(StringArray::from(project)),
        Arc::new(StringArray::from(service)),
        Arc::new(StringArray::from(name)),
        Arc::new(UInt8Array::from(kind)),
        Arc::new(UInt8Array::from(status)),
        Arc::new(StringArray::from(status_msg)),
        Arc::new(TimestampNanosecondArray::from(start).with_timezone("UTC")),
        Arc::new(TimestampNanosecondArray::from(end).with_timezone("UTC")),
        Arc::new(Int64Array::from(duration)),
        Arc::new(StringArray::from(req_model)),
        Arc::new(StringArray::from(resp_model)),
        Arc::new(Int64Array::from(in_tok)),
        Arc::new(Int64Array::from(out_tok)),
        Arc::new(StringArray::from(err_msg)),
        attrs.finish(),
        res_attrs.finish(),
        Arc::new(StringArray::from(events)),
        Arc::new(StringArray::from(links)),
        Arc::new(UInt8Array::from(modality)),
        media_list.finish()?,
    ];

    RecordBatch::try_new_with_options(
        span_schema(),
        columns,
        &RecordBatchOptions::new().with_row_count(Some(n)),
    )
    .map_err(|e| Error::Serialization(format!("building span record batch: {}", e)))
}

// ---------------------------------------------------------------------------
// Decode
// ---------------------------------------------------------------------------

fn corrupt(msg: impl Into<String>) -> Error {
    Error::Serialization(format!("invalid span batch: {}", msg.into()))
}

fn opt_col<'a>(batch: &'a RecordBatch, name: &str) -> Option<&'a ArrayRef> {
    batch.column_by_name(name)
}

fn u64_col<'a>(batch: &'a RecordBatch, name: &str) -> Result<Option<&'a UInt64Array>> {
    match opt_col(batch, name) {
        None => Ok(None),
        Some(a) => a
            .as_primitive_opt::<arrow::datatypes::UInt64Type>()
            .map(Some)
            .ok_or_else(|| corrupt(format!("{} is not UInt64", name))),
    }
}

fn str_col<'a>(batch: &'a RecordBatch, name: &str) -> Result<Option<&'a StringArray>> {
    match opt_col(batch, name) {
        None => Ok(None),
        Some(a) => a
            .as_string_opt::<i32>()
            .map(Some)
            .ok_or_else(|| corrupt(format!("{} is not Utf8", name))),
    }
}

fn u8_col<'a>(batch: &'a RecordBatch, name: &str) -> Result<Option<&'a UInt8Array>> {
    match opt_col(batch, name) {
        None => Ok(None),
        Some(a) => a
            .as_primitive_opt::<arrow::datatypes::UInt8Type>()
            .map(Some)
            .ok_or_else(|| corrupt(format!("{} is not UInt8", name))),
    }
}

fn i64_col<'a>(batch: &'a RecordBatch, name: &str) -> Result<Option<&'a Int64Array>> {
    match opt_col(batch, name) {
        None => Ok(None),
        Some(a) => a
            .as_primitive_opt::<Int64Type>()
            .map(Some)
            .ok_or_else(|| corrupt(format!("{} is not Int64", name))),
    }
}

fn ts_col<'a>(batch: &'a RecordBatch, name: &str) -> Result<Option<&'a TimestampNanosecondArray>> {
    match opt_col(batch, name) {
        None => Ok(None),
        Some(a) => a
            .as_primitive_opt::<arrow::datatypes::TimestampNanosecondType>()
            .map(Some)
            .ok_or_else(|| corrupt(format!("{} is not Timestamp(ns)", name))),
    }
}

fn get_str(a: Option<&StringArray>, i: usize) -> Option<String> {
    a.and_then(|a| (!a.is_null(i)).then(|| a.value(i).to_string()))
}

/// Decoded view over an attribute list column.
struct AttrListReader<'a> {
    list: &'a ListArray,
    key: &'a StringArray,
    kind: &'a UInt8Array,
    s: &'a StringArray,
    i: &'a Int64Array,
    f: &'a Float64Array,
    b: &'a BooleanArray,
    arr: &'a StringArray,
}

impl<'a> AttrListReader<'a> {
    fn new(batch: &'a RecordBatch, name: &str) -> Result<Option<Self>> {
        let Some(a) = opt_col(batch, name) else {
            return Ok(None);
        };
        let list = a
            .as_list_opt::<i32>()
            .ok_or_else(|| corrupt(format!("{} is not a List", name)))?;
        let st = list
            .values()
            .as_struct_opt()
            .ok_or_else(|| corrupt(format!("{} items are not Struct", name)))?;
        let field = |n: &str| {
            st.column_by_name(n)
                .ok_or_else(|| corrupt(format!("{}.{} missing", name, n)))
        };
        Ok(Some(Self {
            list,
            key: field("key")?
                .as_string_opt::<i32>()
                .ok_or_else(|| corrupt("key"))?,
            kind: field("kind")?
                .as_primitive_opt::<arrow::datatypes::UInt8Type>()
                .ok_or_else(|| corrupt("kind"))?,
            s: field("s")?
                .as_string_opt::<i32>()
                .ok_or_else(|| corrupt("s"))?,
            i: field("i")?
                .as_primitive_opt::<Int64Type>()
                .ok_or_else(|| corrupt("i"))?,
            f: field("f")?
                .as_primitive_opt::<arrow::datatypes::Float64Type>()
                .ok_or_else(|| corrupt("f"))?,
            b: field("b")?.as_boolean_opt().ok_or_else(|| corrupt("b"))?,
            arr: field("arr_json")?
                .as_string_opt::<i32>()
                .ok_or_else(|| corrupt("arr_json"))?,
        }))
    }

    fn row(&self, row: usize, out: &mut HashMap<String, AttributeValue>) -> Result<()> {
        let offsets = self.list.value_offsets();
        let (start, end) = (offsets[row] as usize, offsets[row + 1] as usize);
        out.reserve(end - start);
        for j in start..end {
            let kind = self.kind.value(j);
            let missing = || corrupt(format!("attribute value missing for kind {}", kind));
            let value = match kind {
                attr_kind::STRING => {
                    if self.s.is_null(j) {
                        return Err(missing());
                    }
                    AttributeValue::String(self.s.value(j).to_string())
                }
                attr_kind::INT => {
                    if self.i.is_null(j) {
                        return Err(missing());
                    }
                    AttributeValue::Int(self.i.value(j))
                }
                attr_kind::FLOAT => {
                    if self.f.is_null(j) {
                        return Err(missing());
                    }
                    AttributeValue::Float(self.f.value(j))
                }
                attr_kind::BOOL => {
                    if self.b.is_null(j) {
                        return Err(missing());
                    }
                    AttributeValue::Bool(self.b.value(j))
                }
                k => {
                    if self.arr.is_null(j) {
                        return Err(missing());
                    }
                    array_from_json(k, self.arr.value(j))?
                }
            };
            out.insert(self.key.value(j).to_string(), value);
        }
        Ok(())
    }
}

/// Convert a record batch back into spans.
///
/// Missing columns (projected batches) decode to empty/default values; the
/// id and time columns default to zero when absent.
pub fn record_batch_to_spans(batch: &RecordBatch) -> Result<Vec<Span>> {
    let n = batch.num_rows();
    let trace_hi = u64_col(batch, col::TRACE_ID_HI)?;
    let trace_lo = u64_col(batch, col::TRACE_ID_LO)?;
    let span_id = u64_col(batch, col::SPAN_ID)?;
    let parent = u64_col(batch, col::PARENT_SPAN_ID)?;
    let flags = u8_col(batch, col::TRACE_FLAGS)?;
    let state = str_col(batch, col::TRACE_STATE)?;
    let project = str_col(batch, col::PROJECT)?;
    let service = str_col(batch, col::SERVICE_NAME)?;
    let name = str_col(batch, col::NAME)?;
    let kind = u8_col(batch, col::KIND)?;
    let status = u8_col(batch, col::STATUS_CODE)?;
    let status_msg = str_col(batch, col::STATUS_MESSAGE)?;
    let start = ts_col(batch, col::START_TIME_NS)?;
    let end = ts_col(batch, col::END_TIME_NS)?;
    let req_model = str_col(batch, col::GEN_AI_REQUEST_MODEL)?;
    let resp_model = str_col(batch, col::GEN_AI_RESPONSE_MODEL)?;
    let in_tok = i64_col(batch, col::GEN_AI_INPUT_TOKENS)?;
    let out_tok = i64_col(batch, col::GEN_AI_OUTPUT_TOKENS)?;
    let err_msg = str_col(batch, col::ERROR_MESSAGE)?;
    let attrs = AttrListReader::new(batch, col::ATTRIBUTES)?;
    let res_attrs = AttrListReader::new(batch, col::RESOURCE_ATTRIBUTES)?;
    let events = str_col(batch, col::EVENTS)?;
    let links = str_col(batch, col::LINKS)?;

    let u64_at = |a: Option<&UInt64Array>, i: usize| a.map(|a| a.value(i)).unwrap_or(0);

    let mut spans = Vec::with_capacity(n);
    for i in 0..n {
        let mut attributes = HashMap::new();
        if let Some(a) = &attrs {
            a.row(i, &mut attributes)?;
        }
        // Put dedicated columns back into the attribute map.
        for (key, v) in [
            ("gen_ai.request.model", get_str(req_model, i)),
            ("gen_ai.response.model", get_str(resp_model, i)),
            ("error.message", get_str(err_msg, i)),
        ] {
            if let Some(v) = v {
                attributes.insert(key.to_string(), AttributeValue::String(v));
            }
        }
        for (key, a) in [
            ("gen_ai.usage.input_tokens", in_tok),
            ("gen_ai.usage.output_tokens", out_tok),
        ] {
            if let Some(a) = a {
                if !a.is_null(i) {
                    attributes.insert(key.to_string(), AttributeValue::Int(a.value(i)));
                }
            }
        }

        let mut resource = Resource::default();
        if let Some(a) = &res_attrs {
            a.row(i, &mut resource.attributes)?;
        }
        if let Some(svc) = get_str(service, i) {
            resource
                .attributes
                .insert(SERVICE_NAME_KEY.to_string(), AttributeValue::String(svc));
        }

        let status = match status.map(|a| a.value(i)).unwrap_or(0) {
            1 => SpanStatus::Ok,
            2 => SpanStatus::Error {
                message: get_str(status_msg, i).unwrap_or_default(),
            },
            _ => SpanStatus::Unset,
        };

        let parent_span_id = match parent {
            Some(p) if !p.is_null(i) => Some(span_id_from_u64(p.value(i))),
            _ => None,
        };

        spans.push(Span {
            context: SpanContext {
                trace_id: trace_id_from_u64s(u64_at(trace_hi, i), u64_at(trace_lo, i)),
                span_id: span_id_from_u64(u64_at(span_id, i)),
                trace_flags: flags.map(|a| a.value(i)).unwrap_or(0),
                trace_state: get_str(state, i).unwrap_or_default(),
            },
            parent_span_id,
            name: get_str(name, i).unwrap_or_default(),
            kind: kind_from_u8(kind.map(|a| a.value(i)).unwrap_or(1)),
            start_time: ns_to_ts(start.map(|a| a.value(i)).unwrap_or(0)),
            end_time: ns_to_ts(end.map(|a| a.value(i)).unwrap_or(0)),
            attributes,
            events: match get_str(events, i) {
                Some(j) => events_from_json(&j)?,
                None => Vec::new(),
            },
            links: match get_str(links, i) {
                Some(j) => links_from_json(&j)?,
                None => Vec::new(),
            },
            status,
            resource,
            project: get_str(project, i).unwrap_or_default(),
        });
    }
    Ok(spans)
}

// ---------------------------------------------------------------------------
// Storage (Vortex) schema
// ---------------------------------------------------------------------------

/// Physical layout of the id columns inside a v2 file.
///
/// - [`IdLayout::Integer`] (format minor 1, written): `trace_id_hi`,
///   `trace_id_lo`, `span_id` as `UInt64`, `parent_span_id` as nullable
///   `UInt64` (big-endian halves of the id bytes). Vortex keeps zone maps
///   (min/max) for them, so id equality prunes chunks and compares integers.
/// - [`IdLayout::LegacyBinary`] (format minor 0, read-only): `trace_id`,
///   `span_id`, `parent_span_id` as `Binary` holding the raw 16/8 bytes.
///
/// Readers detect the layout from the file schema (field names), so no
/// metadata read is needed before a scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdLayout {
    Integer,
    LegacyBinary,
}

/// Format minor version written by this build (see [`IdLayout`]).
pub const FORMAT_MINOR_INTEGER_IDS: u32 = 1;

impl IdLayout {
    /// Detect the layout from the field names of a file's top-level schema.
    pub fn detect<'a>(mut names: impl Iterator<Item = &'a str>) -> Self {
        if names.any(|n| n == col::LEGACY_TRACE_ID) {
            IdLayout::LegacyBinary
        } else {
            IdLayout::Integer
        }
    }

    /// The format minor version that uses this layout.
    pub fn format_minor(self) -> u32 {
        match self {
            IdLayout::Integer => FORMAT_MINOR_INTEGER_IDS,
            IdLayout::LegacyBinary => 0,
        }
    }

    /// The layout written by format minor `minor`.
    pub fn for_minor(minor: u32) -> Self {
        if minor >= FORMAT_MINOR_INTEGER_IDS {
            IdLayout::Integer
        } else {
            IdLayout::LegacyBinary
        }
    }

    /// Physical columns to read so that `logical` columns can be rebuilt
    /// (order preserved, duplicates and unknown names removed).
    pub fn physical_columns(self, logical: &[&str]) -> Vec<String> {
        let mut out: Vec<String> = Vec::with_capacity(logical.len());
        for name in logical {
            let physical = match (self, *name) {
                (IdLayout::LegacyBinary, col::TRACE_ID_HI | col::TRACE_ID_LO) => {
                    col::LEGACY_TRACE_ID
                }
                (_, other) => other,
            };
            if span_schema().field_with_name(name).is_ok() && !out.iter().any(|c| c == physical) {
                out.push(physical.to_string());
            }
        }
        out
    }

    /// Physical (stored) schema restricted to `columns` (physical names).
    pub fn schema_for(self, columns: &[&str]) -> Result<SchemaRef> {
        let full = match self {
            IdLayout::Integer => storage_schema(),
            IdLayout::LegacyBinary => legacy_storage_schema(),
        };
        let fields = columns
            .iter()
            .map(|c| {
                full.field_with_name(c)
                    .cloned()
                    .map_err(|_| corrupt(format!("unknown column {}", c)))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Arc::new(Schema::new(fields)))
    }
}

/// Replace `FixedSizeBinary` with `Binary`, recursively.
///
/// Vortex 0.96 has no Arrow `FixedSizeBinary` import/export, so media hashes
/// are stored as `Binary` inside the Vortex file and cast back on read.
fn storage_type(dt: &DataType) -> DataType {
    match dt {
        DataType::FixedSizeBinary(_) => DataType::Binary,
        DataType::List(f) => DataType::List(Arc::new(storage_field(f))),
        DataType::Struct(fields) => DataType::Struct(
            fields
                .iter()
                .map(|f| storage_field(f))
                .collect::<Vec<_>>()
                .into(),
        ),
        other => other.clone(),
    }
}

fn storage_field(f: &Field) -> Field {
    Field::new(f.name(), storage_type(f.data_type()), f.is_nullable())
}

/// Schema of a span batch as stored in Vortex ([`IdLayout::Integer`]).
pub fn storage_schema() -> SchemaRef {
    static SCHEMA: OnceLock<SchemaRef> = OnceLock::new();
    SCHEMA
        .get_or_init(|| {
            Arc::new(Schema::new(
                span_schema()
                    .fields()
                    .iter()
                    .map(|f| storage_field(f))
                    .collect::<Vec<_>>(),
            ))
        })
        .clone()
}

/// Schema of files written with [`IdLayout::LegacyBinary`] (format minor 0).
pub fn legacy_storage_schema() -> SchemaRef {
    static SCHEMA: OnceLock<SchemaRef> = OnceLock::new();
    SCHEMA
        .get_or_init(|| {
            let mut fields = vec![
                Field::new(col::LEGACY_TRACE_ID, DataType::Binary, false),
                Field::new(col::SPAN_ID, DataType::Binary, false),
                Field::new(col::PARENT_SPAN_ID, DataType::Binary, true),
            ];
            fields.extend(
                storage_schema()
                    .fields()
                    .iter()
                    .filter(|f| {
                        !matches!(
                            f.name().as_str(),
                            col::TRACE_ID_HI
                                | col::TRACE_ID_LO
                                | col::SPAN_ID
                                | col::PARENT_SPAN_ID
                        )
                    })
                    .map(|f| f.as_ref().clone()),
            );
            Arc::new(Schema::new(fields))
        })
        .clone()
}

/// Storage schema restricted to `columns` (in the given order).
pub fn storage_schema_for(columns: &[&str]) -> Result<SchemaRef> {
    IdLayout::Integer.schema_for(columns)
}

fn cast_column(name: &str, column: &ArrayRef, want: &DataType) -> Result<ArrayRef> {
    if column.data_type() == want {
        Ok(column.clone())
    } else {
        arrow::compute::cast(column, want).map_err(|e| corrupt(format!("cast {}: {}", name, e)))
    }
}

fn cast_batch(batch: &RecordBatch, target: &Schema) -> Result<RecordBatch> {
    let mut fields = Vec::with_capacity(batch.num_columns());
    let mut columns = Vec::with_capacity(batch.num_columns());
    for (field, column) in batch.schema().fields().iter().zip(batch.columns()) {
        let want = target
            .field_with_name(field.name())
            .map(|f| f.data_type().clone())
            .unwrap_or_else(|_| field.data_type().clone());
        columns.push(cast_column(field.name(), column, &want)?);
        fields.push(Field::new(field.name(), want, field.is_nullable()));
    }
    new_batch(fields, columns, batch.num_rows())
}

fn new_batch(fields: Vec<Field>, columns: Vec<ArrayRef>, rows: usize) -> Result<RecordBatch> {
    RecordBatch::try_new_with_options(
        Arc::new(Schema::new(fields)),
        columns,
        &RecordBatchOptions::new().with_row_count(Some(rows)),
    )
    .map_err(|e| corrupt(e.to_string()))
}

/// Convert a logical span batch into its storage form ([`IdLayout::Integer`]).
pub fn to_storage_batch(batch: &RecordBatch) -> Result<RecordBatch> {
    cast_batch(batch, &storage_schema())
}

/// Convert a logical span batch into the legacy binary-id storage form.
///
/// Only used to produce format-minor-0 fixtures for compatibility tests.
#[doc(hidden)]
pub fn to_legacy_storage_batch(batch: &RecordBatch) -> Result<RecordBatch> {
    let n = batch.num_rows();
    let hi = u64_col(batch, col::TRACE_ID_HI)?.ok_or_else(|| corrupt("missing trace_id_hi"))?;
    let lo = u64_col(batch, col::TRACE_ID_LO)?.ok_or_else(|| corrupt("missing trace_id_lo"))?;
    let trace: BinaryArray = (0..n)
        .map(|i| {
            Some(
                trace_id_from_u64s(hi.value(i), lo.value(i))
                    .as_bytes()
                    .to_vec(),
            )
        })
        .collect();
    let to_bin = |a: &UInt64Array| -> BinaryArray {
        (0..n)
            .map(|i| (!a.is_null(i)).then(|| a.value(i).to_be_bytes().to_vec()))
            .collect()
    };
    let span = u64_col(batch, col::SPAN_ID)?.ok_or_else(|| corrupt("missing span_id"))?;
    let parent =
        u64_col(batch, col::PARENT_SPAN_ID)?.ok_or_else(|| corrupt("missing parent_span_id"))?;
    let legacy = legacy_storage_schema();
    let mut columns: Vec<ArrayRef> = vec![
        Arc::new(trace),
        Arc::new(to_bin(span)),
        Arc::new(to_bin(parent)),
    ];
    for field in legacy.fields().iter().skip(3) {
        let column = opt_col(batch, field.name())
            .ok_or_else(|| corrupt(format!("missing {}", field.name())))?;
        columns.push(cast_column(field.name(), column, field.data_type())?);
    }
    RecordBatch::try_new_with_options(
        legacy,
        columns,
        &RecordBatchOptions::new().with_row_count(Some(n)),
    )
    .map_err(|e| corrupt(e.to_string()))
}

fn binary_to_u64(name: &str, a: &ArrayRef) -> Result<UInt64Array> {
    let a = a
        .as_binary_opt::<i32>()
        .ok_or_else(|| corrupt(format!("{} is not Binary", name)))?;
    (0..a.len())
        .map(|i| {
            if a.is_null(i) {
                return Ok(None);
            }
            let bytes: [u8; 8] = a
                .value(i)
                .try_into()
                .map_err(|_| corrupt(format!("{} width", name)))?;
            Ok(Some(u64::from_be_bytes(bytes)))
        })
        .collect()
}

/// Convert a (possibly projected) storage batch of either [`IdLayout`] back to
/// the logical schema. Legacy `Binary` ids become `UInt64` columns; a legacy
/// `trace_id` column becomes `trace_id_hi` + `trace_id_lo`.
pub fn from_storage_batch(batch: &RecordBatch) -> Result<RecordBatch> {
    let logical = span_schema();
    let n = batch.num_rows();
    let mut fields = Vec::with_capacity(batch.num_columns() + 1);
    let mut columns: Vec<ArrayRef> = Vec::with_capacity(batch.num_columns() + 1);
    for (field, column) in batch.schema().fields().iter().zip(batch.columns()) {
        let name = field.name().as_str();
        match (name, column.data_type()) {
            (col::LEGACY_TRACE_ID, DataType::Binary) => {
                let a = column.as_binary::<i32>();
                let mut hi = Vec::with_capacity(n);
                let mut lo = Vec::with_capacity(n);
                for i in 0..n {
                    let bytes: [u8; 16] = a
                        .value(i)
                        .try_into()
                        .map_err(|_| corrupt("trace_id width"))?;
                    let (h, l) = trace_id_to_u64s(&TraceId::from_bytes(bytes));
                    hi.push(h);
                    lo.push(l);
                }
                fields.push(Field::new(col::TRACE_ID_HI, DataType::UInt64, false));
                columns.push(Arc::new(UInt64Array::from(hi)));
                fields.push(Field::new(col::TRACE_ID_LO, DataType::UInt64, false));
                columns.push(Arc::new(UInt64Array::from(lo)));
            }
            (col::SPAN_ID | col::PARENT_SPAN_ID, DataType::Binary) => {
                fields.push(Field::new(name, DataType::UInt64, field.is_nullable()));
                columns.push(Arc::new(binary_to_u64(name, column)?));
            }
            _ => {
                let want = logical
                    .field_with_name(name)
                    .map(|f| f.data_type().clone())
                    .unwrap_or_else(|_| field.data_type().clone());
                columns.push(cast_column(name, column, &want)?);
                fields.push(Field::new(name, want, field.is_nullable()));
            }
        }
    }
    new_batch(fields, columns, n)
}

/// Project a logical batch onto `columns` (in that order).
pub fn project_logical(batch: &RecordBatch, columns: &[&str]) -> Result<RecordBatch> {
    let schema = batch.schema();
    let idx = columns
        .iter()
        .map(|c| {
            schema
                .index_of(c)
                .map_err(|_| corrupt(format!("missing column {}", c)))
        })
        .collect::<Result<Vec<_>>>()?;
    batch
        .project(&idx)
        .map_err(|e| Error::Serialization(e.to_string()))
}

/// Replace the integer id columns of a logical batch with lowercase hex
/// strings (`trace_id`, `span_id`, `parent_span_id`), the form ids take in
/// query results. Batches without id columns are returned unchanged.
pub fn ids_to_hex(batch: &RecordBatch) -> Result<RecordBatch> {
    let hi = u64_col(batch, col::TRACE_ID_HI).ok().flatten();
    let lo = u64_col(batch, col::TRACE_ID_LO).ok().flatten();
    let n = batch.num_rows();
    let mut fields = Vec::with_capacity(batch.num_columns());
    let mut columns: Vec<ArrayRef> = Vec::with_capacity(batch.num_columns());
    for (field, column) in batch.schema().fields().iter().zip(batch.columns()) {
        match (field.name().as_str(), column.data_type()) {
            (col::TRACE_ID_HI, DataType::UInt64) => {
                if let (Some(hi), Some(lo)) = (hi, lo) {
                    let hex: StringArray = (0..n)
                        .map(|i| Some(trace_id_from_u64s(hi.value(i), lo.value(i)).to_string()))
                        .collect();
                    fields.push(Field::new(col::LEGACY_TRACE_ID, DataType::Utf8, false));
                    columns.push(Arc::new(hex));
                } else {
                    fields.push(field.as_ref().clone());
                    columns.push(column.clone());
                }
            }
            (col::TRACE_ID_LO, DataType::UInt64) if hi.is_some() => {}
            (col::SPAN_ID | col::PARENT_SPAN_ID, DataType::UInt64) => {
                let a = column.as_primitive::<arrow::datatypes::UInt64Type>();
                let hex: StringArray = (0..n)
                    .map(|i| (!a.is_null(i)).then(|| span_id_from_u64(a.value(i)).to_string()))
                    .collect();
                fields.push(Field::new(
                    field.name(),
                    DataType::Utf8,
                    field.is_nullable(),
                ));
                columns.push(Arc::new(hex));
            }
            _ => {
                fields.push(field.as_ref().clone());
                columns.push(column.clone());
            }
        }
    }
    new_batch(fields, columns, n)
}

/// Sort spans by `(project, start_time)`, the on-disk row order of v2 segments.
pub fn sort_spans(spans: &mut [Span]) {
    spans.sort_by(|a, b| {
        a.project
            .cmp(&b.project)
            .then(a.start_time.cmp(&b.start_time))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    pub(crate) fn rich_span() -> Span {
        let start = Utc.timestamp_nanos(1_700_000_000_123_456_789);
        let mut span = Span::new("chat gpt-4o ✨", "projet-é")
            .with_start_time(start)
            .with_end_time(start + Duration::nanoseconds(987_654_321))
            .with_parent(SpanId::from_bytes([9; 8]))
            .with_kind(SpanKind::Client)
            .with_error("boom 💥")
            .with_attribute("s", "x")
            .with_attribute("i", -42i64)
            .with_attribute("f", 1.5f64)
            .with_attribute("b", true)
            .with_attribute("gen_ai.request.model", "gpt-4o")
            .with_attribute("gen_ai.response.model", "gpt-4o-2024")
            .with_attribute("gen_ai.usage.input_tokens", 1200i64)
            .with_attribute("gen_ai.usage.output_tokens", 34i64)
            // Wrong type for a dedicated column: must stay in the attribute list.
            .with_attribute("error.message", 7i64)
            .with_resource(
                Resource::new()
                    .with_attribute("service.name", "api")
                    .with_attribute("host.cpu", 8i64),
            )
            .with_event(
                SpanEvent::new("evt")
                    .with_attribute("k", "v")
                    .with_attribute("nan", f64::NAN),
            );
        span.attributes.insert(
            "sa".into(),
            AttributeValue::StringArray(vec!["a".into(), "ü".into()]),
        );
        span.attributes
            .insert("ia".into(), AttributeValue::IntArray(vec![1, -2, i64::MAX]));
        span.attributes.insert(
            "fa".into(),
            AttributeValue::FloatArray(vec![0.5, f64::INFINITY, -0.0]),
        );
        span.attributes
            .insert("ba".into(), AttributeValue::BoolArray(vec![true, false]));
        span.events[0].timestamp = start + Duration::nanoseconds(5);
        let mut link = SpanLink::new(SpanContext::new(TraceId::new(), SpanId::new()));
        link.context.trace_flags = 1;
        link.context.trace_state = "a=b".into();
        link.attributes.insert("lk".into(), AttributeValue::Int(1));
        span.links.push(link);
        span.context.trace_flags = 1;
        span.context.trace_state = "vendor=x".into();
        span
    }

    /// Equality that treats NaN == NaN (spans with NaN attributes are not PartialEq-equal).
    fn assert_span_eq(a: &Span, b: &Span) {
        assert_eq!(
            format!("{:?}", sorted_debug(a)),
            format!("{:?}", sorted_debug(b))
        );
    }

    fn sorted_debug(s: &Span) -> String {
        let mut s = s.clone();
        let mut attrs: Vec<_> = s
            .attributes
            .drain()
            .map(|(k, v)| format!("{k}={v:?}"))
            .collect();
        attrs.sort();
        let mut res: Vec<_> = s
            .resource
            .attributes
            .drain()
            .map(|(k, v)| format!("{k}={v:?}"))
            .collect();
        res.sort();
        let mut evs = Vec::new();
        for e in s.events.iter_mut() {
            let mut ea: Vec<_> = e
                .attributes
                .drain()
                .map(|(k, v)| format!("{k}={v:?}"))
                .collect();
            ea.sort();
            evs.push(format!("{:?}", ea));
        }
        format!("{:?} {:?} {:?} {:?}", s, attrs, res, evs)
    }

    #[test]
    fn test_roundtrip_rich_span() {
        let spans = vec![rich_span(), Span::new("plain", "p")];
        let batch = spans_to_record_batch(&spans).unwrap();
        assert_eq!(batch.num_rows(), 2);
        let back = record_batch_to_spans(&batch).unwrap();
        assert_eq!(back.len(), 2);
        assert_span_eq(&spans[0], &back[0]);
        assert_eq!(spans[1], back[1]);
        // ns precision survives
        assert_eq!(
            back[0].start_time.timestamp_nanos_opt(),
            spans[0].start_time.timestamp_nanos_opt()
        );
        // dedicated columns populated, wrong-typed one left in the list
        let req = batch
            .column_by_name(col::GEN_AI_REQUEST_MODEL)
            .unwrap()
            .as_string::<i32>();
        assert_eq!(req.value(0), "gpt-4o");
        assert!(batch.column_by_name(col::ERROR_MESSAGE).unwrap().is_null(0));
        let svc = batch
            .column_by_name(col::SERVICE_NAME)
            .unwrap()
            .as_string::<i32>();
        assert_eq!(svc.value(0), "api");
        assert!(svc.is_null(1));
    }

    #[test]
    fn test_empty_batch() {
        let batch = spans_to_record_batch(&[]).unwrap();
        assert_eq!(batch.num_rows(), 0);
        assert_eq!(batch.schema(), span_schema());
        assert!(record_batch_to_spans(&batch).unwrap().is_empty());
    }

    #[test]
    fn test_projected_batch_decodes() {
        let spans = vec![rich_span()];
        let batch = spans_to_record_batch(&spans).unwrap();
        let idx: Vec<usize> = [col::NAME, col::PROJECT, col::START_TIME_NS]
            .iter()
            .map(|c| batch.schema().index_of(c).unwrap())
            .collect();
        let projected = batch.project(&idx).unwrap();
        let back = record_batch_to_spans(&projected).unwrap();
        assert_eq!(back[0].name, spans[0].name);
        assert_eq!(back[0].start_time, spans[0].start_time);
        assert!(back[0].attributes.is_empty());
        assert!(back[0].events.is_empty());
    }

    #[test]
    fn test_media_columns() {
        let span = Span::new("vision", "p").with_attribute(
            media::MEDIA_ATTRIBUTE,
            format!(
                r#"[{{"mime":"image/png","size_bytes":10,"sha256":"{}","width":2,"height":3}}]"#,
                "ab".repeat(32)
            ),
        );
        let batch = spans_to_record_batch(&[span.clone(), Span::new("t", "p")]).unwrap();
        let m = batch
            .column_by_name(col::MODALITY)
            .unwrap()
            .as_primitive::<arrow::datatypes::UInt8Type>();
        assert_eq!(m.value(0), media::Modality::Image.as_u8());
        assert_eq!(m.value(1), media::Modality::Text.as_u8());
        let list = batch.column_by_name(col::MEDIA).unwrap().as_list::<i32>();
        assert_eq!(list.value_length(0), 1);
        assert_eq!(list.value_length(1), 0);
        let back = record_batch_to_spans(&batch).unwrap();
        assert_eq!(back[0], span);
    }

    #[test]
    fn test_sort_spans() {
        let t = Utc::now();
        let mut spans = vec![
            Span::new("b2", "b").with_start_time(t),
            Span::new("a2", "a").with_start_time(t + Duration::seconds(1)),
            Span::new("a1", "a").with_start_time(t),
        ];
        sort_spans(&mut spans);
        let names: Vec<_> = spans.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["a1", "a2", "b2"]);
    }
}
