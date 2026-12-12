//! OTLP gRPC services: TraceService, LogsService and MetricsService.
//!
//! All three delegate to the shared [`OtlpHandler`]. The ingest context
//! (authenticated scope and project) comes from the request extensions,
//! where the server's auth interceptor puts it; without one (no
//! interceptor, i.e. authentication disabled) the request is open and
//! `x-lmql-project` metadata is honoured.

use opentelemetry_proto::tonic::collector::{
    logs::v1::{
        logs_service_server::{LogsService, LogsServiceServer},
        ExportLogsServiceRequest, ExportLogsServiceResponse,
    },
    metrics::v1::{
        metrics_service_server::{MetricsService, MetricsServiceServer},
        ExportMetricsServiceRequest, ExportMetricsServiceResponse,
    },
    trace::v1::{
        trace_service_server::{TraceService, TraceServiceServer},
        ExportTraceServiceRequest, ExportTraceServiceResponse,
    },
};
use std::sync::Arc;
use tonic::{Request, Response, Status};
use tracing::instrument;

use crate::receiver::SpanSender;
use crate::records::RecordPipelines;

use super::handler::{
    ExportRequest, ExportResponse, IngestContext, OtlpHandler, OtlpStats, PROJECT_HEADER,
};

/// OTLP gRPC receiver (cheap to clone; clones share one handler)
#[derive(Clone)]
pub struct OtlpReceiver {
    handler: Arc<OtlpHandler>,
}

impl OtlpReceiver {
    /// Create a receiver for traces (see [`with_records`](Self::with_records)
    /// for logs and metrics)
    pub fn new(sender: SpanSender, default_project: impl Into<String>) -> Self {
        Self::from_handler(Arc::new(OtlpHandler::new(sender, default_project)))
    }

    /// A receiver over an existing handler (shared with OTLP/HTTP)
    pub fn from_handler(handler: Arc<OtlpHandler>) -> Self {
        Self { handler }
    }

    /// Accept logs and metrics into `records`. Call before cloning.
    pub fn with_records(self, records: Arc<RecordPipelines>) -> Self {
        let handler = Arc::try_unwrap(self.handler).unwrap_or_else(|_| {
            panic!("with_records must be called before the receiver is shared")
        });
        Self::from_handler(Arc::new(handler.with_records(records)))
    }

    /// The shared export handler
    pub fn handler(&self) -> Arc<OtlpHandler> {
        self.handler.clone()
    }

    /// The TraceService as a tonic service
    pub fn into_service(self) -> TraceServiceServer<Self> {
        TraceServiceServer::new(self)
    }

    /// The LogsService as a tonic service
    pub fn logs_service(&self) -> LogsServiceServer<Self> {
        LogsServiceServer::new(self.clone())
    }

    /// The MetricsService as a tonic service
    pub fn metrics_service(&self) -> MetricsServiceServer<Self> {
        MetricsServiceServer::new(self.clone())
    }

    /// Get statistics
    pub fn stats(&self) -> OtlpStats {
        self.handler.stats()
    }

    /// The ingest context of a request: the one the auth interceptor set,
    /// else an open context with the `x-lmql-project` metadata.
    fn context<T>(request: &Request<T>) -> IngestContext {
        if let Some(ctx) = request.extensions().get::<IngestContext>() {
            return ctx.clone();
        }
        let header = request
            .metadata()
            .get(PROJECT_HEADER)
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        IngestContext::open(header)
    }

    async fn dispatch(
        &self,
        ctx: IngestContext,
        request: ExportRequest,
    ) -> Result<ExportResponse, Status> {
        Ok(self.handler.handle_export(request, &ctx).await?)
    }
}

fn mismatch() -> Status {
    Status::internal("export handler returned a response for another signal")
}

#[tonic::async_trait]
impl TraceService for OtlpReceiver {
    #[instrument(skip_all)]
    async fn export(
        &self,
        request: Request<ExportTraceServiceRequest>,
    ) -> Result<Response<ExportTraceServiceResponse>, Status> {
        let ctx = Self::context(&request);
        match self
            .dispatch(ctx, ExportRequest::Traces(request.into_inner()))
            .await?
        {
            ExportResponse::Traces(r) => Ok(Response::new(r)),
            _ => Err(mismatch()),
        }
    }
}

#[tonic::async_trait]
impl LogsService for OtlpReceiver {
    #[instrument(skip_all)]
    async fn export(
        &self,
        request: Request<ExportLogsServiceRequest>,
    ) -> Result<Response<ExportLogsServiceResponse>, Status> {
        let ctx = Self::context(&request);
        match self
            .dispatch(ctx, ExportRequest::Logs(request.into_inner()))
            .await?
        {
            ExportResponse::Logs(r) => Ok(Response::new(r)),
            _ => Err(mismatch()),
        }
    }
}

#[tonic::async_trait]
impl MetricsService for OtlpReceiver {
    #[instrument(skip_all)]
    async fn export(
        &self,
        request: Request<ExportMetricsServiceRequest>,
    ) -> Result<Response<ExportMetricsServiceResponse>, Status> {
        let ctx = Self::context(&request);
        match self
            .dispatch(ctx, ExportRequest::Metrics(request.into_inner()))
            .await?
        {
            ExportResponse::Metrics(r) => Ok(Response::new(r)),
            _ => Err(mismatch()),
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
        let response = TraceService::export(&receiver, request).await.unwrap();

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

        let response = TraceService::export(&receiver, request).await.unwrap();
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

        let response = TraceService::export(&receiver, request).await.unwrap();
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
        TraceService::export(&receiver, request).await.unwrap();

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
        let result1 = TraceService::export(&receiver, request1).await;
        assert!(result1.is_ok());

        // Note: With mpsc channel, sends succeed until the channel is full
        // and the receiver is dropped. This test verifies basic functionality.
    }
}
