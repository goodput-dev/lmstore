//! LangSmith compatibility: the run ingestion API.
//!
//! The SDK reads `GET /info` first; LMStore answers with
//! `use_multipart_endpoint: false`, so runs arrive as JSON on
//! `POST /runs/batch` (`{"post": [...], "patch": [...]}`), or one at a time
//! on `POST /runs` and `PATCH /runs/{id}`. A run is posted when it starts
//! and patched when it ends; the two halves become one span. LangSmith's
//! OpenTelemetry mode (`/otel/v1/traces`) is served by the OTLP handler.
//!
//! The run's LangSmith project (`session_name`) becomes the span's
//! `service.name`; with a project-scoped ingest key the data still lands in
//! the key's project.

use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;
use serde_json::{json, Value};

use super::{error, first_int, json_body, parse_time, text, CompatSpan, CompatState};

/// One run (or run patch) as (half of) a span.
pub fn run_to_span(run: &Value, id_from_path: Option<&str>) -> Option<CompatSpan> {
    let id = id_from_path
        .map(str::to_string)
        .or_else(|| text(run.get("id")))?;
    let mut span = CompatSpan {
        trace_id: text(run.get("trace_id")).unwrap_or_default(),
        id: id.clone(),
        parent_id: text(run.get("parent_run_id")),
        name: text(run.get("name")).unwrap_or_default(),
        start: parse_time(run.get("start_time")),
        end: parse_time(run.get("end_time")),
        error: text(run.get("error")),
        service: text(run.get("session_name")).unwrap_or_default(),
        ..Default::default()
    };
    // A post names its trace; a root run is its own trace
    if span.trace_id.is_empty() && run.get("start_time").is_some() {
        span.trace_id = id;
    }
    let run_type = text(run.get("run_type")).unwrap_or_default();
    if !run_type.is_empty() {
        span.set("langsmith.run_type", run_type.clone());
        span.kind = if run_type == "llm" {
            SpanKind::Client as i32
        } else {
            SpanKind::Internal as i32
        };
        let op = match run_type.as_str() {
            "llm" => Some("chat"),
            "embedding" => Some("embeddings"),
            "tool" => Some("execute_tool"),
            _ => None,
        };
        if let Some(op) = op {
            span.set("gen_ai.operation.name", op);
            if op == "execute_tool" && !span.name.is_empty() {
                let name = span.name.clone();
                span.set("gen_ai.tool.name", name);
            }
        }
    }

    let extra = run.get("extra");
    let metadata = extra.and_then(|e| e.get("metadata"));
    let params = extra.and_then(|e| e.get("invocation_params"));
    let model = text(metadata.and_then(|m| m.get("ls_model_name")))
        .or_else(|| text(params.and_then(|p| p.get("model"))))
        .or_else(|| text(params.and_then(|p| p.get("model_name"))));
    if let Some(model) = model {
        span.set("gen_ai.request.model", model);
    }
    if let Some(provider) = text(metadata.and_then(|m| m.get("ls_provider"))) {
        span.set("gen_ai.system", provider);
    }
    let conversation = ["thread_id", "session_id", "conversation_id"]
        .iter()
        .find_map(|k| text(metadata.and_then(|m| m.get(*k))));
    if let Some(c) = conversation {
        span.set("gen_ai.conversation.id", c);
    }
    if let Some(Value::Object(map)) = metadata {
        for (k, v) in map {
            if !k.starts_with("ls_") && !v.is_null() {
                span.set(&format!("metadata.{k}"), v.clone());
            }
        }
    }

    // Token usage: usage_metadata (current SDKs), llm_output.token_usage
    // (LangChain), or top-level counts
    let outputs = run.get("outputs");
    let usage = [
        outputs.and_then(|o| o.get("usage_metadata")),
        metadata.and_then(|m| m.get("usage_metadata")),
        outputs
            .and_then(|o| o.get("llm_output"))
            .and_then(|l| l.get("token_usage")),
        Some(run),
    ];
    for u in usage {
        if let Some(n) = first_int(u, &["input_tokens", "prompt_tokens"]) {
            span.set_default("gen_ai.usage.input_tokens", n);
        }
        if let Some(n) = first_int(u, &["output_tokens", "completion_tokens"]) {
            span.set_default("gen_ai.usage.output_tokens", n);
        }
    }
    if let Some(inputs) = run.get("inputs").filter(|v| !v.is_null()) {
        span.set("input.value", inputs.clone());
    }
    if let Some(outputs) = outputs.filter(|v| !v.is_null()) {
        span.set("output.value", outputs.clone());
    }
    if let Some(tags) = run
        .get("tags")
        .filter(|t| t.as_array().is_some_and(|a| !a.is_empty()))
    {
        span.set("langsmith.tags", tags.clone());
    }
    if let Some(order) = text(run.get("dotted_order")) {
        span.set("langsmith.dotted_order", order);
    }
    Some(span)
}

/// Runs of a request, with each run's post and patch already merged.
fn collect(posts: &[Value], patches: &[Value]) -> Result<Vec<CompatSpan>, String> {
    let mut spans: Vec<CompatSpan> = Vec::new();
    for run in posts.iter().chain(patches) {
        let span = run_to_span(run, None).ok_or("every run needs an id")?;
        match spans.iter_mut().find(|s| s.id == span.id) {
            Some(earlier) => earlier.merge(span),
            None => spans.push(span),
        }
    }
    Ok(spans)
}

async fn write(state: &CompatState, headers: &HeaderMap, spans: Vec<CompatSpan>) -> Response {
    let ctx = match state.authenticate(headers) {
        Ok(ctx) => ctx,
        Err(r) => return r,
    };
    let spans = spans
        .into_iter()
        .map(|mut s| {
            if s.service.is_empty() && s.start.is_some() {
                s.service = "default".into();
            }
            s
        })
        .collect();
    match state.write(&ctx, spans, "langsmith").await {
        Ok(_) => (StatusCode::ACCEPTED, Json(json!({}))).into_response(),
        Err(r) => r,
    }
}

/// `GET /info`: what the SDK needs to know about this server.
pub(crate) async fn info() -> Response {
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "license_expiration_time": null,
        "batch_ingest_config": {
            "use_multipart_endpoint": false,
            "size_limit": 100,
            "size_limit_bytes": 20_971_520,
            "scale_up_qsize_trigger": 1000,
            "scale_up_nthreads_limit": 16,
            "scale_down_nempty_trigger": 4,
        },
        "instance_flags": {},
    }))
    .into_response()
}

/// `POST /runs/batch`.
pub(crate) async fn batch(
    State(state): State<CompatState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let payload = match json_body(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let list = |k: &str| {
        payload
            .get(k)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    match collect(&list("post"), &list("patch")) {
        Ok(spans) => write(&state, &headers, spans).await,
        Err(e) => error(StatusCode::BAD_REQUEST, e),
    }
}

/// `POST /runs`.
pub(crate) async fn create(
    State(state): State<CompatState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let run = match json_body(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match run_to_span(&run, None) {
        Some(span) => write(&state, &headers, vec![span]).await,
        None => error(StatusCode::BAD_REQUEST, "the run needs an id"),
    }
}

/// `PATCH /runs/{id}`.
pub(crate) async fn update(
    State(state): State<CompatState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let run = match json_body(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match run_to_span(&run, Some(&id)) {
        Some(span) => write(&state, &headers, vec![span]).await,
        None => error(StatusCode::BAD_REQUEST, "the run needs an id"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn post_and_patch_become_one_llm_span() {
        let post = json!({
            "id": "run-2",
            "trace_id": "run-1",
            "parent_run_id": "run-1",
            "name": "ChatOpenAI",
            "run_type": "llm",
            "start_time": "2026-01-01T00:00:00.000000",
            "session_name": "support-bot",
            "inputs": {"messages": [{"role": "user", "content": "hi"}]},
            "extra": {
                "metadata": {"ls_model_name": "gpt-4o-mini", "ls_provider": "openai", "thread_id": "t-9", "team": "a"},
                "invocation_params": {"model": "ignored"},
            },
            "tags": ["prod"],
        });
        let patch = json!({
            "id": "run-2",
            "trace_id": "run-1",
            "end_time": "2026-01-01T00:00:02.000000",
            "outputs": {"usage_metadata": {"input_tokens": 30, "output_tokens": 9}},
        });
        let spans = collect(&[post], &[patch]).unwrap();
        assert_eq!(spans.len(), 1);
        let s = &spans[0];
        assert_eq!(s.trace_id, "run-1");
        assert_eq!(s.parent_id.as_deref(), Some("run-1"));
        assert_eq!(s.service, "support-bot");
        assert_eq!(s.kind, SpanKind::Client as i32);
        assert!(s.end.is_some());
        for (k, v) in [
            ("gen_ai.operation.name", json!("chat")),
            ("gen_ai.request.model", json!("gpt-4o-mini")),
            ("gen_ai.system", json!("openai")),
            ("gen_ai.conversation.id", json!("t-9")),
            ("gen_ai.usage.input_tokens", json!(30)),
            ("gen_ai.usage.output_tokens", json!(9)),
            ("metadata.team", json!("a")),
            ("langsmith.tags", json!(["prod"])),
        ] {
            assert_eq!(s.get(k), Some(&v), "{k}");
        }
    }

    #[test]
    fn tools_errors_and_langchain_usage() {
        let tool = run_to_span(
            &json!({"id": "r", "name": "search", "run_type": "tool", "start_time": "2026-01-01T00:00:00Z", "error": "timeout"}),
            None,
        )
        .unwrap();
        assert_eq!(tool.trace_id, "r", "a root run is its own trace");
        assert_eq!(tool.get("gen_ai.tool.name"), Some(&json!("search")));
        assert_eq!(tool.error.as_deref(), Some("timeout"));

        let llm = run_to_span(
            &json!({"outputs": {"llm_output": {"token_usage": {"prompt_tokens": 5, "completion_tokens": 2}}}}),
            Some("from-path"),
        )
        .unwrap();
        assert_eq!(llm.id, "from-path");
        assert_eq!(llm.trace_id, "", "a patch does not invent a trace");
        assert_eq!(llm.get("gen_ai.usage.input_tokens"), Some(&json!(5)));
        assert!(collect(&[json!({"name": "no id"})], &[]).is_err());
    }
}
