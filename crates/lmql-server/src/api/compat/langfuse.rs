//! Langfuse compatibility.
//!
//! - SDK v3 and later export OpenTelemetry spans to
//!   `/api/public/otel/v1/traces` (served by the OTLP/HTTP handler); their
//!   `langfuse.observation.*` attributes are mapped to GenAI attributes by
//!   [`normalize`].
//! - Earlier SDKs post event batches to `/api/public/ingestion`
//!   ([`ingestion`]): `trace-create`, `{span,generation,event,…}-create` and
//!   `-update`. A trace's name, user, session, tags and metadata are copied
//!   onto its observations; an observation without a parent is a root span.
//!   Scores and SDK logs are accepted and not stored.

use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use opentelemetry_proto::tonic::{
    collector::trace::v1::ExportTraceServiceRequest,
    common::v1::{any_value, AnyValue, KeyValue},
    trace::v1::{span::SpanKind, status::StatusCode as OtlpStatus, Span, Status},
};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{error, first_int, json_body, parse_time, text, CompatSpan, CompatState};

/// Keys of input and output token counts in Langfuse usage objects.
const INPUT_KEYS: &[&str] = &["input", "promptTokens", "prompt_tokens", "input_tokens"];
const OUTPUT_KEYS: &[&str] = &[
    "output",
    "completionTokens",
    "completion_tokens",
    "output_tokens",
];

/// The GenAI operation of a Langfuse observation type.
fn operation(kind: &str) -> Option<&'static str> {
    match kind {
        "generation" => Some("chat"),
        "embedding" => Some("embeddings"),
        "tool" => Some("execute_tool"),
        "agent" => Some("invoke_agent"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// OTLP (SDK v3+)
// ---------------------------------------------------------------------------

fn attr<'a>(span: &'a Span, key: &str) -> Option<&'a any_value::Value> {
    span.attributes
        .iter()
        .find(|kv| kv.key == key)
        .and_then(|kv| kv.value.as_ref()?.value.as_ref())
}

fn attr_str<'a>(span: &'a Span, key: &str) -> Option<&'a str> {
    match attr(span, key)? {
        any_value::Value::StringValue(s) if !s.is_empty() => Some(s),
        _ => None,
    }
}

fn add_default(span: &mut Span, key: &str, value: any_value::Value) {
    if attr(span, key).is_none() {
        span.attributes.push(KeyValue {
            key: key.to_string(),
            value: Some(AnyValue { value: Some(value) }),
            ..Default::default()
        });
    }
}

fn string(s: impl Into<String>) -> any_value::Value {
    any_value::Value::StringValue(s.into())
}

/// Add GenAI attributes to spans exported by the Langfuse SDKs (model,
/// token usage, cost, operation, conversation id, error status). Spans
/// without `langfuse.*` attributes are left alone.
pub fn normalize(request: &mut ExportTraceServiceRequest) {
    for span in request
        .resource_spans
        .iter_mut()
        .flat_map(|rs| rs.scope_spans.iter_mut())
        .flat_map(|ss| ss.spans.iter_mut())
    {
        normalize_span(span);
    }
}

fn normalize_span(span: &mut Span) {
    let kind = attr_str(span, "langfuse.observation.type").map(str::to_ascii_lowercase);
    let is_langfuse = kind.is_some()
        || span
            .attributes
            .iter()
            .any(|kv| kv.key.starts_with("langfuse."));
    if !is_langfuse {
        return;
    }
    if let Some(op) = kind.as_deref().and_then(operation) {
        add_default(span, "gen_ai.operation.name", string(op));
        if op == "execute_tool" {
            let name = span.name.clone();
            add_default(span, "gen_ai.tool.name", string(name));
        }
    }
    if let Some(model) = attr_str(span, "langfuse.observation.model.name").map(str::to_string) {
        add_default(span, "gen_ai.request.model", string(model));
    }
    let usage: Option<Value> = attr_str(span, "langfuse.observation.usage_details")
        .and_then(|s| serde_json::from_str(s).ok());
    if let Some(n) = first_int(usage.as_ref(), INPUT_KEYS) {
        add_default(
            span,
            "gen_ai.usage.input_tokens",
            any_value::Value::IntValue(n),
        );
    }
    if let Some(n) = first_int(usage.as_ref(), OUTPUT_KEYS) {
        add_default(
            span,
            "gen_ai.usage.output_tokens",
            any_value::Value::IntValue(n),
        );
    }
    let cost: Option<Value> = attr_str(span, "langfuse.observation.cost_details")
        .and_then(|s| serde_json::from_str(s).ok());
    if let Some(total) = cost.as_ref().and_then(total_cost) {
        add_default(
            span,
            "gen_ai.usage.cost",
            any_value::Value::DoubleValue(total),
        );
    }
    if let Some(session) = attr_str(span, "session.id").map(str::to_string) {
        add_default(span, "gen_ai.conversation.id", string(session));
    }
    if attr_str(span, "langfuse.observation.level") == Some("ERROR") {
        let message = attr_str(span, "langfuse.observation.status_message")
            .unwrap_or("error")
            .to_string();
        let already = span
            .status
            .as_ref()
            .is_some_and(|s| s.code == OtlpStatus::Error as i32);
        if !already {
            span.status = Some(Status {
                code: OtlpStatus::Error as i32,
                message,
            });
        }
    }
}

/// `total`, else the sum of the numeric fields.
fn total_cost(cost: &Value) -> Option<f64> {
    let obj = cost.as_object()?;
    obj.get("total").and_then(Value::as_f64).or_else(|| {
        let values: Vec<f64> = obj.values().filter_map(Value::as_f64).collect();
        (!values.is_empty()).then(|| values.iter().sum())
    })
}

// ---------------------------------------------------------------------------
// Batch ingestion API (earlier SDKs)
// ---------------------------------------------------------------------------

type Attributes = Vec<(String, Value)>;

/// Trace-level fields, copied onto the trace's observations.
#[derive(Default)]
pub struct TraceInfo {
    inner: Mutex<HashMap<String, (Instant, Attributes)>>,
}

const TRACE_INFO_TTL: Duration = Duration::from_secs(60 * 60);
const TRACE_INFO_MAX: usize = 100_000;

impl TraceInfo {
    fn update(&self, id: &str, attrs: Vec<(String, Value)>) {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= TRACE_INFO_MAX {
            let now = Instant::now();
            map.retain(|_, (at, _)| now.duration_since(*at) < TRACE_INFO_TTL);
            if map.len() >= TRACE_INFO_MAX {
                map.clear();
            }
        }
        let entry = map
            .entry(id.to_string())
            .or_insert_with(|| (Instant::now(), Vec::new()));
        entry.0 = Instant::now();
        for (k, v) in attrs {
            match entry.1.iter_mut().find(|(key, _)| *key == k) {
                Some(slot) => slot.1 = v,
                None => entry.1.push((k, v)),
            }
        }
    }

    fn get(&self, id: &str) -> Vec<(String, Value)> {
        let map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        map.get(id).map(|(_, a)| a.clone()).unwrap_or_default()
    }
}

/// Metadata as `metadata.<key>` attributes (one level), else as JSON.
fn metadata_attrs(span: &mut CompatSpan, metadata: Option<&Value>) {
    match metadata {
        Some(Value::Object(map)) => {
            for (k, v) in map {
                span.set(&format!("metadata.{k}"), v.clone());
            }
        }
        Some(Value::Null) | None => {}
        Some(other) => span.set("metadata", other.clone()),
    }
}

fn trace_attrs(body: &Map<String, Value>) -> Vec<(String, Value)> {
    let mut span = CompatSpan::default();
    if let Some(name) = text(body.get("name")) {
        span.set("langfuse.trace.name", name);
    }
    if let Some(user) = text(body.get("userId")) {
        span.set("user.id", user);
    }
    if let Some(session) = text(body.get("sessionId")) {
        span.set("session.id", session.clone());
        span.set("gen_ai.conversation.id", session);
    }
    for key in ["release", "version", "environment"] {
        if let Some(v) = text(body.get(key)) {
            span.set(&format!("langfuse.{key}"), v);
        }
    }
    if let Some(tags) = body.get("tags").filter(|t| t.is_array()) {
        span.set("langfuse.trace.tags", tags.clone());
    }
    metadata_attrs(&mut span, body.get("metadata"));
    span.attributes
}

/// One observation event as (half of) a span.
fn observation(kind: &str, body: &Map<String, Value>, is_event: bool) -> Option<CompatSpan> {
    let id = text(body.get("id"))?;
    let mut span = CompatSpan {
        trace_id: text(body.get("traceId")).unwrap_or_else(|| id.clone()),
        id,
        parent_id: text(body.get("parentObservationId")),
        name: text(body.get("name")).unwrap_or_default(),
        start: parse_time(body.get("startTime")),
        end: parse_time(body.get("endTime")),
        service: "langfuse".into(),
        ..Default::default()
    };
    if is_event {
        span.end = span.start.or_else(|| Some(chrono::Utc::now()));
        span.start = span.end;
    }
    if !kind.is_empty() {
        span.set("langfuse.observation.type", kind);
        span.kind = if kind == "generation" {
            SpanKind::Client as i32
        } else {
            SpanKind::Internal as i32
        };
        if let Some(op) = operation(kind) {
            span.set("gen_ai.operation.name", op);
            if op == "execute_tool" && !span.name.is_empty() {
                let name = span.name.clone();
                span.set("gen_ai.tool.name", name);
            }
        }
    }
    if let Some(model) = text(body.get("model")) {
        span.set("gen_ai.request.model", model);
    }
    if let Some(params) = body.get("modelParameters").filter(|v| !v.is_null()) {
        span.set("gen_ai.request.parameters", params.clone());
    }
    for usage in [body.get("usageDetails"), body.get("usage")] {
        if let Some(n) = first_int(usage, INPUT_KEYS) {
            span.set_default("gen_ai.usage.input_tokens", n);
        }
        if let Some(n) = first_int(usage, OUTPUT_KEYS) {
            span.set_default("gen_ai.usage.output_tokens", n);
        }
    }
    let cost = body
        .get("costDetails")
        .and_then(total_cost)
        .or_else(|| body.get("usage")?.get("totalCost")?.as_f64());
    if let Some(cost) = cost {
        span.set("gen_ai.usage.cost", cost);
    }
    if let Some(input) = body.get("input").filter(|v| !v.is_null()) {
        span.set("input.value", input.clone());
    }
    if let Some(output) = body.get("output").filter(|v| !v.is_null()) {
        span.set("output.value", output.clone());
    }
    if let Some(level) = text(body.get("level")) {
        if level == "ERROR" {
            span.error = Some(text(body.get("statusMessage")).unwrap_or_else(|| "error".into()));
        }
        span.set("langfuse.observation.level", level);
    }
    if let Some(t) = text(body.get("completionStartTime")) {
        span.set("langfuse.observation.completion_start_time", t);
    }
    for key in ["promptName", "promptVersion", "version", "environment"] {
        if let Some(v) = text(body.get(key)) {
            span.set(&format!("langfuse.observation.{key}"), v);
        }
    }
    metadata_attrs(&mut span, body.get("metadata"));
    Some(span)
}

/// `POST /api/public/ingestion`: a batch of events. Answers 207 with the
/// id of every event under `successes` or `errors`, as Langfuse does.
pub(crate) async fn ingestion(
    State(state): State<CompatState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let ctx = match state.authenticate(&headers) {
        Ok(ctx) => ctx,
        Err(r) => return r,
    };
    let payload = match json_body(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(batch) = payload.get("batch").and_then(Value::as_array) else {
        return error(StatusCode::BAD_REQUEST, "expected {\"batch\": [...]}");
    };
    let mut successes = Vec::new();
    let mut errors = Vec::new();
    let mut spans: Vec<(String, CompatSpan)> = Vec::new();
    for event in batch {
        let event_id = text(event.get("id")).unwrap_or_default();
        let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
        let Some(body) = event.get("body").and_then(Value::as_object) else {
            errors.push(json!({"id": event_id, "status": 400, "message": "missing body"}));
            continue;
        };
        let accepted = match kind {
            "trace-create" => match text(body.get("id")) {
                Some(id) => {
                    state.langfuse_traces.update(&id, trace_attrs(body));
                    true
                }
                None => false,
            },
            "score-create" | "sdk-log" => true,
            "observation-create" | "observation-update" => {
                let t = text(body.get("type"))
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let is_event = t == "event";
                observation(&t, body, is_event)
                    .map(|s| spans.push((event_id.clone(), s)))
                    .is_some()
            }
            other => match other.rsplit_once('-') {
                Some((t, "create" | "update")) => observation(t, body, t == "event")
                    .map(|s| spans.push((event_id.clone(), s)))
                    .is_some(),
                _ => {
                    errors.push(json!({
                        "id": event_id,
                        "status": 400,
                        "message": format!("unsupported event type {other:?}"),
                    }));
                    continue;
                }
            },
        };
        if accepted {
            successes.push(json!({"id": event_id, "status": 201}));
        } else {
            errors.push(json!({"id": event_id, "status": 400, "message": "missing id"}));
        }
    }
    // Trace fields (including those of a trace-create later in the batch)
    let spans: Vec<CompatSpan> = spans
        .into_iter()
        .map(|(_, mut span)| {
            for (k, v) in state.langfuse_traces.get(&span.trace_id) {
                span.set_default(&k, v);
            }
            span
        })
        .collect();
    if let Err(r) = state.write(&ctx, spans, "langfuse").await {
        return r;
    }
    (
        StatusCode::MULTI_STATUS,
        Json(json!({ "successes": successes, "errors": errors })),
    )
        .into_response()
}

/// `GET /api/public/health`.
pub(crate) async fn health() -> Response {
    Json(json!({ "status": "OK", "version": env!("CARGO_PKG_VERSION") })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans};

    fn kv(k: &str, v: &str) -> KeyValue {
        KeyValue {
            key: k.into(),
            value: Some(AnyValue {
                value: Some(string(v)),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn otlp_spans_get_genai_attributes() {
        let span = Span {
            name: "llm-call".into(),
            attributes: vec![
                kv("langfuse.observation.type", "generation"),
                kv("langfuse.observation.model.name", "gpt-4o"),
                kv(
                    "langfuse.observation.usage_details",
                    r#"{"input": 12, "output": 5}"#,
                ),
                kv(
                    "langfuse.observation.cost_details",
                    r#"{"input": 0.1, "output": 0.2}"#,
                ),
                kv("langfuse.observation.level", "ERROR"),
                kv("langfuse.observation.status_message", "rate limited"),
                kv("session.id", "chat-1"),
            ],
            ..Default::default()
        };
        let mut request = ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                scope_spans: vec![ScopeSpans {
                    spans: vec![span, Span::default()],
                    ..Default::default()
                }],
                ..Default::default()
            }],
        };
        normalize(&mut request);
        let spans = &request.resource_spans[0].scope_spans[0].spans;
        let s = &spans[0];
        assert_eq!(attr_str(s, "gen_ai.operation.name"), Some("chat"));
        assert_eq!(attr_str(s, "gen_ai.request.model"), Some("gpt-4o"));
        assert_eq!(
            attr(s, "gen_ai.usage.input_tokens"),
            Some(&any_value::Value::IntValue(12))
        );
        assert_eq!(
            attr(s, "gen_ai.usage.output_tokens"),
            Some(&any_value::Value::IntValue(5))
        );
        match attr(s, "gen_ai.usage.cost") {
            Some(any_value::Value::DoubleValue(c)) => assert!((c - 0.3).abs() < 1e-9),
            other => panic!("{other:?}"),
        }
        assert_eq!(attr_str(s, "gen_ai.conversation.id"), Some("chat-1"));
        assert_eq!(s.status.as_ref().unwrap().message, "rate limited");
        assert!(spans[1].attributes.is_empty(), "other spans are untouched");
    }

    #[test]
    fn observations_map_to_spans() {
        let body = json!({
            "id": "obs-1",
            "traceId": "trace-1",
            "parentObservationId": "obs-0",
            "name": "chat",
            "startTime": "2026-01-01T00:00:00Z",
            "endTime": "2026-01-01T00:00:01.5Z",
            "model": "claude-sonnet-4",
            "usage": {"promptTokens": 100, "completionTokens": 20, "totalCost": 0.004},
            "input": [{"role": "user", "content": "hi"}],
            "metadata": {"team": "search"},
        });
        let span = observation("generation", body.as_object().unwrap(), false).unwrap();
        assert_eq!(span.parent_id.as_deref(), Some("obs-0"));
        assert_eq!(span.kind, SpanKind::Client as i32);
        assert_eq!(
            span.get("gen_ai.request.model"),
            Some(&json!("claude-sonnet-4"))
        );
        assert_eq!(span.get("gen_ai.usage.input_tokens"), Some(&json!(100)));
        assert_eq!(span.get("gen_ai.usage.output_tokens"), Some(&json!(20)));
        assert_eq!(span.get("gen_ai.usage.cost"), Some(&json!(0.004)));
        assert_eq!(span.get("metadata.team"), Some(&json!("search")));
        assert!(span.get("input.value").unwrap().is_array());
        let event = observation("event", json!({"id": "e"}).as_object().unwrap(), true).unwrap();
        assert_eq!(event.start, event.end);
        assert!(event.end.is_some());
    }
}
