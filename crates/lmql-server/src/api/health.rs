//! Health and status API handlers

use axum::{
    extract::State,
    http::{header, StatusCode},
    response::IntoResponse,
    Json,
};
use serde::Serialize;
use std::sync::Arc;
use tokio::sync::RwLock;

use crate::state::ServerState;
use lmql_core::NodeMode;

/// Health check response
#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub status: String,
}

/// Simple health check endpoint
pub async fn health_handler() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_string(),
    })
}

/// Server status response
#[derive(Debug, Serialize)]
pub struct StatusResponse {
    /// Server status
    pub status: String,
    /// Server version
    pub version: String,
    /// Node mode (full, ingest_only, query_only)
    pub node_mode: String,
    /// Uptime in seconds
    pub uptime_secs: u64,
    /// Statistics
    pub stats: ServerStats,
}

/// Server statistics
#[derive(Debug, Serialize)]
pub struct ServerStats {
    /// Number of segments in storage
    pub segment_count: usize,
    /// Trace index entry count
    pub trace_index_entries: usize,
    /// Partition index bucket count
    pub partition_buckets: usize,
}

/// Get server status
pub async fn status_handler(
    State(state): State<Arc<RwLock<ServerState>>>,
) -> Json<StatusResponse> {
    let state = state.read().await;

    let segment_count = state.segment_count().await.unwrap_or(0);
    let trace_index_entries = state.trace_index.len();
    let partition_buckets = state.partition_index.bucket_count();

    let node_mode = match state.config.distributed.node_mode {
        NodeMode::Full => "full",
        NodeMode::IngestOnly => "ingest_only",
        NodeMode::QueryOnly => "query_only",
    };

    Json(StatusResponse {
        status: "running".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        node_mode: node_mode.to_string(),
        uptime_secs: state.uptime_secs(),
        stats: ServerStats {
            segment_count,
            trace_index_entries,
            partition_buckets,
        },
    })
}

/// Prometheus-style metrics response
///
/// This combines metrics from:
/// - lmql_core::metrics (query metrics, ingest metrics)
/// - Server state (segments, indexes, pipeline stats)
pub async fn metrics_handler(
    State(state): State<Arc<RwLock<ServerState>>>,
) -> impl IntoResponse {
    let state = state.read().await;

    // Update state-based gauges in the prometheus registry
    let segment_count = state.segment_count().await.unwrap_or(0);
    let trace_index_stats = state.trace_index.stats();
    let uptime = state.uptime_secs();

    // Update the core metrics with current state values
    lmql_core::metrics::SEGMENTS_TOTAL.set(segment_count as i64);
    lmql_core::metrics::SERVER_UPTIME_SECONDS.set(uptime as f64);

    // Calculate and set index hit ratio
    if trace_index_stats.lookup_count > 0 {
        let hit_ratio = trace_index_stats.hit_count as f64 / trace_index_stats.lookup_count as f64;
        lmql_core::metrics::INDEX_HIT_RATIO.set(hit_ratio);
    }

    // Encode all metrics from the prometheus registry
    match lmql_core::metrics::encode_metrics() {
        Ok(encoded) => {
            // Also append some server-specific metrics that aren't in the core registry
            let pipeline_stats = state.pipeline.stats().await;
            let partition_buckets = state.partition_index.bucket_count();

            let mut output = encoded;
            let extra_metrics = format!(
                r#"
# HELP lmql_trace_index_entries Number of entries in trace index
# TYPE lmql_trace_index_entries gauge
lmql_trace_index_entries {}

# HELP lmql_trace_index_lookups Total trace index lookups
# TYPE lmql_trace_index_lookups counter
lmql_trace_index_lookups {}

# HELP lmql_trace_index_hits Trace index cache hits
# TYPE lmql_trace_index_hits counter
lmql_trace_index_hits {}

# HELP lmql_partition_buckets Number of partition buckets
# TYPE lmql_partition_buckets gauge
lmql_partition_buckets {}

# HELP lmql_spans_received_total Total spans received
# TYPE lmql_spans_received_total counter
lmql_spans_received_total {}

# HELP lmql_spans_valid_total Valid spans ingested
# TYPE lmql_spans_valid_total counter
lmql_spans_valid_total {}

# HELP lmql_spans_rejected_total Rejected spans
# TYPE lmql_spans_rejected_total counter
lmql_spans_rejected_total {}

# HELP lmql_segments_created_total Segments created
# TYPE lmql_segments_created_total counter
lmql_segments_created_total {}

# HELP lmql_bytes_written_total Bytes written to storage
# TYPE lmql_bytes_written_total counter
lmql_bytes_written_total {}
"#,
                trace_index_stats.entry_count,
                trace_index_stats.lookup_count,
                trace_index_stats.hit_count,
                partition_buckets,
                pipeline_stats.spans_received,
                pipeline_stats.spans_valid,
                pipeline_stats.spans_rejected,
                pipeline_stats.segments_created,
                pipeline_stats.bytes_written,
            );
            output.extend_from_slice(extra_metrics.as_bytes());

            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                output,
            )
        }
        Err(e) => {
            let error_msg = format!("Failed to encode metrics: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                error_msg.into_bytes(),
            )
        }
    }
}
