//! Distributed Hot WAL
//!
//! Provides sub-second visibility for recently ingested spans by storing WAL files in S3
//! and coordinating across multiple ingest nodes using Redis.
//!
//! Architecture:
//! - Each ingest node buffers spans locally and periodically flushes to S3
//! - Redis stores metadata about available WAL files for discovery
//! - Query nodes use scatter-gather to read from all WAL files
//! - Background compaction moves data from hot WAL to cold segments

use bytes::Bytes;
use chrono::{DateTime, Utc};
use lmql_core::{Error, Result, Span};
use lmql_storage::wire::WireSpan;
use lmql_storage::ObjectStorage;
use rkyv::{Archive, Deserialize as RkyvDeserialize, Serialize as RkyvSerialize};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;
use tracing::{debug, info, instrument, warn};
use uuid::Uuid;

use crate::hot_index::HotIndex;
use crate::wal_coordinator::WalCoordinatorTrait;

/// Configuration for distributed WAL
#[derive(Clone, Debug)]
pub struct DistributedWalConfig {
    /// Unique node identifier (auto-generated if not provided)
    pub node_id: Option<String>,

    /// Interval for flushing local buffer to S3 (default: 100ms)
    pub flush_interval: Duration,

    /// Maximum spans to buffer before forced flush (default: 10_000)
    pub max_buffer_size: usize,

    /// Hot window duration - how long WAL files are kept (default: 30s)
    pub hot_window: Duration,

    /// S3 prefix for WAL files
    pub wal_prefix: String,

    /// Redis connection URL
    pub redis_url: String,
}

impl Default for DistributedWalConfig {
    fn default() -> Self {
        Self {
            node_id: None,
            flush_interval: Duration::from_millis(100),
            max_buffer_size: 10_000,
            hot_window: Duration::from_secs(30),
            wal_prefix: "hot-wal".to_string(),
            redis_url: "redis://127.0.0.1:6379".to_string(),
        }
    }
}

/// Wire format for distributed WAL entries
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireWalFile {
    /// Node that wrote this file
    pub node_id: String,

    /// Timestamp when file was created
    pub created_at_ms: i64,

    /// Sequence number within node
    pub sequence: u64,

    /// The spans
    pub spans: Vec<WireSpan>,
}

impl WireWalFile {
    /// Create a new WAL file
    pub fn new(node_id: String, sequence: u64, spans: Vec<Span>) -> Self {
        Self {
            node_id,
            created_at_ms: Utc::now().timestamp_millis(),
            sequence,
            spans: spans.iter().map(WireSpan::from).collect(),
        }
    }

    /// Convert spans back to Span objects
    pub fn into_spans(self) -> Vec<Span> {
        self.spans.into_iter().map(|ws| ws.into_span()).collect()
    }
}

/// Metadata about a WAL file stored in Redis
#[derive(Clone, Debug)]
pub struct WalFileMeta {
    /// Node that created this file
    pub node_id: String,

    /// S3 key for the file
    pub key: String,

    /// When the file was created
    pub created_at: DateTime<Utc>,

    /// Number of spans in the file
    pub span_count: usize,

    /// Approximate size in bytes
    pub size_bytes: usize,
}

/// Distributed Hot WAL
///
/// Each ingest node maintains:
/// - A local buffer of recently received spans
/// - Periodic flush to S3 as WAL files
/// - Redis coordination for file discovery
/// - Local hot index for fast lookups
pub struct DistributedHotWal {
    /// This node's unique identifier
    node_id: String,

    /// Local buffer of spans not yet flushed to S3
    local_buffer: RwLock<Vec<Span>>,

    /// Current sequence number for this node
    sequence: RwLock<u64>,

    /// S3 storage backend
    storage: Arc<dyn ObjectStorage>,

    /// Redis coordinator for metadata
    coordinator: Arc<dyn WalCoordinatorTrait>,

    /// Local hot index for this node's data
    hot_index: Arc<HotIndex>,

    /// Configuration
    config: DistributedWalConfig,
}

impl DistributedHotWal {
    /// Create a new distributed WAL
    #[instrument(skip(storage, coordinator), fields(node_id))]
    pub async fn new(
        storage: Arc<dyn ObjectStorage>,
        coordinator: Arc<dyn WalCoordinatorTrait>,
        config: DistributedWalConfig,
    ) -> Result<Self> {
        let node_id = config.node_id.clone().unwrap_or_else(|| {
            let hostname = hostname::get()
                .map(|h| h.to_string_lossy().to_string())
                .unwrap_or_else(|_| "unknown".to_string());
            format!("{}-{}", hostname, Uuid::new_v4().as_simple())
        });

        info!(node_id = %node_id, "Starting distributed hot WAL");

        // Register this node with the coordinator
        coordinator.register_node(&node_id).await?;

        // Recover sequence number from any existing WAL files
        let sequence = coordinator.get_node_sequence(&node_id).await?.unwrap_or(0);

        Ok(Self {
            node_id,
            local_buffer: RwLock::new(Vec::with_capacity(config.max_buffer_size)),
            sequence: RwLock::new(sequence),
            storage,
            coordinator,
            hot_index: Arc::new(HotIndex::new(config.hot_window)),
            config,
        })
    }

    /// Create a read-only accessor for query-only nodes
    ///
    /// Unlike `new()`, this does NOT:
    /// - Register with the coordinator
    /// - Support appending spans
    /// - Start background flush/cleanup tasks
    ///
    /// It CAN:
    /// - Query all WAL files via scatter-gather
    #[instrument(skip(storage, coordinator), fields(node_id))]
    pub async fn read_only(
        storage: Arc<dyn ObjectStorage>,
        coordinator: Arc<dyn WalCoordinatorTrait>,
        config: DistributedWalConfig,
    ) -> Result<Self> {
        let node_id = config.node_id.clone().unwrap_or_else(|| {
            format!("query-{}", Uuid::new_v4().as_simple())
        });

        info!(node_id = %node_id, "Starting read-only distributed hot WAL accessor");

        // Note: We do NOT register with the coordinator - this is read-only

        Ok(Self {
            node_id,
            local_buffer: RwLock::new(Vec::new()),
            sequence: RwLock::new(0),
            storage,
            coordinator,
            hot_index: Arc::new(HotIndex::new(config.hot_window)),
            config,
        })
    }

    /// Get this node's ID
    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    /// Append spans to the hot WAL
    ///
    /// Spans are buffered locally and indexed immediately for queries.
    /// Background task flushes to S3 periodically.
    #[instrument(skip(self, spans), fields(count = spans.len()))]
    pub async fn append(&self, spans: Vec<Span>) -> Result<()> {
        if spans.is_empty() {
            return Ok(());
        }

        // Add to local hot index for immediate queryability
        self.hot_index.insert_many(&spans).await;

        // Add to local buffer
        let mut buffer = self.local_buffer.write().await;
        buffer.extend(spans);

        // Check if we need to force flush
        if buffer.len() >= self.config.max_buffer_size {
            drop(buffer); // Release lock before flush
            self.flush_to_s3().await?;
        }

        Ok(())
    }

    /// Flush the local buffer to S3
    #[instrument(skip(self))]
    pub async fn flush_to_s3(&self) -> Result<Option<WalFileMeta>> {
        let spans = {
            let mut buffer = self.local_buffer.write().await;
            if buffer.is_empty() {
                return Ok(None);
            }
            std::mem::take(&mut *buffer)
        };

        let span_count = spans.len();

        // Increment sequence
        let seq = {
            let mut seq = self.sequence.write().await;
            *seq += 1;
            *seq
        };

        // Create WAL file
        let wal_file = WireWalFile::new(self.node_id.clone(), seq, spans);

        // Serialize with rkyv
        let data = rkyv::to_bytes::<_, 4096>(&wal_file)
            .map_err(|e| Error::Serialization(e.to_string()))?;
        let size_bytes = data.len();

        // Generate S3 key
        let key = format!(
            "{}/{}/wal_{:016}.rkyv",
            self.config.wal_prefix, self.node_id, seq
        );

        // Write to S3
        self.storage
            .put(&key, Bytes::copy_from_slice(&data))
            .await?;

        let meta = WalFileMeta {
            node_id: self.node_id.clone(),
            key: key.clone(),
            created_at: Utc::now(),
            span_count,
            size_bytes,
        };

        // Register with coordinator
        self.coordinator.register_wal_file(&meta).await?;

        debug!(
            key = %key,
            spans = span_count,
            bytes = size_bytes,
            "Flushed WAL file to S3"
        );

        Ok(Some(meta))
    }

    /// Query spans from this node's hot index
    #[instrument(skip(self, predicate))]
    pub async fn query_local(&self, predicate: &dyn Fn(&Span) -> bool) -> Vec<Span> {
        self.hot_index.query(predicate).await
    }

    /// Query all spans from all nodes' WAL files (scatter-gather)
    ///
    /// This fetches the list of WAL files from Redis, then reads them from S3 in parallel.
    #[instrument(skip(self, predicate))]
    pub async fn query_all(
        &self,
        predicate: impl Fn(&Span) -> bool + Send + Sync + 'static,
    ) -> Result<Vec<Span>> {
        // Get list of all WAL files from coordinator
        let wal_files = self.coordinator.list_wal_files().await?;

        if wal_files.is_empty() {
            return Ok(Vec::new());
        }

        debug!(file_count = wal_files.len(), "Querying across WAL files");

        // Read and filter in parallel
        let predicate = Arc::new(predicate);
        let handles: Vec<_> = wal_files
            .into_iter()
            .map(|meta| {
                let storage = self.storage.clone();
                let predicate = predicate.clone();
                tokio::spawn(async move { Self::read_and_filter(storage, meta, predicate).await })
            })
            .collect();

        // Gather results
        let mut all_spans = Vec::new();
        for handle in handles {
            match handle.await {
                Ok(Ok(spans)) => all_spans.extend(spans),
                Ok(Err(e)) => warn!(error = %e, "Failed to read WAL file"),
                Err(e) => warn!(error = %e, "Task panicked while reading WAL file"),
            }
        }

        Ok(all_spans)
    }

    /// Read a single WAL file and filter spans
    async fn read_and_filter(
        storage: Arc<dyn ObjectStorage>,
        meta: WalFileMeta,
        predicate: Arc<impl Fn(&Span) -> bool>,
    ) -> Result<Vec<Span>> {
        let data = storage.get(&meta.key).await?;

        let archived = rkyv::check_archived_root::<WireWalFile>(&data)
            .map_err(|e| Error::Serialization(e.to_string()))?;

        // Deserialize (infallible)
        let wal_file: WireWalFile =
            rkyv::Deserialize::deserialize(archived, &mut rkyv::Infallible).unwrap();

        let spans: Vec<Span> = wal_file
            .into_spans()
            .into_iter()
            .filter(|s| predicate(s))
            .collect();

        Ok(spans)
    }

    /// Get the number of spans in the local buffer
    pub async fn buffer_len(&self) -> usize {
        self.local_buffer.read().await.len()
    }

    /// Get spans currently in the local hot index
    pub async fn hot_index_len(&self) -> usize {
        self.hot_index.len().await
    }

    /// Start background flush task
    pub fn start_background_flush(self: Arc<Self>) -> tokio::task::JoinHandle<()> {
        let interval = self.config.flush_interval;

        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            loop {
                ticker.tick().await;
                if let Err(e) = self.flush_to_s3().await {
                    warn!(error = %e, "Background WAL flush failed");
                }
            }
        })
    }

    /// Start background cleanup task (removes old WAL files)
    pub fn start_background_cleanup(self: Arc<Self>) -> tokio::task::JoinHandle<()> {
        let hot_window = self.config.hot_window;
        let cleanup_interval = hot_window / 2;

        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(cleanup_interval);
            loop {
                ticker.tick().await;
                if let Err(e) = self.cleanup_old_files().await {
                    warn!(error = %e, "Background WAL cleanup failed");
                }
                self.hot_index.cleanup_expired().await;
            }
        })
    }

    /// Clean up WAL files older than hot_window
    #[instrument(skip(self))]
    async fn cleanup_old_files(&self) -> Result<()> {
        let cutoff = Utc::now() - chrono::Duration::from_std(self.config.hot_window).unwrap();

        let expired = self.coordinator.list_expired_files(cutoff).await?;

        for meta in expired {
            // Delete from S3
            if let Err(e) = self.storage.delete(&meta.key).await {
                warn!(key = %meta.key, error = %e, "Failed to delete expired WAL file");
                continue;
            }

            // Remove from coordinator
            self.coordinator.remove_wal_file(&meta.key).await?;

            debug!(key = %meta.key, "Cleaned up expired WAL file");
        }

        Ok(())
    }

    /// Graceful shutdown - flush remaining buffer
    pub async fn shutdown(&self) -> Result<()> {
        info!("Shutting down distributed hot WAL");

        // Flush any remaining spans
        self.flush_to_s3().await?;

        // Unregister from coordinator
        self.coordinator.unregister_node(&self.node_id).await?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wal_coordinator::MockWalCoordinator;
    use lmql_storage::MemoryBackend;

    async fn test_wal() -> (Arc<DistributedHotWal>, Arc<MockWalCoordinator>) {
        let storage = Arc::new(MemoryBackend::new());
        let coordinator = Arc::new(MockWalCoordinator::new());
        let config = DistributedWalConfig {
            node_id: Some("test-node".to_string()),
            max_buffer_size: 10,
            ..Default::default()
        };

        let wal = Arc::new(
            DistributedHotWal::new(storage, coordinator.clone(), config)
                .await
                .unwrap(),
        );

        (wal, coordinator)
    }

    #[tokio::test]
    async fn test_append_and_query_local() {
        let (wal, _) = test_wal().await;

        let spans = vec![
            Span::new("op1", "project"),
            Span::new("op2", "project"),
        ];

        wal.append(spans).await.unwrap();

        // Query from hot index
        let results = wal.query_local(&|s| s.name == "op1").await;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "op1");
    }

    #[tokio::test]
    async fn test_flush_to_s3() {
        let (wal, coordinator) = test_wal().await;

        let spans = vec![Span::new("op1", "project")];
        wal.append(spans).await.unwrap();

        let meta = wal.flush_to_s3().await.unwrap();
        assert!(meta.is_some());

        let meta = meta.unwrap();
        assert_eq!(meta.node_id, "test-node");
        assert_eq!(meta.span_count, 1);

        // Verify file was registered
        let files = coordinator.list_wal_files().await.unwrap();
        assert_eq!(files.len(), 1);
    }

    #[tokio::test]
    async fn test_buffer_auto_flush() {
        let (wal, _) = test_wal().await;

        // Buffer size is 10, so adding 15 should trigger flush
        let spans: Vec<Span> = (0..15)
            .map(|i| Span::new(format!("op{}", i), "project"))
            .collect();

        wal.append(spans).await.unwrap();

        // Buffer should have been flushed (only remainder)
        assert!(wal.buffer_len().await < 10);
    }

    #[tokio::test]
    async fn test_query_all() {
        let storage = Arc::new(MemoryBackend::new());
        let coordinator = Arc::new(MockWalCoordinator::new());
        let config = DistributedWalConfig {
            node_id: Some("test-node".to_string()),
            ..Default::default()
        };

        let wal = Arc::new(
            DistributedHotWal::new(storage.clone(), coordinator.clone(), config.clone())
                .await
                .unwrap(),
        );

        // Add spans and flush
        let spans = vec![
            Span::new("target", "project"),
            Span::new("other", "project"),
        ];
        wal.append(spans).await.unwrap();
        wal.flush_to_s3().await.unwrap();

        // Query across all files
        let results = wal.query_all(|s| s.name == "target").await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "target");
    }
}
