//! Admin API handlers
//!
//! These endpoints provide operational capabilities for LMQL deployments:
//! - Server status and health
//! - Worker management (for future distributed deployments)
//! - Storage verification
//! - Index operations

use axum::{
    extract::State,
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

use crate::drain::DrainState;
use crate::scaling::{
    RecommendationEngine, ScaleRecommendation, ScaleStage, ScaleStatus, ScaleTriggerService,
    SystemMetrics,
};
use crate::state::ServerState;

/// Build the admin API router
pub fn admin_router() -> Router<Arc<RwLock<ServerState>>> {
    Router::new()
        .route("/status", get(status_handler))
        .route("/stats", get(stats_handler))
        .route("/workers", get(workers_handler))
        .route("/config", get(config_handler))
        .route("/ready", get(ready_handler))
        .route("/drain", post(drain_handler))
        .route("/scale-status", get(scale_status_handler))
        .route("/recommend", get(recommend_handler))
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
    let pipeline_stats = state.pipeline.stats().await;

    // Get hostname
    let hostname = hostname::get()
        .map(|h| h.to_string_lossy().to_string())
        .unwrap_or_else(|_| "unknown".to_string());

    // Generate node ID from hostname and HTTP address
    let node_id = format!("{}@{}", hostname, state.config.server.http_address);

    // Determine role based on pipeline mode
    let role = if state.is_distributed() {
        "distributed"
    } else {
        "standalone"
    };

    Json(AdminStatusResponse {
        status: ServerStatus::Healthy,
        version: env!("CARGO_PKG_VERSION").to_string(),
        role: role.to_string(),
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
    let pipeline_stats = state.pipeline.stats().await;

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

    // Get worker status from drain manager
    let drain_state = state.drain_manager.state().await;
    let worker_status = match drain_state {
        DrainState::Active => WorkerStatus::Healthy,
        DrainState::Draining { .. } => WorkerStatus::Draining,
        DrainState::Drained => WorkerStatus::Unhealthy,
    };

    // In standalone mode, we only have ourselves as a worker
    let workers = vec![WorkerInfo {
        id: node_id.clone(),
        role: "standalone".to_string(),
        status: worker_status,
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

// ============================================================================
// Ready Endpoint (Readiness Probe)
// ============================================================================

/// Readiness response
#[derive(Debug, Serialize)]
pub struct ReadyResponse {
    /// Whether the server is ready to accept requests
    pub ready: bool,
    /// Current drain state
    pub state: String,
    /// Number of in-flight requests
    pub in_flight: u64,
}

/// Check server readiness
///
/// Returns 200 OK if the server is ready to accept requests,
/// or 503 Service Unavailable if draining or drained.
/// Used by load balancers and Kubernetes readiness probes.
pub async fn ready_handler(
    State(state): State<Arc<RwLock<ServerState>>>,
) -> impl IntoResponse {
    let state = state.read().await;
    let drain_manager = &state.drain_manager;

    let is_ready = drain_manager.is_ready().await;
    let drain_state = drain_manager.state().await;
    let in_flight = drain_manager.in_flight_count();

    let state_str = match drain_state {
        DrainState::Active => "active",
        DrainState::Draining { .. } => "draining",
        DrainState::Drained => "drained",
    };

    let response = ReadyResponse {
        ready: is_ready,
        state: state_str.to_string(),
        in_flight,
    };

    if is_ready {
        (StatusCode::OK, Json(response))
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, Json(response))
    }
}

// ============================================================================
// Drain Endpoint
// ============================================================================

/// Drain request
#[derive(Debug, Deserialize)]
pub struct DrainRequest {
    /// Timeout in seconds for draining (default: 60)
    #[serde(default = "default_drain_timeout")]
    pub timeout_secs: u64,
    /// Whether to wait for drain to complete before returning
    #[serde(default)]
    pub wait: bool,
}

fn default_drain_timeout() -> u64 {
    60
}

/// Drain response
#[derive(Debug, Serialize)]
pub struct DrainResponse {
    /// Whether the drain was successfully initiated
    pub success: bool,
    /// Current drain state
    pub state: String,
    /// Message describing the result
    pub message: String,
    /// Number of in-flight requests when drain started
    pub in_flight_at_start: u64,
    /// Drain result (only if wait=true)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<DrainResultInfo>,
}

/// Drain result information
#[derive(Debug, Serialize)]
pub struct DrainResultInfo {
    /// Requests that completed during drain
    pub in_flight_completed: u64,
    /// Requests that timed out
    pub in_flight_timed_out: u64,
    /// Total drain duration in milliseconds
    pub drain_duration_ms: u64,
}

/// Initiate worker draining
///
/// Starts the draining process:
/// 1. Server stops accepting new connections (readiness probe returns 503)
/// 2. In-flight requests continue to completion or timeout
/// 3. After drain completes, server is safe to shut down
///
/// If `wait=true`, blocks until drain completes and returns result.
pub async fn drain_handler(
    State(state): State<Arc<RwLock<ServerState>>>,
    Json(request): Json<DrainRequest>,
) -> impl IntoResponse {
    let state = state.read().await;
    let drain_manager = &state.drain_manager;

    let timeout = Duration::from_secs(request.timeout_secs);
    let in_flight_at_start = drain_manager.in_flight_count();

    // Try to start draining
    match drain_manager.start_drain(timeout).await {
        Ok(()) => {
            if request.wait {
                // Wait for drain to complete
                let result = drain_manager.wait_for_drain().await;
                let drain_state = drain_manager.state().await;

                let state_str = match drain_state {
                    DrainState::Active => "active",
                    DrainState::Draining { .. } => "draining",
                    DrainState::Drained => "drained",
                };

                (
                    StatusCode::OK,
                    Json(DrainResponse {
                        success: true,
                        state: state_str.to_string(),
                        message: "Drain completed".to_string(),
                        in_flight_at_start,
                        result: Some(DrainResultInfo {
                            in_flight_completed: result.in_flight_completed,
                            in_flight_timed_out: result.in_flight_timed_out,
                            drain_duration_ms: result.drain_duration.as_millis() as u64,
                        }),
                    }),
                )
            } else {
                (
                    StatusCode::ACCEPTED,
                    Json(DrainResponse {
                        success: true,
                        state: "draining".to_string(),
                        message: format!(
                            "Drain initiated with {}s timeout",
                            request.timeout_secs
                        ),
                        in_flight_at_start,
                        result: None,
                    }),
                )
            }
        }
        Err(e) => {
            let drain_state = drain_manager.state().await;
            let state_str = match drain_state {
                DrainState::Active => "active",
                DrainState::Draining { .. } => "draining",
                DrainState::Drained => "drained",
            };

            (
                StatusCode::CONFLICT,
                Json(DrainResponse {
                    success: false,
                    state: state_str.to_string(),
                    message: format!("Failed to start drain: {}", e),
                    in_flight_at_start,
                    result: None,
                }),
            )
        }
    }
}

// ============================================================================
// Scale Status Endpoint
// ============================================================================

/// Scale status response wrapper
#[derive(Debug, Serialize)]
pub struct ScaleStatusResponse {
    /// Current scale status
    #[serde(flatten)]
    pub status: ScaleStatus,
    /// Metrics used for evaluation
    pub metrics: MetricsSnapshot,
}

/// Snapshot of current system metrics
#[derive(Debug, Serialize)]
pub struct MetricsSnapshot {
    /// Memory usage (0.0-1.0)
    pub memory_usage: f64,
    /// Query latency P95 in milliseconds
    pub query_latency_p95_ms: u64,
    /// Ingest queue depth
    pub ingest_queue_depth: u64,
}

/// Get current scale status and trigger evaluation
///
/// Evaluates system metrics against configured scale triggers
/// and returns the current status with assessment.
pub async fn scale_status_handler(
    State(state): State<Arc<RwLock<ServerState>>>,
) -> Json<ScaleStatusResponse> {
    let state = state.read().await;

    // Collect current metrics
    let metrics = collect_system_metrics(&state).await;

    // Create trigger service and evaluate
    let mut trigger_service = ScaleTriggerService::new();

    // Set stage based on distributed mode
    let stage = if state.is_distributed() {
        ScaleStage::Stage2
    } else {
        ScaleStage::Stage0
    };
    trigger_service.set_stage(stage);

    let system_metrics = SystemMetrics {
        memory_usage: metrics.memory_usage,
        query_latency_p95_ms: metrics.query_latency_p95_ms,
        ingest_queue_depth: metrics.ingest_queue_depth,
    };

    let status = trigger_service.evaluate(&system_metrics);

    Json(ScaleStatusResponse { status, metrics })
}

/// Collect current system metrics for scale evaluation
async fn collect_system_metrics(_state: &ServerState) -> MetricsSnapshot {
    // Get memory usage from system info
    let memory_usage = get_memory_usage();

    // Get query latency P95 from metrics
    // TODO: Implement actual P95 tracking
    let query_latency_p95_ms = 0;

    // Get ingest queue depth from pipeline
    // TODO: Track actual queue depth
    let ingest_queue_depth = 0;

    MetricsSnapshot {
        memory_usage,
        query_latency_p95_ms,
        ingest_queue_depth,
    }
}

/// Get current process memory usage as a fraction (0.0-1.0)
fn get_memory_usage() -> f64 {
    // Simple estimation based on process RSS
    // In production, use a proper metrics library
    #[cfg(target_os = "linux")]
    {
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            let mut vm_rss = 0u64;
            let mut vm_size = 0u64;
            for line in status.lines() {
                if line.starts_with("VmRSS:") {
                    if let Some(kb) = line.split_whitespace().nth(1) {
                        vm_rss = kb.parse().unwrap_or(0);
                    }
                }
                if line.starts_with("VmSize:") {
                    if let Some(kb) = line.split_whitespace().nth(1) {
                        vm_size = kb.parse().unwrap_or(0);
                    }
                }
            }
            if vm_size > 0 {
                return vm_rss as f64 / vm_size as f64;
            }
        }
    }
    0.5 // Default to 50% if we can't measure
}

// ============================================================================
// Recommend Endpoint
// ============================================================================

/// Recommendations response
#[derive(Debug, Serialize)]
pub struct RecommendationsResponse {
    /// List of recommendations
    pub recommendations: Vec<ScaleRecommendation>,
    /// Current scale assessment
    pub assessment: String,
    /// Number of recommendations
    pub count: usize,
}

/// Get scaling recommendations based on current status
///
/// Analyzes current scale triggers and generates actionable
/// recommendations for scaling operations.
pub async fn recommend_handler(
    State(state): State<Arc<RwLock<ServerState>>>,
) -> Json<RecommendationsResponse> {
    let state = state.read().await;

    // Collect current metrics
    let metrics = collect_system_metrics(&state).await;

    // Create trigger service and evaluate
    let mut trigger_service = ScaleTriggerService::new();

    // Set stage based on distributed mode
    let stage = if state.is_distributed() {
        ScaleStage::Stage2
    } else {
        ScaleStage::Stage0
    };
    trigger_service.set_stage(stage);

    let system_metrics = SystemMetrics {
        memory_usage: metrics.memory_usage,
        query_latency_p95_ms: metrics.query_latency_p95_ms,
        ingest_queue_depth: metrics.ingest_queue_depth,
    };

    let status = trigger_service.evaluate(&system_metrics);

    // Generate recommendations
    let engine = RecommendationEngine::new()
        .with_distributed(state.is_distributed());

    let recommendations = engine.recommend(&status);
    let count = recommendations.len();

    let assessment = match status.assessment {
        crate::scaling::ScaleAssessment::Stable => "stable",
        crate::scaling::ScaleAssessment::ScaleUpRecommended => "scale_up_recommended",
        crate::scaling::ScaleAssessment::ScaleUpUrgent => "scale_up_urgent",
        crate::scaling::ScaleAssessment::ScaleDownPossible => "scale_down_possible",
    };

    Json(RecommendationsResponse {
        recommendations,
        assessment: assessment.to_string(),
        count,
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

    #[test]
    fn test_drain_request_defaults() {
        let json = r#"{}"#;
        let request: DrainRequest = serde_json::from_str(json).unwrap();
        assert_eq!(request.timeout_secs, 60);
        assert!(!request.wait);
    }

    #[test]
    fn test_drain_request_with_values() {
        let json = r#"{"timeout_secs": 30, "wait": true}"#;
        let request: DrainRequest = serde_json::from_str(json).unwrap();
        assert_eq!(request.timeout_secs, 30);
        assert!(request.wait);
    }
}
