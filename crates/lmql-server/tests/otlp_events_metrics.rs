//! End-to-end tests of OTLP logs and metrics: export over gRPC and OTLP/HTTP
//! (protobuf, JSON, gzip), query back with `from events()` / `from
//! metrics()`, ingest-key authentication and project scoping, and
//! persistence across a restart.

use flate2::write::GzEncoder;
use lmql_core::{Config, IngestKeyConfig};
use lmql_server::Server;
use opentelemetry_proto::tonic::{
    collector::{
        logs::v1::{
            logs_service_client::LogsServiceClient, ExportLogsServiceRequest,
            ExportLogsServiceResponse,
        },
        metrics::v1::{
            metrics_service_client::MetricsServiceClient, ExportMetricsServiceRequest,
            ExportMetricsServiceResponse,
        },
        trace::v1::{trace_service_client::TraceServiceClient, ExportTraceServiceRequest},
    },
    common::v1::{any_value, AnyValue, InstrumentationScope, KeyValue},
    logs::v1::{LogRecord, ResourceLogs, ScopeLogs},
    metrics::v1::{
        metric, number_data_point, AggregationTemporality, Histogram, HistogramDataPoint, Metric,
        NumberDataPoint, ResourceMetrics, ScopeMetrics, Sum,
    },
    resource::v1::Resource,
};
use prost::Message;
use serde_json::{json, Value};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const ADMIN_KEY: &str = "admin-api-key";
const KEY_A: &str = "lms_ingest_team_a";
const KEY_B: &str = "lms_ingest_team_b";

fn now_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64
}

fn kv(key: &str, value: any_value::Value) -> KeyValue {
    KeyValue {
        key: key.to_string(),
        key_strindex: 0,
        value: Some(AnyValue { value: Some(value) }),
    }
}

fn s(v: &str) -> any_value::Value {
    any_value::Value::StringValue(v.to_string())
}

fn resource(service: &str) -> Option<Resource> {
    Some(Resource {
        attributes: vec![kv("service.name", s(service))],
        dropped_attributes_count: 0,
        entity_refs: vec![],
    })
}

/// A log batch shaped like Claude Code's: body is the event name, plus an
/// `event.name` attribute and session/token attributes.
fn logs_request(event: &str, session: &str, count: usize) -> ExportLogsServiceRequest {
    let now = now_nanos();
    let records = (0..count)
        .map(|i| LogRecord {
            time_unix_nano: now - 1_000_000 * i as u64,
            observed_time_unix_nano: now,
            severity_number: 9,
            severity_text: String::new(),
            body: Some(AnyValue {
                value: Some(s(&format!("test.{}", event))),
            }),
            attributes: vec![
                kv("event.name", s(event)),
                kv("session.id", s(session)),
                kv("input_tokens", any_value::Value::IntValue(100 + i as i64)),
                kv("cost_usd", any_value::Value::DoubleValue(0.25)),
            ],
            dropped_attributes_count: 0,
            flags: 0,
            trace_id: vec![],
            span_id: vec![],
            event_name: String::new(),
        })
        .collect();
    ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: resource("test-harness"),
            scope_logs: vec![ScopeLogs {
                scope: Some(InstrumentationScope {
                    name: "test.events".into(),
                    ..Default::default()
                }),
                log_records: records,
                schema_url: String::new(),
            }],
            schema_url: String::new(),
        }],
    }
}

fn metrics_request(name: &str, values: &[i64]) -> ExportMetricsServiceRequest {
    let now = now_nanos();
    let points = values
        .iter()
        .map(|v| NumberDataPoint {
            attributes: vec![kv("type", s("input"))],
            start_time_unix_nano: now - 60_000_000_000,
            time_unix_nano: now,
            value: Some(number_data_point::Value::AsInt(*v)),
            ..Default::default()
        })
        .collect();
    ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            resource: resource("test-harness"),
            scope_metrics: vec![ScopeMetrics {
                scope: None,
                metrics: vec![
                    Metric {
                        name: name.to_string(),
                        unit: "tokens".into(),
                        data: Some(metric::Data::Sum(Sum {
                            data_points: points,
                            aggregation_temporality: AggregationTemporality::Delta as i32,
                            is_monotonic: true,
                        })),
                        ..Default::default()
                    },
                    Metric {
                        name: format!("{}.latency", name),
                        data: Some(metric::Data::Histogram(Histogram {
                            data_points: vec![HistogramDataPoint {
                                time_unix_nano: now,
                                count: 4,
                                sum: Some(10.0),
                                bucket_counts: vec![1, 3],
                                explicit_bounds: vec![2.0],
                                ..Default::default()
                            }],
                            aggregation_temporality: AggregationTemporality::Cumulative as i32,
                        })),
                        ..Default::default()
                    },
                ],
                schema_url: String::new(),
            }],
            schema_url: String::new(),
        }],
    }
}

/// OTLP/JSON body of a log batch (hex ids, string 64-bit integers).
fn logs_json(event: &str, session: &str) -> Value {
    json!({
        "resourceLogs": [{
            "resource": { "attributes": [
                { "key": "service.name", "value": { "stringValue": "json-harness" } }
            ]},
            "scopeLogs": [{
                "scope": { "name": "json.events" },
                "logRecords": [{
                    "timeUnixNano": now_nanos().to_string(),
                    "severityText": "INFO",
                    "body": { "stringValue": format!("test.{}", event) },
                    "traceId": "5b8efff798038103d269b633813fc60c",
                    "spanId": "eee19b7ec3c1b174",
                    "attributes": [
                        { "key": "event.name", "value": { "stringValue": event } },
                        { "key": "session.id", "value": { "stringValue": session } },
                        { "key": "input_tokens", "value": { "intValue": "7" } }
                    ]
                }]
            }]
        }]
    })
}

fn metrics_json(name: &str, value: f64) -> Value {
    json!({
        "resourceMetrics": [{
            "resource": { "attributes": [
                { "key": "service.name", "value": { "stringValue": "json-harness" } }
            ]},
            "scopeMetrics": [{
                "metrics": [{
                    "name": name,
                    "unit": "USD",
                    "sum": {
                        "aggregationTemporality": 2,
                        "isMonotonic": true,
                        "dataPoints": [{
                            "timeUnixNano": now_nanos().to_string(),
                            "asDouble": value,
                            "attributes": [{ "key": "model", "value": { "stringValue": "m1" } }]
                        }]
                    }
                }]
            }]
        }]
    })
}

fn traces_json(name: &str) -> Value {
    let now = now_nanos();
    json!({
        "resourceSpans": [{
            "resource": { "attributes": [
                { "key": "service.name", "value": { "stringValue": "json-harness" } }
            ]},
            "scopeSpans": [{
                "spans": [{
                    "traceId": "0af7651916cd43dd8448eb211c80319c",
                    "spanId": "b7ad6b7169203331",
                    "name": name,
                    "kind": 2,
                    "startTimeUnixNano": (now - 1_000_000).to_string(),
                    "endTimeUnixNano": now.to_string()
                }]
            }]
        }]
    })
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut gz = GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(bytes).unwrap();
    gz.finish().unwrap()
}

fn base_config(data: &std::path::Path) -> Config {
    let mut config = Config::default();
    config.storage.data_dir = data.to_path_buf();
    config.server.http_address = "127.0.0.1:0".into();
    config.server.otlp_address = "127.0.0.1:0".into();
    config.server.otlp_http_address = "127.0.0.1:0".into();
    config.server.metrics_address = String::new();
    config.storage.segment_flush_interval = Duration::from_millis(100);
    config.maintenance.enabled = false;
    config
}

fn auth_config(data: &std::path::Path) -> Config {
    let mut config = base_config(data);
    config.auth.enabled = true;
    config.auth.api_keys = vec![ADMIN_KEY.to_string()];
    config.auth.ingest_keys = vec![
        IngestKeyConfig::parse(&format!("team-a={}", KEY_A)).unwrap(),
        IngestKeyConfig {
            project: "team-b".into(),
            key: None,
            key_sha256: Some(format!(
                "{:x}",
                <sha2::Sha256 as sha2::Digest>::digest(KEY_B.as_bytes())
            )),
        },
    ];
    config
}

struct Running {
    http: String,
    grpc: String,
    otlp_http: String,
    stop: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<lmql_core::Result<()>>,
}

impl Running {
    async fn start(config: Config) -> Self {
        let bound = Server::new(config).bind().await.unwrap();
        let http = format!("http://{}", bound.http_addr().unwrap());
        let grpc = format!("http://{}", bound.otlp_addr().unwrap());
        let otlp_http = format!("http://{}", bound.otlp_http_addr().unwrap());
        let (stop, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(bound.run(async move {
            let _ = stop_rx.await;
        }));
        Self {
            http,
            grpc,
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

    async fn query(&self, lmql: &str) -> Vec<Value> {
        let response = reqwest::Client::new()
            .post(format!("{}/query", self.http))
            .bearer_auth(ADMIN_KEY)
            .json(&json!({ "query": lmql }))
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        let body: Value = response.json().await.unwrap();
        assert_eq!(status, 200, "query {:?} failed: {}", lmql, body);
        body["rows"].as_array().cloned().unwrap_or_default()
    }

    /// Poll `lmql` until it returns `expected` rows.
    async fn query_until(&self, lmql: &str, expected: usize) -> Vec<Value> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let rows = self.query(lmql).await;
            if rows.len() == expected {
                return rows;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{:?} returned {} rows, expected {}: {:?}",
                lmql,
                rows.len(),
                expected,
                rows
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn post(
        &self,
        signal: &str,
        body: Vec<u8>,
        headers: &[(&str, &str)],
    ) -> reqwest::Response {
        let mut request = reqwest::Client::new()
            .post(format!("{}/v1/{}", self.otlp_http, signal))
            .body(body);
        for (k, v) in headers {
            request = request.header(*k, *v);
        }
        request.send().await.unwrap()
    }
}

fn with_key<T>(message: T, key: &str) -> tonic::Request<T> {
    let mut request = tonic::Request::new(message);
    request
        .metadata_mut()
        .insert("authorization", format!("Bearer {}", key).parse().unwrap());
    request
}

fn row_map(rows: &[Value], key: &str, value: &str) -> std::collections::BTreeMap<String, Value> {
    rows.iter()
        .map(|r| {
            (
                r[key].as_str().unwrap_or("null").to_string(),
                r[value].clone(),
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn logs_and_metrics_over_grpc_and_http_are_queryable() {
    let data = tempfile::tempdir().unwrap();
    let server = Running::start(auth_config(data.path())).await;

    // gRPC: logs and metrics with a project key in `authorization`
    let mut logs = LogsServiceClient::connect(server.grpc.clone())
        .await
        .unwrap();
    let response = logs
        .export(with_key(logs_request("grpc_event", "s-grpc", 3), KEY_A))
        .await
        .unwrap();
    assert!(response.get_ref().partial_success.is_none());
    let mut metrics = MetricsServiceClient::connect(server.grpc.clone())
        .await
        .unwrap();
    metrics
        .export(with_key(metrics_request("grpc.tokens", &[10, 20]), KEY_A))
        .await
        .unwrap();

    // HTTP protobuf, gzip, key in x-lmstore-key; x-lmql-project is ignored
    // for project keys
    let body = gzip(&logs_request("http_pb_event", "s-pb", 2).encode_to_vec());
    let response = server
        .post(
            "logs",
            body,
            &[
                ("content-type", "application/x-protobuf"),
                ("content-encoding", "gzip"),
                ("x-lmstore-key", KEY_A),
                ("x-lmql-project", "not-team-a"),
            ],
        )
        .await;
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(
        response.headers()["content-type"].to_str().unwrap(),
        "application/x-protobuf"
    );
    let decoded = ExportLogsServiceResponse::decode(response.bytes().await.unwrap()).unwrap();
    assert!(decoded.partial_success.is_none());

    let response = server
        .post(
            "metrics",
            metrics_request("http.tokens", &[5]).encode_to_vec(),
            &[
                ("content-type", "application/x-protobuf"),
                ("authorization", &format!("Bearer {}", KEY_A)),
            ],
        )
        .await;
    assert_eq!(response.status().as_u16(), 200);
    ExportMetricsServiceResponse::decode(response.bytes().await.unwrap()).unwrap();

    // HTTP JSON (team-b's pre-hashed key)
    let auth_b = format!("Bearer {}", KEY_B);
    let json_headers = [
        ("content-type", "application/json"),
        ("authorization", auth_b.as_str()),
    ];
    for (signal, body) in [
        ("logs", logs_json("http_json_event", "s-json")),
        ("metrics", metrics_json("json.cost", 1.5)),
        ("traces", traces_json("json-span")),
    ] {
        let response = server
            .post(signal, serde_json::to_vec(&body).unwrap(), &json_headers)
            .await;
        assert_eq!(response.status().as_u16(), 200, "{}", signal);
        assert_eq!(
            response.headers()["content-type"].to_str().unwrap(),
            "application/json"
        );
        let reply: Value = response.json().await.unwrap();
        assert!(reply.get("partialSuccess").is_none(), "{}", reply);
    }

    // Events: names, projects and promoted columns
    let rows = server
        .query_until(
            "from events() | summarize n = count() by event.name, event.project",
            3,
        )
        .await;
    let counts = row_map(&rows, "event.name", "n");
    assert_eq!(counts["test.grpc_event"], json!(3));
    assert_eq!(counts["test.http_pb_event"], json!(2));
    assert_eq!(counts["test.http_json_event"], json!(1));
    let projects = row_map(&rows, "event.name", "event.project");
    assert_eq!(projects["test.grpc_event"], json!("team-a"));
    assert_eq!(projects["test.http_pb_event"], json!("team-a"));
    assert_eq!(projects["test.http_json_event"], json!("team-b"));

    // Attribute filters, sums over attributes, project argument
    let rows = server
        .query(
            r#"from events() | where event.attributes.session.id = "s-grpc" | summarize tokens = sum(event.attributes.input_tokens), cost = sum(event.attributes.cost_usd)"#,
        )
        .await;
    assert_eq!(rows[0]["tokens"], json!(303.0), "{:?}", rows);
    assert_eq!(rows[0]["cost"], json!(0.75), "{:?}", rows);
    let rows = server
        .query(r#"from events(project = "team-b") | select event.name, event.trace_id, event.severity, event.service_name"#)
        .await;
    assert_eq!(rows.len(), 1, "{:?}", rows);
    assert_eq!(
        rows[0]["event.trace_id"],
        json!("5b8efff798038103d269b633813fc60c")
    );
    assert_eq!(rows[0]["event.severity"], json!("INFO"));
    assert_eq!(rows[0]["event.service_name"], json!("json-harness"));
    let rows = server
        .query(
            r#"from events() | where event.time > ago(1h) and event.severity_number = 9 | limit 2"#,
        )
        .await;
    assert_eq!(rows.len(), 2);
    // Canonical columns exist (null until harness profiles fill them in)
    assert_eq!(rows[0]["event.session_id"], Value::Null);

    // Metrics
    let rows = server
        .query_until(
            "from metrics() | summarize total = sum(metric.value), points = count() by metric.name, metric.project | sort by metric.name",
            5,
        )
        .await;
    let totals = row_map(&rows, "metric.name", "total");
    assert_eq!(totals["grpc.tokens"], json!(30.0));
    assert_eq!(totals["http.tokens"], json!(5.0));
    assert_eq!(totals["json.cost"], json!(1.5));
    let names: Vec<_> = rows.iter().map(|r| r["metric.name"].clone()).collect();
    let mut sorted = names.clone();
    sorted.sort_by_key(|v| v.to_string());
    assert_eq!(names, sorted, "sort after summarize");
    let rows = server
        .query(r#"from metrics() | where metric.kind = "histogram" and metric.name = "grpc.tokens.latency" | select metric.count, metric.sum, metric.bucket_counts, metric.temporality"#)
        .await;
    assert_eq!(rows.len(), 1, "{:?}", rows);
    assert_eq!(rows[0]["metric.count"], json!(4));
    assert_eq!(rows[0]["metric.sum"], json!(10.0));
    assert_eq!(rows[0]["metric.bucket_counts"], json!("[1,3]"));
    assert_eq!(rows[0]["metric.temporality"], json!("cumulative"));
    let rows = server
        .query(r#"from metrics() | where metric.name = "json.cost" | select metric.project, metric.temporality, metric.attributes.model, metric.unit"#)
        .await;
    assert_eq!(
        rows,
        vec![json!({
            "metric.project": "team-b",
            "metric.temporality": "cumulative",
            "metric.attributes.model": "m1",
            "metric.unit": "USD"
        })]
    );

    // Spans over OTLP/HTTP JSON
    let rows = server
        .query_until(r#"from spans() | where span.name = "json-span""#, 1)
        .await;
    assert_eq!(rows[0]["span.project"], json!("team-b"));

    // SQL form
    let rows = server.query("SELECT * FROM events").await;
    assert_eq!(rows.len(), 6);

    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ingest_requires_a_valid_key_on_both_transports() {
    let data = tempfile::tempdir().unwrap();
    let server = Running::start(auth_config(data.path())).await;

    // gRPC: missing and wrong keys
    let mut logs = LogsServiceClient::connect(server.grpc.clone())
        .await
        .unwrap();
    let status = logs
        .export(logs_request("denied", "x", 1))
        .await
        .unwrap_err();
    assert_eq!(status.code(), tonic::Code::Unauthenticated);
    let status = logs
        .export(with_key(logs_request("denied", "x", 1), "wrong"))
        .await
        .unwrap_err();
    assert_eq!(status.code(), tonic::Code::Unauthenticated);
    let mut traces = TraceServiceClient::connect(server.grpc.clone())
        .await
        .unwrap();
    let status = traces
        .export(ExportTraceServiceRequest::default())
        .await
        .unwrap_err();
    assert_eq!(status.code(), tonic::Code::Unauthenticated);
    let mut metrics = MetricsServiceClient::connect(server.grpc.clone())
        .await
        .unwrap();
    let status = metrics
        .export(metrics_request("denied", &[1]))
        .await
        .unwrap_err();
    assert_eq!(status.code(), tonic::Code::Unauthenticated);

    // HTTP: missing and wrong keys, both encodings
    let pb = logs_request("denied", "x", 1).encode_to_vec();
    for headers in [
        vec![("content-type", "application/x-protobuf")],
        vec![
            ("content-type", "application/x-protobuf"),
            ("authorization", "Bearer wrong"),
        ],
    ] {
        let response = server.post("logs", pb.clone(), &headers).await;
        assert_eq!(response.status().as_u16(), 401);
    }
    let response = server
        .post(
            "metrics",
            serde_json::to_vec(&metrics_json("denied", 1.0)).unwrap(),
            &[
                ("content-type", "application/json"),
                ("x-lmstore-key", "wrong"),
            ],
        )
        .await;
    assert_eq!(response.status().as_u16(), 401);
    let error: Value = response.json().await.unwrap();
    assert_eq!(error["code"], json!(16));

    // Ingest keys are not query keys
    let response = reqwest::Client::new()
        .post(format!("{}/query", server.http))
        .bearer_auth(KEY_A)
        .json(&json!({ "query": "from events()" }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 401);

    // Project mapping: key A's project wins over the header and the
    // resource; an admin (API) key may pick the project with the header
    let mut request = with_key(logs_request("scoped", "x", 1), KEY_A);
    request
        .metadata_mut()
        .insert("x-lmql-project", "team-b".parse().unwrap());
    logs.export(request).await.unwrap();
    let mut request = with_key(logs_request("admin", "x", 1), ADMIN_KEY);
    request
        .metadata_mut()
        .insert("x-lmql-project", "ops".parse().unwrap());
    logs.export(request).await.unwrap();
    let response = server
        .post(
            "logs",
            logs_request("admin_default", "x", 1).encode_to_vec(),
            &[
                ("content-type", "application/x-protobuf"),
                ("x-api-key", ADMIN_KEY),
            ],
        )
        .await;
    assert_eq!(response.status().as_u16(), 200);

    let rows = server
        .query_until(
            "from events() | summarize n = count() by event.name, event.project",
            3,
        )
        .await;
    let projects = row_map(&rows, "event.name", "event.project");
    assert_eq!(projects["test.scoped"], json!("team-a"));
    assert_eq!(projects["test.admin"], json!("ops"));
    // Without a header an admin key keeps the resource-derived project
    assert_eq!(projects["test.admin_default"], json!("test-harness"));
    assert!(!projects.contains_key("test.denied"));

    // Bad requests
    let response = server
        .post(
            "logs",
            b"{not json".to_vec(),
            &[
                ("content-type", "application/json"),
                ("x-lmstore-key", KEY_A),
            ],
        )
        .await;
    assert_eq!(response.status().as_u16(), 400);
    let response = server
        .post("logs", vec![], &[("content-type", "text/plain")])
        .await;
    assert_eq!(response.status().as_u16(), 415);

    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn events_and_metrics_survive_a_restart() {
    let data = tempfile::tempdir().unwrap();
    let mut config = base_config(data.path());
    config.auth.enabled = false;
    // Never flush on a timer: shutdown writes the segments
    config.storage.segment_flush_interval = Duration::from_secs(3600);

    let server = Running::start(config.clone()).await;
    let mut logs = LogsServiceClient::connect(server.grpc.clone())
        .await
        .unwrap();
    // Without auth, x-lmql-project is honoured
    let mut request = tonic::Request::new(logs_request("persisted", "s1", 2));
    request
        .metadata_mut()
        .insert("x-lmql-project", "local".parse().unwrap());
    logs.export(request).await.unwrap();
    let response = server
        .post(
            "metrics",
            gzip(&metrics_request("persisted.tokens", &[1, 2, 3]).encode_to_vec()),
            &[
                ("content-type", "application/x-protobuf"),
                ("content-encoding", "gzip"),
            ],
        )
        .await;
    assert_eq!(response.status().as_u16(), 200);
    // Visible before any flush (served from the ingest buffer)
    let rows = server.query("from events()").await;
    assert_eq!(rows.len(), 2);
    server.stop().await;

    let server = Running::start(config).await;
    let rows = server
        .query(r#"from events(project = "local") | where event.name = "test.persisted""#)
        .await;
    assert_eq!(rows.len(), 2, "{:?}", rows);
    let rows = server
        .query(r#"from metrics() | where metric.name = "persisted.tokens" | summarize total = sum(metric.value)"#)
        .await;
    assert_eq!(rows[0]["total"], json!(6.0));
    server.stop().await;

    // The records live under records/ in the storage root, next to (not
    // inside) the span segments
    assert!(data
        .path()
        .join("records/events/manifests/CURRENT")
        .exists());
    assert!(data
        .path()
        .join("records/metrics/manifests/CURRENT")
        .exists());
}
