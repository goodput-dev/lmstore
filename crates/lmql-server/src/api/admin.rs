//! Admin API handlers
//!
//! These endpoints provide operational capabilities for LMQL deployments:
//! - Server status and health
//! - Worker management (for future distributed deployments)
//! - Storage verification
//! - Index operations

use axum::{
    extract::State,
    routing::get,
    Json, Router,
};
use serde::Serialize;
use std::sync::Arc;
use tokio::sync::RwLock;

use crate::state::ServerState;

/// Build the admin API router
pub fn admin_router() -> Router<Arc<RwLock<ServerState>>> {
    Router::new()
        .route("/status", get(status_handler))
        .route("/stats", get(stats_handler))
        .route("/workers", get(workers_handler))
        .route("/config", get(config_handler))
}

// ============================================================================
// Status Endpoint
// ============================================================================

/// Server status response
#[derive(Debug, Serialize)]
pub struct AdminStatusResponse {
    /// Server health status
    pub status: ServerStatus,
    /// Server version
    pub version: String,
    /// Server role (standalone, coordinator, worker)
    pub role: String,
    /// Uptime in seconds
    pub uptime_seconds: u64,
    /// Node information
    pub node: NodeInfo,
    /// Summary statistics
    pub summary: StatusSummary,
}

/// Server health status
#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ServerStatus {
    Healthy,
    Degraded,
    Unhealthy,
}

/// Node information
#[derive(Debug, Serialize)]
pub struct NodeInfo {
    /// Node ID
    pub id: String,
    /// Node hostname
    pub hostname: String,
    /// HTTP address
    pub http_address: String,
    /// OTLP address
    pub otlp_address: String,
}

/// Status summary
#[derive(Debug, Serialize)]
pub struct StatusSummary {
    /// Total segments
    pub segments: usize,
    /// Total spans (estimated)
    pub spans_total: u64,
    /// Index entries
    pub index_entries: usize,
    /// Storage size in bytes
    pub storage_bytes: u64,
}

/// Get server status
pub async fn status_handler(
    State(state): State<Arc<RwLock<ServerState>>>,
) -> Json<AdminStatusResponse> {
    let state = state.read().await;

    let segment_count = state.segment_count().await.unwrap_or(0);
    let trace_index_entries = state.trace_index.len();

    // Get pipeline stats for span count
    let pipeline = state.pipeline.read().await;
    let pipeline_stats = pipeline.stats();

    // Get hostname
    let hostname = hostname::get()
        .map(|h| h.to_string_lossy().to_string())
        .unwrap_or_else(|_| "unknown".to_string());

    // Generate node ID from hostname and HTTP address
    let node_id = format!("{}@{}", hostname, state.config.server.http_address);

    Json(AdminStatusResponse {
        status: ServerStatus::Healthy,
        version: env!("CARGO_PKG_VERSION").to_string(),
        role: "standalone".to_string(),
        uptime_seconds: state.uptime_secs(),
        node: NodeInfo {
            id: node_id,
            hostname,
            http_address: state.config.server.http_address.clone(),
            otlp_address: state.config.server.otlp_address.clone(),
        },
        summary: StatusSummary {
            segments: segment_count,
            spans_total: pipeline_stats.spans_valid,
            index_entries: trace_index_entries,
            storage_bytes: pipeline_stats.bytes_written,
        },
    })
}

// ============================================================================
// Stats Endpoint
// ============================================================================

/// Detailed statistics response
#[derive(Debug, Serialize)]
pub struct AdminStatsResponse {
    /// Query statistics
    pub query: QueryStatsDetail,
    /// Ingest statistics
    pub ingest: IngestStatsDetail,
    /// Storage statistics
    pub storage: StorageStatsDetail,
    /// Index statistics
    pub index: IndexStatsDetail,
}

/// Query statistics detail
#[derive(Debug, Serialize)]
pub struct QueryStatsDetail {
    /// Queries executed since start
    pub total_executed: u64,
    /// Successful queries
    pub successful: u64,
    /// Failed queries
    pub failed: u64,
    /// Currently executing queries
    pub in_flight: i64,
}

/// Ingest statistics detail
#[derive(Debug, Serialize)]
pub struct IngestStatsDetail {
    /// Total spans received
    pub spans_received: u64,
    /// Valid spans ingested
    pub spans_valid: u64,
    /// Rejected spans
    pub spans_rejected: u64,
    /// Segments created
    pub segments_created: u64,
    /// Bytes written
    pub bytes_written: u64,
}

/// Storage statistics detail
#[derive(Debug, Serialize)]
pub struct StorageStatsDetail {
    /// Total segments
    pub segment_count: usize,
    /// Total storage bytes
    pub total_bytes: u64,
    /// WAL entries
    pub wal_entries: usize,
}

/// Index statistics detail
#[derive(Debug, Serialize)]
pub struct IndexStatsDetail {
    /// Trace index entries
    pub trace_entries: usize,
    /// Trace index lookups
    pub trace_lookups: u64,
    /// Trace index hits
    pub trace_hits: u64,
    /// Hit ratio
    pub hit_ratio: f64,
    /// Partition buckets
    pub partition_buckets: usize,
}

/// Get detailed statistics
pub async fn stats_handler(
    State(state): State<Arc<RwLock<ServerState>>>,
) -> Json<AdminStatsResponse> {
    let state = state.read().await;

    // Get pipeline stats
    let pipeline = state.pipeline.read().await;
    let pipeline_stats = pipeline.stats();

    // Get index stats
    let trace_index_stats = state.trace_index.stats();
    let partition_buckets = state.partition_index.bucket_count();

    // Get segment count
    let segment_count = state.segment_count().await.unwrap_or(0);

    // Calculate hit ratio
    let hit_ratio = if trace_index_stats.lookup_count > 0 {
        trace_index_stats.hit_count as f64 / trace_index_stats.lookup_count as f64
    } else {
        0.0
    };

    // Get prometheus metrics for query stats
    let query_in_flight = lmql_core::metrics::QUERY_IN_FLIGHT.get();

    Json(AdminStatsResponse {
        query: QueryStatsDetail {
            total_executed: 0, // TODO: track this
            successful: 0,     // TODO: track this
            failed: 0,         // TODO: track this
            in_flight: query_in_flight,
        },
        ingest: IngestStatsDetail {
            spans_received: pipeline_stats.spans_received,
            spans_valid: pipeline_stats.spans_valid,
            spans_rejected: pipeline_stats.spans_rejected,
            segments_created: pipeline_stats.segments_created,
            bytes_written: pipeline_stats.bytes_written,
        },
        storage: StorageStatsDetail {
            segment_count,
            total_bytes: pipeline_stats.bytes_written,
            wal_entries: 0, // TODO: track this
        },
        index: IndexStatsDetail {
            trace_entries: trace_index_stats.entry_count,
            trace_lookups: trace_index_stats.lookup_count,
            trace_hits: trace_index_stats.hit_count,
            hit_ratio,
            partition_buckets,
        },
    })
}

// ============================================================================
// Workers Endpoint
// ============================================================================

/// Workers list response
#[derive(Debug, Serialize)]
pub struct WorkersResponse {
    /// List of workers
    pub workers: Vec<WorkerInfo>,
    /// Total worker count
    pub total: usize,
}

/// Worker information
#[derive(Debug, Serialize)]
pub struct WorkerInfo {
    /// Worker ID
    pub id: String,
    /// Worker role
    pub role: String,
    /// Worker status
    pub status: WorkerStatus,
    /// Worker address
    pub address: String,
    /// Uptime in seconds
    pub uptime_seconds: u64,
}

/// Worker status
#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkerStatus {
    Healthy,
    Draining,
    Unhealthy,
}

/// List workers
pub async fn workers_handler(
    State(state): State<Arc<RwLock<ServerState>>>,
) -> Json<WorkersResponse> {
    let state = state.read().await;

    // Get hostname
    let hostname = hostname::get()
        .map(|h| h.to_string_lossy().to_string())
        .unwrap_or_else(|_| "unknown".to_string());

    // Generate node ID from hostname and HTTP address
    let node_id = format!("{}@{}", hostname, state.config.server.http_address);

    // In standalone mode, we only have ourselves as a worker
    let workers = vec![WorkerInfo {
        id: node_id.clone(),
        role: "standalone".to_string(),
        status: WorkerStatus::Healthy,
        address: node_id,
        uptime_seconds: state.uptime_secs(),
    }];

    Json(WorkersResponse {
        total: workers.len(),
        workers,
    })
}

// ============================================================================
// Config Endpoint
// ============================================================================

/// Configuration response (sanitized)
#[derive(Debug, Serialize)]
pub struct ConfigResponse {
    /// Server configuration
    pub server: ServerConfigInfo,
    /// Ingest configuration
    pub ingest: IngestConfigInfo,
    /// Storage configuration
    pub storage: StorageConfigInfo,
}

/// Server configuration info
#[derive(Debug, Serialize)]
pub struct ServerConfigInfo {
    pub http_address: String,
    pub otlp_address: String,
    pub metrics_address: String,
}

/// Ingest configuration info
#[derive(Debug, Serialize)]
pub struct IngestConfigInfo {
    pub max_batch_size: usize,
    pub channel_buffer_size: usize,
    pub max_wal_size_bytes: usize,
}

/// Storage configuration info
#[derive(Debug, Serialize)]
pub struct StorageConfigInfo {
    pub data_dir: String,
    pub max_segment_size_bytes: usize,
    pub segment_flush_interval_secs: u64,
}

/// Get server configuration
pub async fn config_handler(
    State(state): State<Arc<RwLock<ServerState>>>,
) -> Json<ConfigResponse> {
    let state = state.read().await;
    let config = &state.config;

    Json(ConfigResponse {
        server: ServerConfigInfo {
            http_address: config.server.http_address.clone(),
            otlp_address: config.server.otlp_address.clone(),
            metrics_address: config.server.metrics_address.clone(),
        },
        ingest: IngestConfigInfo {
            max_batch_size: config.ingest.max_batch_size,
            channel_buffer_size: config.ingest.channel_buffer_size,
            max_wal_size_bytes: config.ingest.max_wal_size_bytes,
        },
        storage: StorageConfigInfo {
            data_dir: config.storage.data_dir.to_string_lossy().to_string(),
            max_segment_size_bytes: config.storage.max_segment_size_bytes,
            segment_flush_interval_secs: config.storage.segment_flush_interval.as_secs(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_server_status_serialization() {
        let status = ServerStatus::Healthy;
        let json = serde_json::to_string(&status).unwrap();
        assert_eq!(json, "\"healthy\"");
    }

    #[test]
    fn test_worker_status_serialization() {
        let status = WorkerStatus::Draining;
        let json = serde_json::to_string(&status).unwrap();
        assert_eq!(json, "\"draining\"");
    }
}
