//! Distributed Ingest Pipeline
//!
//! Orchestrates the full distributed ingest flow with sub-second visibility.
//! Uses the distributed hot WAL for immediate queryability while background
//! compaction moves data to cold segments.
//!
//! Data flow:
//! 1. OTLP spans arrive
//! 2. Validate spans
//! 3. Append to distributed hot WAL (immediately queryable)
//! 4. Background compaction: hot WAL → cold segments
//! 5. Background cleanup: remove old WAL files

use lmql_core::{Config, Result, Span};
use lmql_index::TraceIndex;
use lmql_storage::ObjectStorage;
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, instrument};

use crate::cluster::{ClusterConfig, ClusterManager};
use crate::compactor::{CompactionConfig, CompactionManager, CompactionStats};
use crate::distributed_wal::{DistributedHotWal, DistributedWalConfig};
use crate::validator::{SpanValidator, ValidationStats};
use crate::wal_coordinator::WalCoordinatorTrait;

/// Configuration for the distributed ingest pipeline
#[derive(Clone, Debug, Default)]
pub struct DistributedPipelineConfig {
    /// Distributed WAL configuration
    pub wal: DistributedWalConfig,

    /// Cluster configuration
    pub cluster: ClusterConfig,

    /// Compaction configuration
    pub compaction: CompactionConfig,

    /// Whether to use strict validation
    pub strict_validation: bool,

    /// Inline media larger than this is moved to blob storage at ingest
    /// (`None` uses the default, 64 KiB).
    pub inline_media_threshold: Option<usize>,
}

/// Statistics for the distributed pipeline
#[derive(Debug, Default, Clone)]
pub struct DistributedPipelineStats {
    /// Total spans received
    pub spans_received: u64,

    /// Spans that passed validation
    pub spans_valid: u64,

    /// Spans rejected by validation
    pub spans_rejected: u64,

    /// Current spans in hot WAL
    pub hot_spans: u64,

    /// Compaction statistics
    pub compaction: CompactionStats,
}

/// Distributed ingest pipeline with sub-second visibility
///
/// This pipeline provides immediate queryability by writing spans to a
/// distributed hot WAL backed by S3. Background compaction periodically
/// moves data from the hot WAL to optimized cold segments.
pub struct DistributedIngestPipeline {
    /// Distributed hot WAL
    hot_wal: Arc<DistributedHotWal>,

    /// Span validator
    validator: SpanValidator,

    /// Cluster manager
    cluster: Arc<ClusterManager>,

    /// Compaction manager (optional)
    compactor: Option<Arc<CompactionManager>>,

    /// Trace index for cold lookups
    trace_index: Arc<TraceIndex>,

    /// Core configuration
    #[allow(dead_code)]
    config: Arc<Config>,

    /// Pipeline statistics
    stats: DistributedPipelineStats,

    /// Background task handles
    background_tasks: Vec<tokio::task::JoinHandle<()>>,

    /// Object storage for media blobs offloaded from inline payloads
    blob_storage: Arc<dyn ObjectStorage>,

    /// Inline media size above which payloads are offloaded
    inline_media_threshold: usize,
}

impl DistributedIngestPipeline {
    /// Create a new distributed ingest pipeline
    #[instrument(skip(storage, coordinator, trace_index, core_config))]
    pub async fn new(
        storage: Arc<dyn ObjectStorage>,
        coordinator: Arc<dyn WalCoordinatorTrait>,
        trace_index: Arc<TraceIndex>,
        core_config: Arc<Config>,
        config: DistributedPipelineConfig,
    ) -> Result<Self> {
        // Create the distributed hot WAL
        let hot_wal = Arc::new(
            DistributedHotWal::new(storage.clone(), coordinator.clone(), config.wal.clone())
                .await?,
        );

        // Create cluster manager
        let cluster = Arc::new(
            ClusterManager::new(
                hot_wal.node_id().to_string(),
                coordinator.clone(),
                config.cluster.clone(),
            )
            .await?,
        );

        // Create compaction manager if enabled
        let compactor = if config.compaction.enabled {
            Some(Arc::new(
                CompactionManager::new(
                    storage.clone(),
                    coordinator.clone(),
                    trace_index.clone(),
                    core_config.clone(),
                    config.compaction.clone(),
                )
                .await?,
            ))
        } else {
            None
        };

        // Create validator
        let validator = if config.strict_validation {
            SpanValidator::strict()
        } else {
            SpanValidator::new()
        };

        info!(
            node_id = %hot_wal.node_id(),
            compaction_enabled = config.compaction.enabled,
            "Distributed ingest pipeline initialized"
        );

        Ok(Self {
            hot_wal,
            validator,
            cluster,
            compactor,
            trace_index,
            config: core_config,
            stats: DistributedPipelineStats::default(),
            background_tasks: Vec::new(),
            blob_storage: storage,
            inline_media_threshold: config
                .inline_media_threshold
                .unwrap_or(lmql_storage::blobs::DEFAULT_INLINE_MEDIA_THRESHOLD),
        })
    }

    /// Start background tasks (WAL flush, compaction, cleanup, heartbeat)
    pub async fn start_background_tasks(&mut self) {
        // Start cluster heartbeat
        self.cluster.clone().start_heartbeat().await;

        // Start hot WAL background flush
        let flush_handle = self.hot_wal.clone().start_background_flush();
        self.background_tasks.push(flush_handle);

        // Start hot WAL cleanup
        // Compaction deletes WAL files once committed; without it they
        // expire after the hot window.
        let cleanup_handle = self
            .hot_wal
            .clone()
            .start_background_cleanup(self.compactor.is_none());
        self.background_tasks.push(cleanup_handle);

        // Start compaction if enabled
        if let Some(ref compactor) = self.compactor {
            let compaction_handle = compactor.clone().start_background();
            self.background_tasks.push(compaction_handle);
        }

        info!("Background tasks started");
    }

    /// Ingest a batch of spans
    ///
    /// Spans are validated and immediately appended to the hot WAL,
    /// making them queryable within milliseconds.
    #[instrument(skip(self, spans), fields(count = spans.len()))]
    pub async fn ingest(&mut self, spans: Vec<Span>) -> Result<DistributedIngestResult> {
        if spans.is_empty() {
            return Ok(DistributedIngestResult::default());
        }

        self.stats.spans_received += spans.len() as u64;

        // Step 1: Validate spans
        let (valid_spans, validation_stats) = self.validator.validate_batch(spans);
        self.stats.spans_valid += validation_stats.valid as u64;
        self.stats.spans_rejected += validation_stats.rejected as u64;

        if valid_spans.is_empty() {
            return Ok(DistributedIngestResult {
                validation_stats,
                hot_span_count: 0,
            });
        }

        let count = valid_spans.len();

        // Move large inline media payloads to blob storage first.
        let mut valid_spans = valid_spans;
        lmql_storage::blobs::offload_inline_media_batch(
            &*self.blob_storage,
            &mut valid_spans,
            self.inline_media_threshold,
        )
        .await?;

        // Step 2: Append to hot WAL (immediately queryable). If that fails
        // the spans are dropped, so release their blob pins.
        let pinned: Vec<Span> = valid_spans
            .iter()
            .filter(|s| !lmql_storage::blobs::span_blob_keys(s).is_empty())
            .cloned()
            .collect();
        if let Err(e) = self.hot_wal.append(valid_spans).await {
            let _ = lmql_storage::blobs::unpin_spans(&*self.blob_storage, &pinned).await;
            return Err(e);
        }

        self.stats.hot_spans = self.hot_wal.hot_index_len().await as u64;

        Ok(DistributedIngestResult {
            validation_stats,
            hot_span_count: count,
        })
    }

    /// Force flush the hot WAL buffer to S3
    #[instrument(skip(self))]
    pub async fn flush(&self) -> Result<()> {
        self.hot_wal.flush_to_s3().await?;
        Ok(())
    }

    /// Force a compaction cycle
    #[instrument(skip(self))]
    pub async fn compact(&self) -> Result<CompactionStats> {
        match &self.compactor {
            Some(compactor) => compactor.compact().await,
            None => Ok(CompactionStats::default()),
        }
    }

    /// Get the distributed hot WAL (for query access)
    pub fn hot_wal(&self) -> Arc<DistributedHotWal> {
        self.hot_wal.clone()
    }

    /// Get the trace index (for cold lookups)
    pub fn trace_index(&self) -> Arc<TraceIndex> {
        self.trace_index.clone()
    }

    /// Get the cluster manager
    pub fn cluster(&self) -> Arc<ClusterManager> {
        self.cluster.clone()
    }

    /// Get this node's ID
    pub fn node_id(&self) -> &str {
        self.hot_wal.node_id()
    }

    /// Get pipeline statistics
    pub fn stats(&self) -> &DistributedPipelineStats {
        &self.stats
    }

    /// Get the number of spans in the hot index
    pub async fn hot_span_count(&self) -> usize {
        self.hot_wal.hot_index_len().await
    }

    /// Get the number of spans in the local buffer (not yet flushed to S3)
    pub async fn buffer_len(&self) -> usize {
        self.hot_wal.buffer_len().await
    }

    /// Query spans from the local hot index
    pub async fn query_local(&self, predicate: &dyn Fn(&Span) -> bool) -> Vec<Span> {
        self.hot_wal.query_local(predicate).await
    }

    /// Query spans from all nodes' hot WAL files
    pub async fn query_all(
        &self,
        predicate: impl Fn(&Span) -> bool + Send + Sync + 'static,
    ) -> Result<Vec<Span>> {
        self.hot_wal.query_all(predicate).await
    }

    /// Graceful shutdown
    #[instrument(skip(self))]
    pub async fn shutdown(&mut self) -> Result<()> {
        info!("Shutting down distributed ingest pipeline");

        // Stop background tasks
        for handle in self.background_tasks.drain(..) {
            handle.abort();
        }

        // Flush any remaining data
        self.hot_wal.shutdown().await?;

        // Leave cluster
        self.cluster.leave().await?;

        info!("Distributed ingest pipeline shutdown complete");

        Ok(())
    }
}

/// Result of a distributed ingest operation
#[derive(Debug, Default)]
pub struct DistributedIngestResult {
    /// Validation statistics
    pub validation_stats: ValidationStats,

    /// Number of spans added to hot WAL
    pub hot_span_count: usize,
}

/// Builder for DistributedIngestPipeline
pub struct DistributedPipelineBuilder {
    config: DistributedPipelineConfig,
    core_config: Option<Arc<Config>>,
}

impl DistributedPipelineBuilder {
    pub fn new() -> Self {
        Self {
            config: DistributedPipelineConfig::default(),
            core_config: None,
        }
    }

    pub fn node_id(mut self, id: impl Into<String>) -> Self {
        self.config.wal.node_id = Some(id.into());
        self
    }

    pub fn redis_url(mut self, url: impl Into<String>) -> Self {
        self.config.wal.redis_url = url.into();
        self
    }

    pub fn wal_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.config.wal.wal_prefix = prefix.into();
        self
    }

    pub fn flush_interval(mut self, interval: Duration) -> Self {
        self.config.wal.flush_interval = interval;
        self
    }

    pub fn hot_window(mut self, window: Duration) -> Self {
        self.config.wal.hot_window = window;
        self
    }

    pub fn compaction_interval(mut self, interval: Duration) -> Self {
        self.config.compaction.interval = interval;
        self
    }

    pub fn compaction_enabled(mut self, enabled: bool) -> Self {
        self.config.compaction.enabled = enabled;
        self
    }

    pub fn strict_validation(mut self, strict: bool) -> Self {
        self.config.strict_validation = strict;
        self
    }

    pub fn heartbeat_interval(mut self, interval: Duration) -> Self {
        self.config.cluster.heartbeat_interval = interval;
        self
    }

    pub fn core_config(mut self, config: Arc<Config>) -> Self {
        self.core_config = Some(config);
        self
    }

    pub async fn build(
        self,
        storage: Arc<dyn ObjectStorage>,
        coordinator: Arc<dyn WalCoordinatorTrait>,
        trace_index: Arc<TraceIndex>,
    ) -> Result<DistributedIngestPipeline> {
        let core_config = self
            .core_config
            .unwrap_or_else(|| Arc::new(Config::default()));

        DistributedIngestPipeline::new(storage, coordinator, trace_index, core_config, self.config)
            .await
    }
}

impl Default for DistributedPipelineBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wal_coordinator::MockWalCoordinator;
    use lmql_storage::MemoryBackend;

    async fn test_pipeline() -> (DistributedIngestPipeline, Arc<MockWalCoordinator>) {
        let storage = Arc::new(MemoryBackend::new());
        let coordinator = Arc::new(MockWalCoordinator::new());
        let trace_index = Arc::new(TraceIndex::new());
        let core_config = Arc::new(Config::default());

        let config = DistributedPipelineConfig {
            wal: DistributedWalConfig {
                node_id: Some("test-node".to_string()),
                max_buffer_size: 100,
                ..Default::default()
            },
            compaction: CompactionConfig {
                enabled: false, // Disable for tests
                ..Default::default()
            },
            ..Default::default()
        };

        let pipeline = DistributedIngestPipeline::new(
            storage,
            coordinator.clone(),
            trace_index,
            core_config,
            config,
        )
        .await
        .unwrap();

        (pipeline, coordinator)
    }

    #[tokio::test]
    async fn test_ingest_basic() {
        let (mut pipeline, _) = test_pipeline().await;

        let spans = vec![Span::new("op1", "project"), Span::new("op2", "project")];

        let result = pipeline.ingest(spans).await.unwrap();

        assert_eq!(result.validation_stats.valid, 2);
        assert_eq!(result.hot_span_count, 2);
        assert_eq!(pipeline.hot_span_count().await, 2);
    }

    #[tokio::test]
    async fn test_ingest_with_validation() {
        let (mut pipeline, _) = test_pipeline().await;

        let mut invalid_span = Span::new("op1", "project");
        invalid_span.project = "".to_string(); // Invalid

        let spans = vec![Span::new("valid", "project"), invalid_span];

        let result = pipeline.ingest(spans).await.unwrap();

        assert_eq!(result.validation_stats.valid, 1);
        assert_eq!(result.validation_stats.rejected, 1);
        assert_eq!(result.hot_span_count, 1);
    }

    #[tokio::test]
    async fn test_query_local() {
        let (mut pipeline, _) = test_pipeline().await;

        let spans = vec![
            Span::new("http.request", "project"),
            Span::new("db.query", "project"),
            Span::new("http.response", "project"),
        ];

        pipeline.ingest(spans).await.unwrap();

        let http_spans = pipeline.query_local(&|s| s.name.starts_with("http.")).await;

        assert_eq!(http_spans.len(), 2);
    }

    #[tokio::test]
    async fn test_node_id() {
        let (pipeline, _) = test_pipeline().await;
        assert_eq!(pipeline.node_id(), "test-node");
    }

    #[tokio::test]
    async fn test_builder() {
        let storage = Arc::new(MemoryBackend::new());
        let coordinator = Arc::new(MockWalCoordinator::new());
        let trace_index = Arc::new(TraceIndex::new());

        let pipeline = DistributedPipelineBuilder::new()
            .node_id("builder-node")
            .compaction_enabled(false)
            .flush_interval(Duration::from_millis(50))
            .build(storage, coordinator, trace_index)
            .await
            .unwrap();

        assert_eq!(pipeline.node_id(), "builder-node");
    }

    #[tokio::test]
    async fn test_shutdown() {
        let (mut pipeline, coordinator) = test_pipeline().await;

        // Ingest some spans
        let spans = vec![Span::new("op1", "project")];
        pipeline.ingest(spans).await.unwrap();

        // Shutdown
        pipeline.shutdown().await.unwrap();

        // Node should be unregistered
        let nodes = coordinator.list_active_nodes().await.unwrap();
        assert!(!nodes.contains(&"test-node".to_string()));
    }
}
