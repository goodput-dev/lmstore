//! OTLP TraceService gRPC implementation

use opentelemetry_proto::tonic::collector::trace::v1::{
    trace_service_server::{TraceService, TraceServiceServer},
    ExportTraceServiceRequest, ExportTraceServiceResponse,
};
use std::sync::atomic::{AtomicU64, Ordering};
use tonic::{Request, Response, Status};
use tracing::{debug, error, instrument};

use crate::receiver::SpanSender;

use super::convert::{convert_resource_spans, convert_resource_spans_with_project};

/// OTLP receiver implementing the TraceService gRPC service
pub struct OtlpReceiver {
    /// Channel sender for forwarding spans to the ingest pipeline
    sender: SpanSender,
    /// Default project for spans without explicit project
    default_project: String,
    /// Statistics: total spans received
    spans_received: AtomicU64,
    /// Statistics: total requests received
    requests_received: AtomicU64,
}

impl OtlpReceiver {
    /// Create a new OTLP receiver
    pub fn new(sender: SpanSender, default_project: impl Into<String>) -> Self {
        Self {
            sender,
            default_project: default_project.into(),
            spans_received: AtomicU64::new(0),
            requests_received: AtomicU64::new(0),
        }
    }

    /// Convert this receiver into a tonic service
    pub fn into_service(self) -> TraceServiceServer<Self> {
        TraceServiceServer::new(self)
    }

    /// Get statistics
    pub fn stats(&self) -> OtlpStats {
        OtlpStats {
            spans_received: self.spans_received.load(Ordering::Relaxed),
            requests_received: self.requests_received.load(Ordering::Relaxed),
        }
    }

    /// Extract project from gRPC metadata
    /// Returns (project_string, is_explicit) - where is_explicit is true if from header
    fn extract_project_from_metadata<T>(&self, request: &Request<T>) -> (String, bool) {
        match request
            .metadata()
            .get("x-lmql-project")
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.is_empty())
        {
            Some(project) => (project.to_string(), true),
            None => (self.default_project.clone(), false),
        }
    }
}

/// OTLP receiver statistics
#[derive(Debug, Clone, Default)]
pub struct OtlpStats {
    /// Total spans received
    pub spans_received: u64,
    /// Total export requests received
    pub requests_received: u64,
}

#[tonic::async_trait]
impl TraceService for OtlpReceiver {
    #[instrument(skip(self, request), fields(spans_count))]
    async fn export(
        &self,
        request: Request<ExportTraceServiceRequest>,
    ) -> Result<Response<ExportTraceServiceResponse>, Status> {
        self.requests_received.fetch_add(1, Ordering::Relaxed);

        // Extract project from metadata header, falling back to default
        let (project, is_explicit) = self.extract_project_from_metadata(&request);

        let inner = request.into_inner();

        // Convert all OTLP spans to lmql_core::Span
        // If project was explicitly provided via header, use it directly
        // Otherwise, let convert_resource_spans extract from resource attributes
        let spans: Vec<lmql_core::Span> = if is_explicit {
            // Header takes priority - use provided project directly
            inner
                .resource_spans
                .iter()
                .flat_map(|rs| convert_resource_spans_with_project(rs, &project))
                .collect()
        } else {
            // No header - let conversion extract from resource
            inner
                .resource_spans
                .iter()
                .flat_map(|rs| convert_resource_spans(rs, &project))
                .collect()
        };

        let span_count = spans.len();
        tracing::Span::current().record("spans_count", span_count);

        if spans.is_empty() {
            debug!("Received empty export request");
            return Ok(Response::new(ExportTraceServiceResponse {
                partial_success: None,
            }));
        }

        self.spans_received
            .fetch_add(span_count as u64, Ordering::Relaxed);

        debug!("Received {} spans for project {}", span_count, project);

        // Send spans to the ingest pipeline
        match self.sender.send(spans).await {
            Ok(()) => Ok(Response::new(ExportTraceServiceResponse {
                partial_success: None,
            })),
            Err(e) => {
                error!("Failed to send spans to pipeline: {}", e);
                Err(Status::resource_exhausted(
                    "ingest queue full, try again later",
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::receiver::SpanReceiver;
    use opentelemetry_proto::tonic::{
        common::v1 as otlp_common, resource::v1 as otlp_resource, trace::v1 as otlp_trace,
    };

    fn make_test_request() -> ExportTraceServiceRequest {
        ExportTraceServiceRequest {
            resource_spans: vec![otlp_trace::ResourceSpans {
                resource: Some(otlp_resource::Resource {
                    attributes: vec![otlp_common::KeyValue {
                        key: "service.name".to_string(),
                        key_strindex: 0,
                        value: Some(otlp_common::AnyValue {
                            value: Some(otlp_common::any_value::Value::StringValue(
                                "test-service".to_string(),
                            )),
                        }),
                    }],
                    dropped_attributes_count: 0,
                    entity_refs: vec![],
                }),
                scope_spans: vec![otlp_trace::ScopeSpans {
                    scope: None,
                    spans: vec![otlp_trace::Span {
                        trace_id: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
                        span_id: vec![1, 2, 3, 4, 5, 6, 7, 8],
                        parent_span_id: vec![],
                        name: "test-span".to_string(),
                        kind: otlp_trace::span::SpanKind::Server as i32,
                        start_time_unix_nano: 1_000_000_000,
                        end_time_unix_nano: 2_000_000_000,
                        attributes: vec![],
                        events: vec![],
                        links: vec![],
                        status: None,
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

    #[tokio::test]
    async fn test_export_basic() {
        let (mut rx, tx) = SpanReceiver::new(10);
        let receiver = OtlpReceiver::new(tx, "default-project");

        let request = Request::new(make_test_request());
        let response = receiver.export(request).await.unwrap();

        assert!(response.get_ref().partial_success.is_none());

        // Verify spans were received
        let spans = rx.recv().await.unwrap();
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].name, "test-span");
        assert_eq!(spans[0].project, "test-service"); // Falls back to service.name
    }

    #[tokio::test]
    async fn test_export_with_project_header() {
        let (mut rx, tx) = SpanReceiver::new(10);
        let receiver = OtlpReceiver::new(tx, "default-project");

        let mut request = Request::new(make_test_request());
        request
            .metadata_mut()
            .insert("x-lmql-project", "my-custom-project".parse().unwrap());

        let response = receiver.export(request).await.unwrap();
        assert!(response.get_ref().partial_success.is_none());

        let spans = rx.recv().await.unwrap();
        assert_eq!(spans[0].project, "my-custom-project");
    }

    #[tokio::test]
    async fn test_export_empty_request() {
        let (_rx, tx) = SpanReceiver::new(10);
        let receiver = OtlpReceiver::new(tx, "default-project");

        let request = Request::new(ExportTraceServiceRequest {
            resource_spans: vec![],
        });

        let response = receiver.export(request).await.unwrap();
        assert!(response.get_ref().partial_success.is_none());
    }

    #[tokio::test]
    async fn test_stats() {
        let (_rx, tx) = SpanReceiver::new(10);
        let receiver = OtlpReceiver::new(tx, "default-project");

        let initial_stats = receiver.stats();
        assert_eq!(initial_stats.requests_received, 0);
        assert_eq!(initial_stats.spans_received, 0);

        let request = Request::new(make_test_request());
        receiver.export(request).await.unwrap();

        let stats = receiver.stats();
        assert_eq!(stats.requests_received, 1);
        assert_eq!(stats.spans_received, 1);
    }

    #[tokio::test]
    async fn test_backpressure() {
        // Create a channel with capacity 1
        let (_rx, tx) = SpanReceiver::new(1);
        let receiver = OtlpReceiver::new(tx, "default-project");

        // First request should succeed
        let request1 = Request::new(make_test_request());
        let result1 = receiver.export(request1).await;
        assert!(result1.is_ok());

        // Note: With mpsc channel, sends succeed until the channel is full
        // and the receiver is dropped. This test verifies basic functionality.
    }
}
