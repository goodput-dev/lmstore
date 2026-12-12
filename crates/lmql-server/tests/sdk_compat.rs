//! End-to-end tests of the Langfuse and LangSmith compatible ingest
//! endpoints: post the SDKs' payloads to the OTLP/HTTP port with an ingest
//! key, then query the spans back.

use base64::Engine;
use lmql_core::{Config, IngestKeyConfig};
use lmql_server::Server;
use serde_json::{json, Value};
use std::time::Duration;

const ADMIN_KEY: &str = "admin-api-key";
const KEY_A: &str = "lms_ingest_team_a";

fn config(data: &std::path::Path) -> Config {
    let mut config = Config::default();
    config.storage.data_dir = data.to_path_buf();
    config.server.http_address = "127.0.0.1:0".into();
    config.server.otlp_address = "127.0.0.1:0".into();
    config.server.otlp_http_address = "127.0.0.1:0".into();
    config.server.metrics_address = String::new();
    config.storage.segment_flush_interval = Duration::from_millis(100);
    config.maintenance.enabled = false;
    config.auth.enabled = true;
    config.auth.api_keys = vec![ADMIN_KEY.to_string()];
    config.auth.ingest_keys = vec![IngestKeyConfig::parse(&format!("team-a={KEY_A}")).unwrap()];
    config
}

struct Running {
    http: String,
    otlp_http: String,
    stop: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<lmql_core::Result<()>>,
}

impl Running {
    async fn start(config: Config) -> Self {
        let bound = Server::new(config).bind().await.unwrap();
        let http = format!("http://{}", bound.http_addr().unwrap());
        let otlp_http = format!("http://{}", bound.otlp_http_addr().unwrap());
        let (stop, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(bound.run(async move {
            let _ = stop_rx.await;
        }));
        Self {
            http,
            otlp_http,
            stop,
            task,
        }
    }

    async fn stop(self) {
        self.stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(30), self.task)
            .await
            .expect("server did not stop")
            .unwrap()
            .unwrap();
    }

    async fn query_until(&self, lmql: &str, expected: usize) -> Vec<Value> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let response = reqwest::Client::new()
                .post(format!("{}/query", self.http))
                .bearer_auth(ADMIN_KEY)
                .json(&json!({ "query": lmql, "project": "team-a" }))
                .send()
                .await
                .unwrap();
            let status = response.status().as_u16();
            let body: Value = response.json().await.unwrap();
            assert_eq!(status, 200, "{lmql}: {body}");
            let rows = body["rows"].as_array().cloned().unwrap_or_default();
            if rows.len() == expected {
                return rows;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{lmql} returned {} rows, expected {expected}: {rows:?}",
                rows.len()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

fn basic(user: &str, password: &str) -> String {
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"))
    )
}

#[tokio::test]
async fn langfuse_batches_become_spans() {
    let dir = tempfile::tempdir().unwrap();
    let server = Running::start(config(dir.path())).await;
    let url = format!("{}/api/public/ingestion", server.otlp_http);
    let client = reqwest::Client::new();

    // Wrong key: 401
    let response = client
        .post(&url)
        .header("authorization", basic("pk-lf-x", "wrong"))
        .json(&json!({"batch": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 401);

    // A trace with a span and a generation; the generation ends in a
    // second batch (create, then update), as the SDKs send them
    let first = json!({"batch": [
        {"id": "e1", "type": "trace-create", "timestamp": "2026-01-01T00:00:00Z",
         "body": {"id": "trace-1", "name": "answer-question", "userId": "u-7", "sessionId": "chat-42", "tags": ["beta"]}},
        {"id": "e2", "type": "span-create", "timestamp": "2026-01-01T00:00:00Z",
         "body": {"id": "span-1", "traceId": "trace-1", "name": "retrieve", "startTime": "2026-01-01T00:00:00Z", "endTime": "2026-01-01T00:00:00.200Z"}},
        {"id": "e3", "type": "generation-create", "timestamp": "2026-01-01T00:00:00Z",
         "body": {"id": "gen-1", "traceId": "trace-1", "parentObservationId": "span-1", "name": "chat", "startTime": "2026-01-01T00:00:00.200Z",
                  "model": "gpt-4o-mini", "input": [{"role": "user", "content": "hi"}]}},
        {"id": "e4", "type": "score-create", "timestamp": "2026-01-01T00:00:00Z", "body": {"id": "s1", "traceId": "trace-1", "name": "quality", "value": 1}},
        {"id": "e5", "type": "made-up", "timestamp": "2026-01-01T00:00:00Z", "body": {"id": "x"}},
    ]});
    let response = client
        .post(&url)
        .header("authorization", basic("pk-lf-anything", KEY_A))
        .json(&first)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 207);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["successes"].as_array().unwrap().len(), 4, "{body}");
    assert_eq!(body["errors"][0]["id"], "e5");

    let second = json!({"batch": [
        {"id": "e6", "type": "generation-update", "timestamp": "2026-01-01T00:00:01Z",
         "body": {"id": "gen-1", "traceId": "trace-1", "endTime": "2026-01-01T00:00:01.400Z",
                  "output": "hello", "usage": {"input": 21, "output": 4}, "level": "ERROR", "statusMessage": "content filter"}},
    ]});
    let response = client
        .post(&url)
        .header("authorization", basic("pk-lf-anything", KEY_A))
        .json(&second)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 207);

    let rows = server
        .query_until(
            "from spans() | sort span.start_time asc | select span.name, span.parent_id, span.status, span.duration_ms, span.attributes.gen_ai.request.model, span.attributes.gen_ai.usage.input_tokens, span.attributes.gen_ai.conversation.id, span.attributes.user.id, span.resource.service_name",
            2,
        )
        .await;
    assert_eq!(rows[0]["span.name"], "retrieve");
    assert!(rows[0]["span.parent_id"].is_null(), "{rows:?}");
    assert_eq!(rows[1]["span.name"], "chat");
    assert_eq!(
        rows[1]["span.attributes.gen_ai.request.model"],
        "gpt-4o-mini"
    );
    assert_eq!(rows[1]["span.attributes.gen_ai.usage.input_tokens"], 21);
    assert_eq!(rows[1]["span.attributes.gen_ai.conversation.id"], "chat-42");
    assert_eq!(rows[1]["span.attributes.user.id"], "u-7");
    assert_eq!(rows[1]["span.resource.service_name"], "langfuse");
    assert!(
        rows[1]["span.status"]
            .as_str()
            .unwrap()
            .contains("content filter"),
        "{rows:?}"
    );
    assert_eq!(
        rows[1]["span.duration_ms"].as_f64().unwrap().round(),
        1200.0
    );
    server.stop().await;
}

#[tokio::test]
async fn langsmith_runs_become_spans() {
    let dir = tempfile::tempdir().unwrap();
    let server = Running::start(config(dir.path())).await;
    let client = reqwest::Client::new();

    let info: Value = client
        .get(format!("{}/info", server.otlp_http))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info["batch_ingest_config"]["use_multipart_endpoint"], false);

    let batch = json!({
        "post": [
            {"id": "root", "trace_id": "root", "name": "agent", "run_type": "chain", "session_name": "support-bot",
             "start_time": "2026-01-01T00:00:00.000000", "dotted_order": "20260101T000000000000Zroot"},
            {"id": "llm", "trace_id": "root", "parent_run_id": "root", "name": "ChatAnthropic", "run_type": "llm",
             "session_name": "support-bot", "start_time": "2026-01-01T00:00:00.100000",
             "extra": {"metadata": {"ls_model_name": "claude-haiku-4", "thread_id": "thread-1"}}},
        ],
        "patch": [
            {"id": "llm", "trace_id": "root", "end_time": "2026-01-01T00:00:00.900000",
             "outputs": {"usage_metadata": {"input_tokens": 50, "output_tokens": 12}}},
        ],
    });
    let response = client
        .post(format!("{}/runs/batch", server.otlp_http))
        .header("x-api-key", KEY_A)
        .json(&batch)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 202);
    // The root ends later, alone
    let response = client
        .patch(format!("{}/runs/root", server.otlp_http))
        .header("x-api-key", KEY_A)
        .json(&json!({"trace_id": "root", "end_time": "2026-01-01T00:00:01.000000", "outputs": {"answer": "ok"}}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 202);

    let rows = server
        .query_until(
            "from spans() | sort span.start_time asc | select span.name, span.trace_id, span.parent_id, span.kind, span.attributes.gen_ai.request.model, span.attributes.gen_ai.usage.output_tokens, span.attributes.gen_ai.conversation.id, span.resource.service_name",
            2,
        )
        .await;
    assert_eq!(rows[0]["span.name"], "agent");
    assert_eq!(rows[1]["span.name"], "ChatAnthropic");
    assert_eq!(rows[0]["span.trace_id"], rows[1]["span.trace_id"]);
    assert!(rows[1]["span.parent_id"].is_string());
    assert_eq!(
        rows[1]["span.attributes.gen_ai.request.model"],
        "claude-haiku-4"
    );
    assert_eq!(rows[1]["span.attributes.gen_ai.usage.output_tokens"], 12);
    assert_eq!(
        rows[1]["span.attributes.gen_ai.conversation.id"],
        "thread-1"
    );
    assert_eq!(rows[1]["span.resource.service_name"], "support-bot");

    // Without a key: 401
    let response = client
        .post(format!("{}/runs/batch", server.otlp_http))
        .json(&batch)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 401);
    server.stop().await;
}

#[tokio::test]
async fn ingest_key_in_the_path_for_clients_without_headers() {
    let dir = tempfile::tempdir().unwrap();
    let server = Running::start(config(dir.path())).await;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let spans = json!({"resourceSpans": [{
        "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "copilot-chat"}}]},
        "scopeSpans": [{"spans": [{
            "traceId": "5b8efff798038103d269b633813fc60c",
            "spanId": "eee19b7ec3c1b174",
            "name": "chat gpt-4o",
            "kind": 3,
            "startTimeUnixNano": (now - 1_000_000).to_string(),
            "endTimeUnixNano": now.to_string(),
        }]}],
    }]});
    let post = |key: &str| {
        reqwest::Client::new()
            .post(format!("{}/k/{key}/v1/traces", server.otlp_http))
            .json(&spans)
            .send()
    };
    assert_eq!(post("wrong").await.unwrap().status().as_u16(), 401);
    // Admin keys may ingest from a header, but never from the URL path
    let response = post(ADMIN_KEY).await.unwrap();
    assert_eq!(response.status().as_u16(), 403);
    let body: Value = response.json().await.unwrap();
    assert!(
        body["message"].as_str().unwrap().contains("ingest keys"),
        "{body}"
    );
    assert_eq!(post(KEY_A).await.unwrap().status().as_u16(), 200);
    let rows = server
        .query_until(
            "from spans() | select span.name, span.resource.service_name",
            1,
        )
        .await;
    assert_eq!(rows[0]["span.name"], "chat gpt-4o");
    server.stop().await;
}
