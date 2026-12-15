//! End-to-end test of the runnable server: bind on ephemeral ports, ingest a
//! span over OTLP gRPC, query it back over the HTTP API, shut down.

use lmql_core::Config;
use lmql_server::Server;
use opentelemetry_proto::tonic::{
    collector::trace::v1::{trace_service_client::TraceServiceClient, ExportTraceServiceRequest},
    common::v1::{any_value, AnyValue, KeyValue},
    resource::v1::Resource,
    trace::v1::{span::SpanKind, status::StatusCode, ResourceSpans, ScopeSpans, Span, Status},
};
use serde_json::{json, Value};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const API_KEY: &str = "e2e-test-key";

fn string_attr(key: &str, value: &str) -> KeyValue {
    KeyValue {
        key: key.to_string(),
        key_strindex: 0,
        value: Some(AnyValue {
            value: Some(any_value::Value::StringValue(value.to_string())),
        }),
    }
}

fn export_request(span_name: &str) -> ExportTraceServiceRequest {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(Resource {
                attributes: vec![string_attr("service.name", "e2e-service")],
                dropped_attributes_count: 0,
                entity_refs: vec![],
            }),
            scope_spans: vec![ScopeSpans {
                scope: None,
                spans: vec![Span {
                    trace_id: vec![0xab; 16],
                    span_id: vec![0xcd; 8],
                    parent_span_id: vec![],
                    name: span_name.to_string(),
                    kind: SpanKind::Server as i32,
                    start_time_unix_nano: now - 5_000_000,
                    end_time_unix_nano: now,
                    attributes: vec![string_attr("llm.model", "gpt-e2e")],
                    events: vec![],
                    links: vec![],
                    status: Some(Status {
                        code: StatusCode::Ok as i32,
                        message: String::new(),
                    }),
                    trace_state: String::new(),
                    flags: 0,
                    dropped_attributes_count: 0,
                    dropped_events_count: 0,
                    dropped_links_count: 0,
                }],
                schema_url: String::new(),
            }],
            schema_url: String::new(),
        }],
    }
}

async fn query(client: &reqwest::Client, http: &str, lmql: &str) -> (u16, Value) {
    let response = client
        .post(format!("{}/query", http))
        .bearer_auth(API_KEY)
        .json(&json!({ "query": lmql }))
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    (status, response.json().await.unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn otlp_grpc_span_is_queryable_over_http() {
    let data = tempfile::tempdir().unwrap();
    let mut config = Config::default();
    config.storage.data_dir = data.path().to_path_buf();
    config.server.http_address = "127.0.0.1:0".into();
    config.server.otlp_address = "127.0.0.1:0".into();
    config.server.otlp_http_address = "127.0.0.1:0".into();
    config.server.metrics_address = "127.0.0.1:0".into();
    config.storage.segment_flush_interval = Duration::from_millis(100);
    config.auth.api_keys = vec![API_KEY.to_string()];
    config.maintenance.enabled = false;

    let bound = Server::new(config).bind().await.unwrap();
    let http = format!("http://{}", bound.http_addr().unwrap());
    let otlp = format!("http://{}", bound.otlp_addr().unwrap());
    let metrics = format!("http://{}", bound.metrics_addr().unwrap());

    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(bound.run(async move {
        let _ = stop_rx.await;
    }));

    let client = reqwest::Client::new();

    // /health is public; /query needs the API key
    let health = client.get(format!("{}/health", http)).send().await.unwrap();
    assert_eq!(health.status().as_u16(), 200);
    let unauthorized = client
        .post(format!("{}/query", http))
        .json(&json!({ "query": "from spans() | limit 1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status().as_u16(), 401);

    // With auth enabled, OTLP ingest needs a key too: unauthenticated
    // exports are refused, the API key (an admin key for ingest) works
    let mut otlp_client = TraceServiceClient::connect(otlp).await.unwrap();
    let status = otlp_client
        .export(export_request("e2e-llm-call"))
        .await
        .unwrap_err();
    assert_eq!(status.code(), tonic::Code::Unauthenticated);
    let mut request = tonic::Request::new(export_request("e2e-llm-call"));
    request.metadata_mut().insert(
        "authorization",
        format!("Bearer {}", API_KEY).parse().unwrap(),
    );
    let response = otlp_client.export(request).await.unwrap();
    assert!(response.get_ref().partial_success.is_none());

    // It becomes queryable once the flush ticker writes the segment
    let lmql = r#"from spans() | where span.name = "e2e-llm-call" | limit 10"#;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let rows = loop {
        let (status, body) = query(&client, &http, lmql).await;
        assert_eq!(status, 200, "query failed: {}", body);
        let rows = body["rows"].as_array().cloned().unwrap_or_default();
        if !rows.is_empty() {
            break rows;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "span not queryable within 20s"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(rows.len(), 1, "rows: {:?}", rows);
    let row = rows[0].to_string();
    assert!(row.contains("e2e-llm-call"), "row: {}", row);

    // The separate metrics listener serves Prometheus text
    let metrics_body = client
        .get(format!("{}/metrics", metrics))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        metrics_body.contains("lmql_spans_received_total 1"),
        "metrics: {}",
        metrics_body
    );

    // Graceful shutdown completes and releases the ports
    stop_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(30), server)
        .await
        .expect("server did not shut down")
        .unwrap()
        .unwrap();
    assert!(client.get(format!("{}/health", http)).send().await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unflushed_spans_survive_shutdown_and_restart() {
    let data = tempfile::tempdir().unwrap();
    let mut config = Config::default();
    config.storage.data_dir = data.path().to_path_buf();
    config.server.http_address = "127.0.0.1:0".into();
    config.server.otlp_address = "127.0.0.1:0".into();
    config.server.otlp_http_address = String::new();
    config.server.metrics_address = String::new();
    // Never flush on a timer: only shutdown writes the segment
    config.storage.segment_flush_interval = Duration::from_secs(3600);
    config.auth.enabled = false;
    config.maintenance.enabled = false;

    let bound = Server::new(config.clone()).bind().await.unwrap();
    assert!(bound.metrics_addr().is_none());
    let otlp = format!("http://{}", bound.otlp_addr().unwrap());
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(bound.run(async move {
        let _ = stop_rx.await;
    }));

    let mut otlp_client = TraceServiceClient::connect(otlp).await.unwrap();
    otlp_client
        .export(export_request("flushed-at-shutdown"))
        .await
        .unwrap();
    // Let the consumer take the batch, then stop
    tokio::time::sleep(Duration::from_millis(200)).await;
    stop_tx.send(()).unwrap();
    server.await.unwrap().unwrap();

    // Restart on the same data directory: the span was flushed at shutdown
    // (or replayed from the WAL) and is queryable
    let bound = Server::new(config).bind().await.unwrap();
    let http = format!("http://{}", bound.http_addr().unwrap());
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(bound.run(async move {
        let _ = stop_rx.await;
    }));
    let (status, body) = query(
        &reqwest::Client::new(),
        &http,
        r#"from spans() | where span.name = "flushed-at-shutdown""#,
    )
    .await;
    assert_eq!(status, 200, "{}", body);
    assert_eq!(body["rows"].as_array().map(Vec::len), Some(1), "{}", body);
    stop_tx.send(()).unwrap();
    server.await.unwrap().unwrap();
}

/// Status and body of `lmql` sent with `key` (None: no Authorization).
async fn query_as(http: &str, key: Option<&str>, lmql: &str) -> (u16, Value) {
    let mut request = reqwest::Client::new()
        .post(format!("{}/query", http))
        .json(&json!({ "query": lmql }));
    if let Some(key) = key {
        request = request.bearer_auth(key);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    (status, response.json().await.unwrap())
}

fn file_source_config(data: &std::path::Path) -> Config {
    let mut config = Config::default();
    config.storage.data_dir = data.to_path_buf();
    config.server.http_address = "127.0.0.1:0".into();
    config.server.otlp_address = "127.0.0.1:0".into();
    config.server.otlp_http_address = String::new();
    config.server.metrics_address = String::new();
    config.maintenance.enabled = false;
    config
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn file_sources_are_off_unless_roots_are_configured() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("files");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("data.csv"), "name,n\nalpha,1\n").unwrap();
    let secret = tmp.path().join("secret.csv");
    std::fs::write(&secret, "name,n\nsecret,2\n").unwrap();
    let inside = format!("SELECT * FROM csv('{}')", root.join("data.csv").display());
    let outside = format!("SELECT * FROM csv('{}')", secret.display());

    // Default, without authentication: no file is readable
    let mut config = file_source_config(&tmp.path().join("data1"));
    config.auth.enabled = false;
    let bound = Server::new(config).bind().await.unwrap();
    let http = format!("http://{}", bound.http_addr().unwrap());
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(bound.run(async move {
        let _ = stop_rx.await;
    }));
    for q in [
        &inside,
        &outside,
        &"SELECT * FROM parquet('/etc/passwd')".to_string(),
    ] {
        let (s, b) = query_as(&http, None, q).await;
        assert_eq!(s, 403, "{q}: {b}");
    }
    stop_tx.send(()).unwrap();
    server.await.unwrap().unwrap();

    // With a root and an admin key: files inside it only
    let mut config = file_source_config(&tmp.path().join("data2"));
    config.auth.api_keys = vec![API_KEY.to_string()];
    config.query.file_source_roots = vec![root.clone()];
    let bound = Server::new(config).bind().await.unwrap();
    let http = format!("http://{}", bound.http_addr().unwrap());
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(bound.run(async move {
        let _ = stop_rx.await;
    }));
    let (s, b) = query_as(&http, Some(API_KEY), &inside).await;
    assert_eq!(s, 200, "{b}");
    assert!(b["rows"].to_string().contains("alpha"), "{b}");
    let (s, b) = query_as(&http, Some(API_KEY), "SELECT * FROM csv('data.csv')").await;
    assert_eq!(s, 200, "{b}");
    for q in [
        outside.clone(),
        "SELECT * FROM csv('../secret.csv')".to_string(),
        "SELECT * FROM csv('/etc/passwd')".to_string(),
        "SELECT * FROM csv('file:///etc/passwd')".to_string(),
    ] {
        let (s, b) = query_as(&http, Some(API_KEY), &q).await;
        assert_eq!(s, 403, "{q}: {b}");
        assert!(!b.to_string().contains("secret,"), "{q}: {b}");
    }
    stop_tx.send(()).unwrap();
    server.await.unwrap().unwrap();
}
