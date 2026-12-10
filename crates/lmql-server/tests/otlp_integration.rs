//! Integration tests for OTLP gRPC receiver

use lmql_ingest::{OtlpReceiver, SpanReceiver};
use opentelemetry_proto::tonic::{
    collector::trace::v1::{
        trace_service_client::TraceServiceClient, ExportTraceServiceRequest,
        ExportTraceServiceResponse,
    },
    common::v1 as otlp_common,
    resource::v1 as otlp_resource,
    trace::v1 as otlp_trace,
};
use std::net::SocketAddr;
use std::time::Duration;
use tonic::transport::Channel;
use tonic::{Request, Response};

/// Create a test OTLP export request with sample spans
fn make_test_export_request(service_name: &str, span_names: &[&str]) -> ExportTraceServiceRequest {
    let spans: Vec<otlp_trace::Span> = span_names
        .iter()
        .enumerate()
        .map(|(i, name)| otlp_trace::Span {
            trace_id: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, i as u8],
            span_id: vec![1, 2, 3, 4, 5, 6, 7, i as u8],
            parent_span_id: vec![],
            name: name.to_string(),
            kind: otlp_trace::span::SpanKind::Server as i32,
            start_time_unix_nano: 1_000_000_000_000,
            end_time_unix_nano: 2_000_000_000_000,
            attributes: vec![
                otlp_common::KeyValue {
                    key: "http.method".to_string(),
                    key_strindex: 0,
                    value: Some(otlp_common::AnyValue {
                        value: Some(otlp_common::any_value::Value::StringValue(
                            "GET".to_string(),
                        )),
                    }),
                },
                otlp_common::KeyValue {
                    key: "http.status_code".to_string(),
                    key_strindex: 0,
                    value: Some(otlp_common::AnyValue {
                        value: Some(otlp_common::any_value::Value::IntValue(200)),
                    }),
                },
            ],
            events: vec![],
            links: vec![],
            status: Some(otlp_trace::Status {
                code: otlp_trace::status::StatusCode::Ok as i32,
                message: String::new(),
            }),
            trace_state: String::new(),
            flags: 0,
            dropped_attributes_count: 0,
            dropped_events_count: 0,
            dropped_links_count: 0,
        })
        .collect();

    ExportTraceServiceRequest {
        resource_spans: vec![otlp_trace::ResourceSpans {
            resource: Some(otlp_resource::Resource {
                attributes: vec![otlp_common::KeyValue {
                    key: "service.name".to_string(),
                    key_strindex: 0,
                    value: Some(otlp_common::AnyValue {
                        value: Some(otlp_common::any_value::Value::StringValue(
                            service_name.to_string(),
                        )),
                    }),
                }],
                dropped_attributes_count: 0,
                entity_refs: vec![],
            }),
            scope_spans: vec![otlp_trace::ScopeSpans {
                scope: None,
                spans,
                schema_url: String::new(),
            }],
            schema_url: String::new(),
        }],
    }
}

#[tokio::test]
async fn test_otlp_receiver_standalone() {
    // Create receiver and sender
    let (mut rx, tx) = SpanReceiver::new(100);
    let receiver = OtlpReceiver::new(tx, "test-project");

    // Find an available port
    let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    let bound_addr = listener.local_addr().unwrap();
    drop(listener);

    // Start gRPC server
    let server_handle = tokio::spawn({
        let addr = bound_addr;
        async move {
            tonic::transport::Server::builder()
                .add_service(receiver.into_service())
                .serve(addr)
                .await
                .unwrap();
        }
    });

    // Give server time to start
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Connect gRPC client
    let channel = Channel::from_shared(format!("http://{}", bound_addr))
        .unwrap()
        .connect()
        .await
        .unwrap();

    let mut client = TraceServiceClient::new(channel);

    // Send test spans
    let export_request = make_test_export_request("test-service", &["span-1", "span-2", "span-3"]);
    let response: Response<ExportTraceServiceResponse> =
        client.export(export_request).await.unwrap();

    // Verify success response
    assert!(response.get_ref().partial_success.is_none());

    // Receive spans from channel
    let spans = rx.recv().await.unwrap();
    assert_eq!(spans.len(), 3);

    // Verify span data
    assert_eq!(spans[0].name, "span-1");
    assert_eq!(spans[1].name, "span-2");
    assert_eq!(spans[2].name, "span-3");

    // Verify project (falls back to service.name)
    assert_eq!(spans[0].project, "test-service");

    // Verify attributes
    assert!(spans[0].attributes.contains_key("http.method"));
    assert!(spans[0].attributes.contains_key("http.status_code"));

    // Cleanup
    server_handle.abort();
}

#[tokio::test]
async fn test_otlp_receiver_with_project_header() {
    let (mut rx, tx) = SpanReceiver::new(100);
    let receiver = OtlpReceiver::new(tx, "default-project");

    let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    let bound_addr = listener.local_addr().unwrap();
    drop(listener);

    let server_handle = tokio::spawn({
        let addr = bound_addr;
        async move {
            tonic::transport::Server::builder()
                .add_service(receiver.into_service())
                .serve(addr)
                .await
                .unwrap();
        }
    });

    tokio::time::sleep(Duration::from_millis(100)).await;

    let channel = Channel::from_shared(format!("http://{}", bound_addr))
        .unwrap()
        .connect()
        .await
        .unwrap();

    let mut client = TraceServiceClient::new(channel);

    // Send with project header
    let export_request = make_test_export_request("service-name", &["test-span"]);
    let mut request: Request<ExportTraceServiceRequest> = Request::new(export_request);
    request
        .metadata_mut()
        .insert("x-lmql-project", "custom-project".parse().unwrap());

    let _: Response<ExportTraceServiceResponse> = client.export(request).await.unwrap();

    let spans = rx.recv().await.unwrap();
    assert_eq!(spans.len(), 1);
    // Header should override service.name
    assert_eq!(spans[0].project, "custom-project");

    server_handle.abort();
}

#[tokio::test]
async fn test_otlp_receiver_multiple_exports() {
    let (mut rx, tx) = SpanReceiver::new(100);
    let receiver = OtlpReceiver::new(tx, "test-project");

    let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    let bound_addr = listener.local_addr().unwrap();
    drop(listener);

    let server_handle = tokio::spawn({
        let addr = bound_addr;
        async move {
            tonic::transport::Server::builder()
                .add_service(receiver.into_service())
                .serve(addr)
                .await
                .unwrap();
        }
    });

    tokio::time::sleep(Duration::from_millis(100)).await;

    let channel = Channel::from_shared(format!("http://{}", bound_addr))
        .unwrap()
        .connect()
        .await
        .unwrap();

    let mut client = TraceServiceClient::new(channel);

    // Send multiple export requests
    for i in 0..3 {
        let export_request =
            make_test_export_request(&format!("service-{}", i), &[&format!("span-batch-{}", i)]);
        let _: Response<ExportTraceServiceResponse> = client.export(export_request).await.unwrap();
    }

    // Receive all batches
    let mut total_spans = 0;
    for _ in 0..3 {
        let spans = rx.recv().await.unwrap();
        total_spans += spans.len();
    }

    assert_eq!(total_spans, 3);

    server_handle.abort();
}
