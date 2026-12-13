//! The export handler shared by the OTLP gRPC and OTLP/HTTP receivers.
//!
//! Both transports decode a request, resolve an [`IngestContext`] (who is
//! sending and for which project) and call [`OtlpHandler::handle_export`],
//! so traces, logs and metrics behave the same on either.

use opentelemetry_proto::tonic::collector::{
    logs::v1::{ExportLogsServiceRequest, ExportLogsServiceResponse},
    metrics::v1::{
        ExportMetricsPartialSuccess, ExportMetricsServiceRequest, ExportMetricsServiceResponse,
    },
    trace::v1::{ExportTracePartialSuccess, ExportTraceServiceRequest, ExportTraceServiceResponse},
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tracing::{debug, error};

use crate::profiles::{Deduper, ProfileSet};
use crate::receiver::SpanSender;
use crate::records::RecordPipelines;

use super::convert::{convert_resource_spans, convert_resource_spans_with_project};
use super::records::{convert_resource_logs, convert_resource_metrics, ProjectChoice};

/// Header / gRPC metadata naming the project of an export. Honoured only
/// without authentication or for admin keys.
pub const PROJECT_HEADER: &str = "x-lmql-project";

/// What the sender of an export is allowed to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IngestScope {
    /// Authentication is disabled: any project, as before ingest keys.
    Open,
    /// An admin (API) key: any project; `x-lmql-project` is honoured.
    Admin,
    /// A project-scoped ingest key: everything goes to this project and
    /// `x-lmql-project` and resource attributes cannot override it.
    Project(String),
}

/// The authenticated context of one export request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IngestContext {
    pub scope: IngestScope,
    /// The `x-lmql-project` value sent with the request, if any
    pub header_project: Option<String>,
}

impl IngestContext {
    /// An unauthenticated context (authentication disabled).
    pub fn open(header_project: Option<String>) -> Self {
        Self {
            scope: IngestScope::Open,
            header_project,
        }
    }

    /// How records of this request get their project.
    pub fn project_choice<'a>(&'a self, default_project: &'a str) -> ProjectChoice<'a> {
        match (&self.scope, &self.header_project) {
            (IngestScope::Project(p), _) => ProjectChoice::Fixed(p),
            (_, Some(p)) => ProjectChoice::Fixed(p),
            (_, None) => ProjectChoice::FromResource(default_project),
        }
    }
}

/// One decoded export request.
#[derive(Clone, Debug)]
pub enum ExportRequest {
    Traces(ExportTraceServiceRequest),
    Logs(ExportLogsServiceRequest),
    Metrics(ExportMetricsServiceRequest),
}

/// The response to an [`ExportRequest`] of the same signal.
#[derive(Clone, Debug, PartialEq)]
pub enum ExportResponse {
    Traces(ExportTraceServiceResponse),
    Logs(ExportLogsServiceResponse),
    Metrics(ExportMetricsServiceResponse),
}

/// Why an export failed as a whole.
#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    /// The ingest queue is full; the client should retry later.
    #[error("ingest queue full, try again later")]
    Backpressure,
    /// This receiver does not accept the signal.
    #[error("{0} are not accepted by this receiver")]
    Unsupported(&'static str),
    /// Storing the data failed.
    #[error("ingest failed: {0}")]
    Internal(String),
}

impl From<ExportError> for tonic::Status {
    fn from(e: ExportError) -> Self {
        match e {
            ExportError::Backpressure => tonic::Status::resource_exhausted(e.to_string()),
            ExportError::Unsupported(_) => tonic::Status::unimplemented(e.to_string()),
            ExportError::Internal(_) => tonic::Status::unavailable(e.to_string()),
        }
    }
}

/// Receiver statistics.
#[derive(Debug, Clone, Default)]
pub struct OtlpStats {
    /// Total spans received
    pub spans_received: u64,
    /// Total export requests received (all signals)
    pub requests_received: u64,
    /// Log records received
    pub log_records_received: u64,
    /// Metric data points received
    pub data_points_received: u64,
    /// Log records dropped as repeats of an already received event
    pub duplicate_events_dropped: u64,
}

/// Converts exports and hands them to the span pipeline or record buffers.
pub struct OtlpHandler {
    spans: SpanSender,
    records: Option<Arc<RecordPipelines>>,
    default_project: String,
    profiles: Arc<ProfileSet>,
    dedupe: Arc<Deduper>,
    duplicates_dropped: AtomicU64,
    spans_received: AtomicU64,
    requests_received: AtomicU64,
    log_records_received: AtomicU64,
    data_points_received: AtomicU64,
}

impl OtlpHandler {
    /// A handler for traces only (logs and metrics are refused until
    /// [`with_records`](Self::with_records)).
    pub fn new(spans: SpanSender, default_project: impl Into<String>) -> Self {
        Self {
            spans,
            records: None,
            default_project: default_project.into(),
            profiles: Arc::new(ProfileSet::builtin()),
            dedupe: Arc::new(Deduper::default()),
            duplicates_dropped: AtomicU64::new(0),
            spans_received: AtomicU64::new(0),
            requests_received: AtomicU64::new(0),
            log_records_received: AtomicU64::new(0),
            data_points_received: AtomicU64::new(0),
        }
    }

    /// Accept logs and metrics into `records`.
    pub fn with_records(mut self, records: Arc<RecordPipelines>) -> Self {
        self.records = Some(records);
        self
    }

    /// Normalise records with these harness profiles (default: the
    /// built-in ones; [`ProfileSet::empty`] stores records as received).
    pub fn with_profiles(mut self, profiles: Arc<ProfileSet>) -> Self {
        self.profiles = profiles;
        self
    }

    /// Drop repeated events with this deduplication window.
    pub fn with_deduper(mut self, dedupe: Arc<Deduper>) -> Self {
        self.dedupe = dedupe;
        self
    }

    /// The profiles in effect.
    pub fn profiles(&self) -> &Arc<ProfileSet> {
        &self.profiles
    }

    /// Statistics so far.
    pub fn stats(&self) -> OtlpStats {
        OtlpStats {
            spans_received: self.spans_received.load(Ordering::Relaxed),
            requests_received: self.requests_received.load(Ordering::Relaxed),
            log_records_received: self.log_records_received.load(Ordering::Relaxed),
            data_points_received: self.data_points_received.load(Ordering::Relaxed),
            duplicate_events_dropped: self.duplicates_dropped.load(Ordering::Relaxed),
        }
    }

    /// Handle one export of any signal.
    pub async fn handle_export(
        &self,
        request: ExportRequest,
        ctx: &IngestContext,
    ) -> Result<ExportResponse, ExportError> {
        self.requests_received.fetch_add(1, Ordering::Relaxed);
        match request {
            ExportRequest::Traces(r) => {
                self.export_traces(r, ctx).await.map(ExportResponse::Traces)
            }
            ExportRequest::Logs(r) => self.export_logs(r, ctx).await.map(ExportResponse::Logs),
            ExportRequest::Metrics(r) => self
                .export_metrics(r, ctx)
                .await
                .map(ExportResponse::Metrics),
        }
    }

    async fn export_traces(
        &self,
        request: ExportTraceServiceRequest,
        ctx: &IngestContext,
    ) -> Result<ExportTraceServiceResponse, ExportError> {
        let total: usize = request
            .resource_spans
            .iter()
            .flat_map(|rs| &rs.scope_spans)
            .map(|ss| ss.spans.len())
            .sum();
        let mut spans: Vec<lmql_core::Span> = match ctx.project_choice(&self.default_project) {
            ProjectChoice::Fixed(project) => request
                .resource_spans
                .iter()
                .flat_map(|rs| convert_resource_spans_with_project(rs, project))
                .collect(),
            ProjectChoice::FromResource(default) => request
                .resource_spans
                .iter()
                .flat_map(|rs| convert_resource_spans(rs, default))
                .collect(),
        };
        for span in &mut spans {
            self.profiles.apply_span(span);
            crate::profiles::usage::record_span(span);
        }
        let rejected = total - spans.len();
        let partial_success = (rejected > 0).then(|| ExportTracePartialSuccess {
            rejected_spans: rejected as i64,
            error_message: format!("{} spans with invalid trace or span ids", rejected),
        });
        if spans.is_empty() {
            debug!("Received export request without valid spans");
            return Ok(ExportTraceServiceResponse { partial_success });
        }
        let count = spans.len();
        self.spans_received
            .fetch_add(count as u64, Ordering::Relaxed);
        debug!(spans = count, "Received spans");
        self.spans.send(spans).await.map_err(|e| {
            error!("Failed to send spans to pipeline: {}", e);
            ExportError::Backpressure
        })?;
        Ok(ExportTraceServiceResponse { partial_success })
    }

    fn records(&self, signal: &'static str) -> Result<&Arc<RecordPipelines>, ExportError> {
        self.records
            .as_ref()
            .ok_or(ExportError::Unsupported(signal))
    }

    async fn export_logs(
        &self,
        request: ExportLogsServiceRequest,
        ctx: &IngestContext,
    ) -> Result<ExportLogsServiceResponse, ExportError> {
        let records = self.records("logs")?;
        let choice = ctx.project_choice(&self.default_project);
        let mut events: Vec<_> = request
            .resource_logs
            .iter()
            .flat_map(|rl| convert_resource_logs(rl, choice))
            .collect();
        self.log_records_received
            .fetch_add(events.len() as u64, Ordering::Relaxed);
        for e in &mut events {
            self.profiles.apply_event(e);
        }
        let before = events.len();
        events.retain(|e| match &e.event_uid {
            Some(uid) => self.dedupe.first_time(&e.project, uid),
            None => true,
        });
        let dropped = before - events.len();
        if dropped > 0 {
            self.duplicates_dropped
                .fetch_add(dropped as u64, Ordering::Relaxed);
            debug!(dropped, "Dropped repeated log records");
        }
        for e in &events {
            crate::profiles::usage::record_event(e);
        }
        debug!(records = events.len(), "Received log records");
        records.events.ingest(events).await.map_err(|e| {
            error!(error = %e, "Failed to ingest log records");
            ExportError::Internal(e.to_string())
        })?;
        Ok(ExportLogsServiceResponse {
            partial_success: None,
        })
    }

    async fn export_metrics(
        &self,
        request: ExportMetricsServiceRequest,
        ctx: &IngestContext,
    ) -> Result<ExportMetricsServiceResponse, ExportError> {
        let records = self.records("metrics")?;
        let choice = ctx.project_choice(&self.default_project);
        // Metrics without data cannot be stored: report them as rejected.
        let empty = request
            .resource_metrics
            .iter()
            .flat_map(|rm| &rm.scope_metrics)
            .flat_map(|sm| &sm.metrics)
            .filter(|m| m.data.is_none())
            .count();
        let mut points: Vec<_> = request
            .resource_metrics
            .iter()
            .flat_map(|rm| convert_resource_metrics(rm, choice))
            .collect();
        for p in &mut points {
            self.profiles.apply_metric(p);
        }
        self.data_points_received
            .fetch_add(points.len() as u64, Ordering::Relaxed);
        debug!(points = points.len(), "Received metric data points");
        records.metrics.ingest(points).await.map_err(|e| {
            error!(error = %e, "Failed to ingest metric data points");
            ExportError::Internal(e.to_string())
        })?;
        Ok(ExportMetricsServiceResponse {
            partial_success: (empty > 0).then(|| ExportMetricsPartialSuccess {
                rejected_data_points: empty as i64,
                error_message: format!("{} metrics without data", empty),
            }),
        })
    }
}
