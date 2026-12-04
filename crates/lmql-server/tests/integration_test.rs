//! Integration tests for LMQL server HTTP API

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use lmql_core::{Config, Span};
use lmql_server::{api, state::ServerState};
use serde_json::json;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::sync::RwLock;
use tower::ServiceExt;

/// Create a test server state with temporary storage
async fn test_state() -> (Arc<RwLock<ServerState>>, TempDir) {
    let temp = TempDir::new().unwrap();
    let mut config = Config::default();
    config.storage.data_dir = temp.path().to_path_buf();
    config.ingest.max_batch_size = 2; // Small for testing

    let state = ServerState::new(config).await.unwrap();
    (Arc::new(RwLock::new(state)), temp)
}

/// Build the API router with authentication disabled.
///
/// Auth is enabled by default (see `AuthConfig::default`); these tests exercise
/// the API handlers themselves, so they opt out explicitly.
fn test_router(state: Arc<RwLock<ServerState>>) -> axum::Router {
    let auth = lmql_server::middleware::AuthConfig {
        enabled: false,
        ..Default::default()
    };
    api::router_with_config(
        state,
        lmql_server::middleware::RateLimitConfig::default(),
        auth,
    )
}

/// Ingest test spans into the server
async fn ingest_test_spans(state: &Arc<RwLock<ServerState>>, spans: Vec<Span>) {
    use lmql_server::state::PipelineMode;

    let state = state.read().await;
    match &state.pipeline {
        PipelineMode::Local(pipeline) => {
            let mut pipeline = pipeline.write().await;
            pipeline.ingest(spans).await.unwrap();
            pipeline.flush().await.unwrap();
        }
        PipelineMode::Distributed(pipeline) => {
            let mut pipeline = pipeline.write().await;
            pipeline.ingest(spans).await.unwrap();
            pipeline.flush().await.unwrap();
        }
        PipelineMode::ReadOnly(_) | PipelineMode::None => {
            panic!("Cannot ingest spans in query-only mode");
        }
    }
}

#[tokio::test]
async fn test_health_endpoint() {
    let (state, _temp) = test_state().await;
    let app = test_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["status"], "ok");
}

#[tokio::test]
async fn test_status_endpoint() {
    let (state, _temp) = test_state().await;
    let app = test_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["status"], "running");
    assert!(json["uptime_secs"].as_u64().is_some());
    assert!(json["stats"]["segment_count"].as_u64().is_some());
}

#[tokio::test]
async fn test_metrics_endpoint() {
    let (state, _temp) = test_state().await;
    let app = test_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();
    // Check for prometheus-formatted metrics
    assert!(text.contains("lmql_server_uptime_seconds"));
    assert!(text.contains("lmql_segments_total"));
}

#[tokio::test]
async fn test_query_explain_endpoint() {
    let (state, _temp) = test_state().await;
    let app = test_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/query/explain")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "query": "from spans() | where span.name = \"test\" | limit 10"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(json["plan"].as_str().is_some());
    assert!(json["plan"].as_str().unwrap().contains("Limit"));
}

#[tokio::test]
async fn test_query_parse_error() {
    let (state, _temp) = test_state().await;
    let app = test_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/query")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "query": "invalid query syntax !!!"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["code"], "PARSE_ERROR");
}

#[tokio::test]
async fn test_query_empty_result() {
    let (state, _temp) = test_state().await;
    let app = test_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/query")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "query": "from spans() | limit 10"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(json["rows"].as_array().unwrap().is_empty());
    assert_eq!(json["stats"]["rows_returned"], 0);
}

#[tokio::test]
async fn test_query_with_data() {
    let (state, _temp) = test_state().await;

    // Ingest some test spans
    let spans = vec![
        Span::new("operation-1", "test-project"),
        Span::new("operation-2", "test-project"),
        Span::new("operation-3", "test-project"),
    ];
    ingest_test_spans(&state, spans).await;

    let app = test_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/query")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "query": "from spans() | limit 10"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["rows"].as_array().unwrap().len(), 3);
    assert_eq!(json["stats"]["rows_returned"], 3);
}

#[tokio::test]
async fn test_query_with_filter() {
    let (state, _temp) = test_state().await;

    // Ingest some test spans
    let spans = vec![
        Span::new("target-op", "test-project"),
        Span::new("other-op", "test-project"),
        Span::new("target-op", "test-project"),
    ];
    ingest_test_spans(&state, spans).await;

    let app = test_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/query")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "query": "from spans() | where span.name = \"target-op\""
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["rows"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn test_query_with_limit() {
    let (state, _temp) = test_state().await;

    // Ingest more spans than limit
    let spans: Vec<Span> = (0..10)
        .map(|i| Span::new(format!("op-{}", i), "test-project"))
        .collect();
    ingest_test_spans(&state, spans).await;

    let app = test_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/query")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "query": "from spans() | limit 5"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["rows"].as_array().unwrap().len(), 5);
}
