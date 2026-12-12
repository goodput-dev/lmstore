//! Ingest endpoints compatible with the Langfuse and LangSmith SDKs.
//!
//! Served on the OTLP/HTTP port next to `/v1/traces`, so pointing an
//! SDK's host at LMStore (`LANGFUSE_HOST`, `LANGSMITH_ENDPOINT`) is enough:
//!
//! - **Langfuse**: `POST /api/public/otel/v1/traces` (SDK v3 and later,
//!   OTLP) and `POST /api/public/ingestion` (the batch API of earlier SDKs).
//! - **LangSmith**: `GET /info`, `POST /runs/batch`, `POST /runs`,
//!   `PATCH /runs/{id}` and `POST /otel/v1/traces`.
//!
//! Everything becomes OpenTelemetry spans with GenAI attributes
//! (`gen_ai.request.model`, `gen_ai.usage.*`, `gen_ai.conversation.id`)
//! and goes through the same [`OtlpHandler`] as OTLP, with the same ingest
//! keys: Langfuse sends `Basic base64(public_key:secret_key)` and the
//! secret key is the LMStore ingest key; LangSmith sends `x-api-key`.
//!
//! Records that arrive in two halves (a create, then an update with the
//! end time) are held in [`Pending`] until they are complete, or until
//! they have waited [`PENDING_TTL`], then written as they are.

pub mod langfuse;
pub mod langsmith;

use axum::{
    body::Bytes,
    extract::DefaultBodyLimit,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
    Json, Router,
};
use chrono::{DateTime, NaiveDateTime, Utc};
use lmql_ingest::otlp::{ExportError, ExportRequest, IngestContext, OtlpHandler};
use opentelemetry_proto::tonic::{
    collector::trace::v1::ExportTraceServiceRequest,
    common::v1::{any_value, AnyValue, InstrumentationScope, KeyValue},
    resource::v1::Resource,
    trace::v1::{
        span::SpanKind, status::StatusCode as OtlpStatus, ResourceSpans, ScopeSpans, Span, Status,
    },
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::api::otlp_http::MAX_BODY_BYTES;
use crate::middleware::ingest_auth::{IngestAuth, IngestAuthError};

/// How long half a record waits for its other half.
pub const PENDING_TTL: Duration = Duration::from_secs(10 * 60);
/// Most records held at once; the oldest are written first beyond it.
pub const PENDING_MAX: usize = 50_000;

/// A span in the making, from a Langfuse observation or a LangSmith run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CompatSpan {
    pub trace_id: String,
    pub id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub start: Option<DateTime<Utc>>,
    pub end: Option<DateTime<Utc>>,
    pub kind: i32,
    /// Error message: the span's status is ERROR when set
    pub error: Option<String>,
    /// `service.name` of the resource
    pub service: String,
    pub attributes: Vec<(String, Value)>,
}

impl CompatSpan {
    /// Set an attribute (replacing it); nulls are skipped.
    pub fn set(&mut self, key: &str, value: impl Into<Value>) {
        let value = value.into();
        if value.is_null() {
            return;
        }
        if let Some(slot) = self.attributes.iter_mut().find(|(k, _)| k == key) {
            slot.1 = value;
        } else {
            self.attributes.push((key.to_string(), value));
        }
    }

    /// Set an attribute unless it already has a value.
    pub fn set_default(&mut self, key: &str, value: impl Into<Value>) {
        if !self.attributes.iter().any(|(k, _)| k == key) {
            self.set(key, value);
        }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.attributes
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    /// Fold a later half of the same record into this one.
    pub fn merge(&mut self, later: CompatSpan) {
        if !later.trace_id.is_empty() {
            self.trace_id = later.trace_id;
        }
        if later.parent_id.is_some() {
            self.parent_id = later.parent_id;
        }
        if !later.name.is_empty() {
            self.name = later.name;
        }
        if self.start.is_none() {
            self.start = later.start;
        }
        if later.end.is_some() {
            self.end = later.end;
        }
        if later.kind != SpanKind::Unspecified as i32 {
            self.kind = later.kind;
        }
        if later.error.is_some() {
            self.error = later.error;
        }
        if !later.service.is_empty() {
            self.service = later.service;
        }
        for (k, v) in later.attributes {
            self.set(&k, v);
        }
    }

    /// The OTLP span.
    pub fn to_otlp(&self) -> Span {
        // A lone end half (its start never arrived) is a point in time
        let start = self.start.or(self.end).unwrap_or_else(Utc::now);
        let end = self.end.unwrap_or(start).max(start);
        Span {
            trace_id: trace_id_bytes(&self.trace_id),
            span_id: span_id_bytes(&self.id),
            parent_span_id: self
                .parent_id
                .as_deref()
                .filter(|p| !p.is_empty())
                .map(span_id_bytes)
                .unwrap_or_default(),
            name: if self.name.is_empty() {
                "span".into()
            } else {
                self.name.clone()
            },
            kind: self.kind,
            start_time_unix_nano: nanos(start),
            end_time_unix_nano: nanos(end),
            attributes: self
                .attributes
                .iter()
                .map(|(k, v)| key_value(k, v))
                .collect(),
            status: Some(match &self.error {
                Some(message) => Status {
                    code: OtlpStatus::Error as i32,
                    message: message.clone(),
                },
                None => Status {
                    code: if self.end.is_some() {
                        OtlpStatus::Ok as i32
                    } else {
                        OtlpStatus::Unset as i32
                    },
                    message: String::new(),
                },
            }),
            ..Default::default()
        }
    }
}

fn nanos(t: DateTime<Utc>) -> u64 {
    t.timestamp_nanos_opt().unwrap_or_default().max(0) as u64
}

/// An OTLP attribute: strings, integers, floats and booleans as such,
/// objects and arrays as JSON text.
pub fn key_value(key: &str, value: &Value) -> KeyValue {
    let v = match value {
        Value::String(s) => any_value::Value::StringValue(s.clone()),
        Value::Bool(b) => any_value::Value::BoolValue(*b),
        Value::Number(n) => match n.as_i64() {
            Some(i) => any_value::Value::IntValue(i),
            None => any_value::Value::DoubleValue(n.as_f64().unwrap_or_default()),
        },
        other => any_value::Value::StringValue(other.to_string()),
    };
    KeyValue {
        key: key.to_string(),
        value: Some(AnyValue { value: Some(v) }),
        ..Default::default()
    }
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

fn id_bytes(id: &str, len: usize) -> Vec<u8> {
    let compact: String = id.chars().filter(|c| *c != '-').collect();
    if compact.len() == len * 2 {
        if let Some(bytes) = decode_hex(&compact) {
            if bytes.iter().any(|b| *b != 0) {
                return bytes;
            }
        }
    }
    Sha256::digest(id.as_bytes())[..len].to_vec()
}

/// A 16-byte trace id: a UUID or 32 hex digits as is, anything else hashed.
pub fn trace_id_bytes(id: &str) -> Vec<u8> {
    id_bytes(id, 16)
}

/// An 8-byte span id: 16 hex digits as is, anything else (UUIDs) hashed.
pub fn span_id_bytes(id: &str) -> Vec<u8> {
    id_bytes(id, 8)
}

/// A timestamp: RFC 3339, or without an offset (UTC), or epoch millis.
pub fn parse_time(value: Option<&Value>) -> Option<DateTime<Utc>> {
    match value? {
        Value::String(s) => DateTime::parse_from_rfc3339(s)
            .map(|t| t.with_timezone(&Utc))
            .ok()
            .or_else(|| {
                NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
                    .ok()
                    .map(|t| t.and_utc())
            }),
        Value::Number(n) => DateTime::from_timestamp_millis(n.as_f64()? as i64),
        _ => None,
    }
}

/// A non-empty string field.
pub fn text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The first integer found under any of `keys`.
pub fn first_int(obj: Option<&Value>, keys: &[&str]) -> Option<i64> {
    let obj = obj?;
    keys.iter().find_map(|k| match obj.get(*k)? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.parse().ok(),
        _ => None,
    })
}

/// Records waiting for their other half, per ingest scope and record id.
#[derive(Default)]
pub struct Pending {
    inner: Mutex<HashMap<(String, String), Held>>,
}

struct Held {
    at: Instant,
    ctx: IngestContext,
    span: CompatSpan,
}

impl Pending {
    fn key(ctx: &IngestContext, id: &str) -> (String, String) {
        (
            format!("{:?}/{:?}", ctx.scope, ctx.header_project),
            id.to_string(),
        )
    }

    /// Add one half. Returns the span when it is complete (has an end).
    pub fn offer(&self, ctx: &IngestContext, span: CompatSpan) -> Option<CompatSpan> {
        let key = Self::key(ctx, &span.id);
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let merged = match map.remove(&key) {
            Some(mut held) => {
                held.span.merge(span);
                held.span
            }
            None => span,
        };
        if merged.end.is_some() {
            return Some(merged);
        }
        map.insert(
            key,
            Held {
                at: Instant::now(),
                ctx: ctx.clone(),
                span: merged,
            },
        );
        None
    }

    /// Halves that waited `ttl` or longer, and the oldest beyond
    /// [`PENDING_MAX`], with the context they arrived in.
    pub fn expire(&self, ttl: Duration) -> Vec<(IngestContext, CompatSpan)> {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let mut by_age: Vec<_> = map.iter().map(|(k, h)| (h.at, k.clone())).collect();
        by_age.sort();
        let over = map.len().saturating_sub(PENDING_MAX);
        by_age
            .into_iter()
            .enumerate()
            .filter(|(i, (at, _))| *i < over || now.duration_since(*at) >= ttl)
            .filter_map(|(_, (_, k))| map.remove(&k).map(|h| (h.ctx, h.span)))
            .collect()
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Group spans by service into one export request.
pub fn export_request(spans: &[CompatSpan], scope: &str) -> ExportTraceServiceRequest {
    let mut by_service: Vec<(String, Vec<Span>)> = Vec::new();
    for s in spans {
        let otlp = s.to_otlp();
        match by_service.iter_mut().find(|(svc, _)| *svc == s.service) {
            Some((_, list)) => list.push(otlp),
            None => by_service.push((s.service.clone(), vec![otlp])),
        }
    }
    ExportTraceServiceRequest {
        resource_spans: by_service
            .into_iter()
            .map(|(service, spans)| ResourceSpans {
                resource: Some(Resource {
                    attributes: vec![key_value("service.name", &Value::String(service))],
                    ..Default::default()
                }),
                scope_spans: vec![ScopeSpans {
                    scope: Some(InstrumentationScope {
                        name: scope.to_string(),
                        ..Default::default()
                    }),
                    spans,
                    ..Default::default()
                }],
                ..Default::default()
            })
            .collect(),
    }
}

#[derive(Clone)]
pub(crate) struct CompatState {
    pub handler: Arc<OtlpHandler>,
    pub auth: IngestAuth,
    pub pending: Arc<Pending>,
    pub langfuse_traces: Arc<langfuse::TraceInfo>,
}

/// The JSON error body of these endpoints.
pub(crate) fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

pub(crate) fn auth_error(e: IngestAuthError) -> Response {
    lmql_core::metrics::record_ingest_auth_failure("compat");
    let status = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::UNAUTHORIZED);
    error(status, e.to_string())
}

impl CompatState {
    pub(crate) fn authenticate(&self, headers: &HeaderMap) -> Result<IngestContext, Response> {
        self.auth
            .authenticate(|name| headers.get(name).and_then(|v| v.to_str().ok()))
            .map_err(auth_error)
    }

    /// Offer spans to the pending store and write the complete ones.
    pub(crate) async fn write(
        &self,
        ctx: &IngestContext,
        spans: Vec<CompatSpan>,
        scope: &str,
    ) -> Result<usize, Response> {
        let ready: Vec<CompatSpan> = spans
            .into_iter()
            .filter_map(|s| self.pending.offer(ctx, s))
            .collect();
        if ready.is_empty() {
            return Ok(0);
        }
        let request = ExportRequest::Traces(export_request(&ready, scope));
        match self.handler.handle_export(request, ctx).await {
            Ok(_) => Ok(ready.len()),
            Err(ExportError::Backpressure) => Err(error(
                StatusCode::TOO_MANY_REQUESTS,
                "ingest is busy, retry later",
            )),
            Err(e) => Err(error(StatusCode::SERVICE_UNAVAILABLE, e.to_string())),
        }
    }
}

/// Write halves that waited too long, each in the context it arrived in.
pub(crate) async fn flush_expired(handler: &OtlpHandler, pending: &Pending, ttl: Duration) {
    let mut groups: Vec<(IngestContext, Vec<CompatSpan>)> = Vec::new();
    for (ctx, span) in pending.expire(ttl) {
        match groups.iter_mut().find(|(c, _)| *c == ctx) {
            Some((_, spans)) => spans.push(span),
            None => groups.push((ctx, vec![span])),
        }
    }
    for (ctx, spans) in groups {
        let request = ExportRequest::Traces(export_request(&spans, "lmstore.compat"));
        if let Err(e) = handler.handle_export(request, &ctx).await {
            tracing::warn!(error = %e, spans = spans.len(), "Cannot write unfinished SDK spans");
        }
    }
}

/// The Langfuse and LangSmith routes, for the OTLP/HTTP router.
pub fn router(handler: Arc<OtlpHandler>, auth: IngestAuth) -> Router {
    let state = CompatState {
        handler,
        auth,
        pending: Arc::new(Pending::default()),
        langfuse_traces: Arc::new(langfuse::TraceInfo::default()),
    };
    let router = Router::new()
        .route("/api/public/ingestion", post(langfuse::ingestion))
        .route("/api/public/health", get(langfuse::health))
        .route("/info", get(langsmith::info))
        .route("/runs/batch", post(langsmith::batch))
        .route("/runs", post(langsmith::create))
        .route("/runs/:id", patch(langsmith::update))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state.clone());
    // Unfinished records (a create whose update never came) are written as
    // they are once they have waited PENDING_TTL. The task holds weak
    // references so that it never keeps the ingest pipeline alive.
    if let Ok(rt) = tokio::runtime::Handle::try_current() {
        let pending = Arc::downgrade(&state.pending);
        let handler = Arc::downgrade(&state.handler);
        rt.spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(60));
            loop {
                tick.tick().await;
                let (Some(pending), Some(handler)) = (pending.upgrade(), handler.upgrade()) else {
                    break;
                };
                flush_expired(&handler, &pending, PENDING_TTL).await;
            }
        });
    }
    router
}

/// Parse a JSON body (gzip already handled by the caller when needed).
pub(crate) fn json_body(body: &Bytes) -> Result<Value, Response> {
    serde_json::from_slice(body)
        .map_err(|e| error(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_keep_hex_and_hash_the_rest() {
        assert_eq!(
            trace_id_bytes("0af7651916cd43dd8448eb211c80319c"),
            decode_hex("0af7651916cd43dd8448eb211c80319c").unwrap()
        );
        // UUIDs are 16 bytes: kept as trace ids, hashed as span ids
        let uuid = "0af76519-16cd-43dd-8448-eb211c80319c";
        assert_eq!(
            trace_id_bytes(uuid),
            trace_id_bytes("0af7651916cd43dd8448eb211c80319c")
        );
        assert_eq!(span_id_bytes(uuid).len(), 8);
        assert_eq!(span_id_bytes(uuid), span_id_bytes(uuid));
        assert_ne!(span_id_bytes("a"), span_id_bytes("b"));
        assert_eq!(
            span_id_bytes("b7ad6b7169203331"),
            decode_hex("b7ad6b7169203331").unwrap()
        );
    }

    #[test]
    fn times_parse_with_and_without_offsets() {
        let t = |s: &str| parse_time(Some(&Value::String(s.into()))).unwrap();
        assert_eq!(t("2026-01-01T00:00:01Z"), t("2026-01-01T00:00:01.000"));
        assert_eq!(t("2026-01-01T01:00:01+01:00"), t("2026-01-01T00:00:01"));
        assert_eq!(
            parse_time(Some(&json!(1_767_225_601_000_i64))).unwrap(),
            t("2026-01-01T00:00:01Z")
        );
        assert!(parse_time(Some(&json!("yesterday"))).is_none());
    }

    #[test]
    fn halves_merge_and_stale_halves_expire() {
        let ctx = IngestContext::open(None);
        let pending = Pending::default();
        let start = CompatSpan {
            id: "s1".into(),
            name: "chat".into(),
            start: parse_time(Some(&json!("2026-01-01T00:00:00Z"))),
            ..Default::default()
        };
        assert!(pending.offer(&ctx, start).is_none());
        assert_eq!(pending.len(), 1);
        let mut end = CompatSpan {
            id: "s1".into(),
            end: parse_time(Some(&json!("2026-01-01T00:00:02Z"))),
            ..Default::default()
        };
        end.set("gen_ai.usage.output_tokens", 7);
        let done = pending.offer(&ctx, end).unwrap();
        assert_eq!(done.name, "chat");
        assert_eq!(done.get("gen_ai.usage.output_tokens"), Some(&json!(7)));
        assert!(pending.is_empty());

        let scoped = IngestContext {
            scope: lmql_ingest::otlp::IngestScope::Project("p".into()),
            header_project: None,
        };
        pending.offer(
            &scoped,
            CompatSpan {
                id: "s2".into(),
                ..Default::default()
            },
        );
        assert!(pending.expire(Duration::from_secs(60)).is_empty());
        let expired = pending.expire(Duration::ZERO);
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].0, scoped, "written in the context it arrived in");
    }

    #[test]
    fn spans_become_otlp() {
        let mut s = CompatSpan {
            trace_id: "t".into(),
            id: "s".into(),
            parent_id: Some("p".into()),
            name: "chat gpt-4o".into(),
            start: parse_time(Some(&json!("2026-01-01T00:00:00Z"))),
            end: parse_time(Some(&json!("2026-01-01T00:00:01Z"))),
            error: Some("boom".into()),
            service: "svc".into(),
            ..Default::default()
        };
        s.set("gen_ai.usage.input_tokens", 12);
        s.set("meta", json!({"a": 1}));
        s.set("skipped", Value::Null);
        let req = export_request(&[s], "test");
        let span = &req.resource_spans[0].scope_spans[0].spans[0];
        assert_eq!(span.trace_id.len(), 16);
        assert_eq!(span.parent_span_id, span_id_bytes("p"));
        assert_eq!(
            span.end_time_unix_nano - span.start_time_unix_nano,
            1_000_000_000
        );
        assert_eq!(span.status.as_ref().unwrap().code, OtlpStatus::Error as i32);
        assert_eq!(span.attributes.len(), 2);
        assert_eq!(
            span.attributes[1].value.as_ref().unwrap().value,
            Some(any_value::Value::StringValue(r#"{"a":1}"#.into()))
        );
    }
}
