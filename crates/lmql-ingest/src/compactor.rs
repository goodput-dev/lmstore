//! WAL Compaction Manager
//!
//! Background process that compacts hot WAL files into cold segments.
//! This moves data from the distributed hot WAL (S3) to optimized segment storage.
//!
//! Compaction flow:
//! 1. List uncompacted WAL files from coordinator
//! 2. Read WAL file data from S3
//! 3. Build segments from spans
//! 4. Flush segments to cold storage
//! 5. Update trace index
//! 6. Mark files as compacted
//! 7. Delete old WAL files after retention

use chrono::Utc;
use lmql_core::{Config, Error, Result, Span};
use lmql_index::{TimeBucket, TraceIndex, TraceLocation};
use lmql_storage::{ManifestManager, ObjectStorage, Segment};
use rayon::prelude::*;
use rkyv::Deserialize as RkyvDeserialize;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;
use tracing::{debug, info, instrument, warn};

use crate::distributed_wal::{WalFileMeta, WireWalFile};
use crate::flusher::SegmentFlusher;
use crate::wal_coordinator::WalCoordinatorTrait;

/// Configuration for the compaction manager
#[derive(Clone, Debug)]
pub struct CompactionConfig {
    /// How often to run compaction (default: 10s)
    pub interval: Duration,

    /// Maximum spans to include in a single segment (default: 100_000)
    pub batch_size: usize,

    /// How long to keep WAL files after compaction (default: 30s)
    pub hot_retention: Duration,

    /// Whether compaction is enabled
    pub enabled: bool,

    /// Minimum number of WAL files to trigger compaction
    pub min_files_to_compact: usize,
}

impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(10),
            batch_size: 100_000,
            hot_retention: Duration::from_secs(30),
            enabled: true,
            min_files_to_compact: 1,
        }
    }
}

/// Statistics from a compaction run
#[derive(Debug, Default, Clone)]
pub struct CompactionStats {
    /// Number of WAL files processed
    pub files_compacted: usize,

    /// Total spans compacted
    pub spans_compacted: usize,

    /// Number of segments created
    pub segments_created: usize,

    /// Total bytes written
    pub bytes_written: usize,

    /// Duration of compaction
    pub duration_ms: u64,
}

/// Compaction manager that moves data from hot WAL to cold segments
pub struct CompactionManager {
    /// S3 storage backend
    storage: Arc<dyn ObjectStorage>,

    /// WAL coordinator for file metadata
    coordinator: Arc<dyn WalCoordinatorTrait>,

    /// Segment flusher for writing segments
    flusher: SegmentFlusher,

    /// Trace index for updates
    trace_index: Arc<TraceIndex>,

    /// Time bucket configuration
    time_bucket: TimeBucket,

    /// Configuration
    config: CompactionConfig,

    /// Core config for segment building
    #[allow(dead_code)]
    core_config: Arc<Config>,

    /// Files currently being compacted (to avoid double-processing)
    in_progress: RwLock<HashSet<String>>,
}

impl CompactionManager {
    /// Create a new compaction manager
    #[instrument(skip(storage, coordinator, trace_index, core_config))]
    pub async fn new(
        storage: Arc<dyn ObjectStorage>,
        coordinator: Arc<dyn WalCoordinatorTrait>,
        trace_index: Arc<TraceIndex>,
        core_config: Arc<Config>,
        config: CompactionConfig,
    ) -> Result<Self> {
        let manifest = Arc::new(ManifestManager::new(storage.clone()).await?);
        let flusher = SegmentFlusher::new(storage.clone(), manifest);

        Ok(Self {
            storage,
            coordinator,
            flusher,
            trace_index,
            time_bucket: TimeBucket::default(),
            config,
            core_config,
            in_progress: RwLock::new(HashSet::new()),
        })
    }

    /// Run a single compaction cycle
    #[instrument(skip(self))]
    pub async fn compact(&self) -> Result<CompactionStats> {
        let start = std::time::Instant::now();

        // Get list of WAL files to compact
        let wal_files = self.coordinator.list_wal_files().await?;

        if wal_files.len() < self.config.min_files_to_compact {
            debug!(
                files = wal_files.len(),
                min = self.config.min_files_to_compact,
                "Not enough files to compact"
            );
            return Ok(CompactionStats::default());
        }

        // Filter out files already being compacted
        let files_to_compact: Vec<WalFileMeta> = {
            let in_progress = self.in_progress.read().await;
            wal_files
                .into_iter()
                .filter(|f| !in_progress.contains(&f.key))
                .collect()
        };

        if files_to_compact.is_empty() {
            return Ok(CompactionStats::default());
        }

        info!(
            file_count = files_to_compact.len(),
            "Starting compaction cycle"
        );

        // Mark files as in-progress
        {
            let mut in_progress = self.in_progress.write().await;
            for file in &files_to_compact {
                in_progress.insert(file.key.clone());
            }
        }

        // Compact and clean up in_progress set when done
        let result = self.do_compact(&files_to_compact).await;

        // Remove from in-progress
        {
            let mut in_progress = self.in_progress.write().await;
            for file in &files_to_compact {
                in_progress.remove(&file.key);
            }
        }

        let mut stats = result?;
        stats.duration_ms = start.elapsed().as_millis() as u64;

        info!(
            files = stats.files_compacted,
            spans = stats.spans_compacted,
            segments = stats.segments_created,
            duration_ms = stats.duration_ms,
            "Compaction cycle completed"
        );

        Ok(stats)
    }

    /// Internal compaction logic
    async fn do_compact(&self, files: &[WalFileMeta]) -> Result<CompactionStats> {
        let mut stats = CompactionStats::default();

        // Read all WAL files and collect spans
        let mut all_spans = Vec::new();

        for file in files {
            match self.read_wal_file(file).await {
                Ok(spans) => {
                    stats.files_compacted += 1;
                    all_spans.extend(spans);
                }
                Err(e) => {
                    warn!(key = %file.key, error = %e, "Failed to read WAL file, skipping");
                }
            }
        }

        if all_spans.is_empty() {
            return Ok(stats);
        }

        stats.spans_compacted = all_spans.len();

        // Build segments in batches (one project each, so the flusher keeps
        // their ids)
        let segments = self.build_segments(all_spans);
        let segment_count = segments.len();

        // Index before the manifest commit: the trace index then always
        // covers every committed segment (a crash before the commit leaves
        // entries for segments the manifest never references, which readers
        // ignore).
        for segment in &segments {
            self.update_trace_index(segment)?;
        }

        // Flush segments
        let flush_stats = self.flusher.flush_batch(segments).await?;

        stats.segments_created = flush_stats.segments;
        stats.bytes_written = flush_stats.bytes;

        info!(
            segments = segment_count,
            bytes = flush_stats.bytes,
            "Flushed compacted segments"
        );

        Ok(stats)
    }

    /// Read a WAL file from S3 and deserialize spans
    async fn read_wal_file(&self, meta: &WalFileMeta) -> Result<Vec<Span>> {
        let data = self.storage.get(&meta.key).await?;

        let archived = rkyv::check_archived_root::<WireWalFile>(&data)
            .map_err(|e| Error::Serialization(e.to_string()))?;

        let wal_file: WireWalFile =
            RkyvDeserialize::deserialize(archived, &mut rkyv::Infallible).unwrap();

        Ok(wal_file.into_spans())
    }

    /// Build segments from spans
    fn build_segments(&self, spans: Vec<Span>) -> Vec<Segment> {
        if spans.is_empty() {
            return Vec::new();
        }

        // One project per segment, then split into batches based on config
        let batch_size = self.config.batch_size.max(1);
        let mut by_project: std::collections::BTreeMap<String, Vec<Span>> =
            std::collections::BTreeMap::new();
        for span in spans {
            by_project
                .entry(span.project.clone())
                .or_default()
                .push(span);
        }

        let mut segments = Vec::new();
        for project_spans in by_project.into_values() {
            for chunk in project_spans.chunks(batch_size) {
                segments.push(Segment::new(chunk.to_vec()));
            }
        }

        segments
    }

    /// Update the trace index for compacted spans
    fn update_trace_index(&self, segment: &Segment) -> Result<()> {
        let segment_id = segment.metadata.id.to_string();

        // Build index entries in parallel
        let entries: Vec<_> = segment
            .spans
            .par_iter()
            .map(|span| {
                let bucket = self.time_bucket.bucket_for(span.start_time);
                let location = TraceLocation::new(&segment_id, bucket);
                (span.trace_id(), location)
            })
            .collect();

        // Batch insert and mark the segment as covered
        self.trace_index.insert_segment(&segment_id, entries)?;

        Ok(())
    }

    /// Clean up old WAL files that have been compacted
    #[instrument(skip(self))]
    pub async fn cleanup_old_files(&self) -> Result<usize> {
        let cutoff = Utc::now() - chrono::Duration::from_std(self.config.hot_retention).unwrap();

        let expired = self.coordinator.list_expired_files(cutoff).await?;

        let mut deleted = 0;
        for meta in expired {
            // Delete from S3
            if let Err(e) = self.storage.delete(&meta.key).await {
                warn!(key = %meta.key, error = %e, "Failed to delete expired WAL file");
                continue;
            }

            // Remove from coordinator
            if let Err(e) = self.coordinator.remove_wal_file(&meta.key).await {
                warn!(key = %meta.key, error = %e, "Failed to remove WAL file from coordinator");
                continue;
            }

            deleted += 1;
            debug!(key = %meta.key, "Deleted expired WAL file");
        }

        if deleted > 0 {
            info!(count = deleted, "Cleaned up expired WAL files");
        }

        Ok(deleted)
    }

    /// Start background compaction task
    pub fn start_background(self: Arc<Self>) -> tokio::task::JoinHandle<()> {
        let interval = self.config.interval;
        let enabled = self.config.enabled;

        tokio::spawn(async move {
            if !enabled {
                info!("Compaction disabled, background task not starting");
                return;
            }

            let mut ticker = tokio::time::interval(interval);
            loop {
                ticker.tick().await;

                // Run compaction
                if let Err(e) = self.compact().await {
                    warn!(error = %e, "Compaction cycle failed");
                }

                // Cleanup old files
                if let Err(e) = self.cleanup_old_files().await {
                    warn!(error = %e, "Cleanup cycle failed");
                }
            }
        })
    }

    /// Get the current configuration
    pub fn config(&self) -> &CompactionConfig {
        &self.config
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wal_coordinator::MockWalCoordinator;
    use lmql_storage::MemoryBackend;

    async fn test_compactor() -> (Arc<CompactionManager>, Arc<MockWalCoordinator>) {
        let storage = Arc::new(MemoryBackend::new());
        let coordinator = Arc::new(MockWalCoordinator::new());
        let trace_index = Arc::new(TraceIndex::new());
        let config = Arc::new(Config::default());

        let compaction_config = CompactionConfig {
            batch_size: 100,
            min_files_to_compact: 1,
            ..Default::default()
        };

        let compactor = Arc::new(
            CompactionManager::new(
                storage,
                coordinator.clone(),
                trace_index,
                config,
                compaction_config,
            )
            .await
            .unwrap(),
        );

        (compactor, coordinator)
    }

    #[tokio::test]
    async fn test_compact_empty() {
        let (compactor, _) = test_compactor().await;

        let stats = compactor.compact().await.unwrap();
        assert_eq!(stats.files_compacted, 0);
        assert_eq!(stats.spans_compacted, 0);
    }

    #[tokio::test]
    async fn test_build_segments() {
        let (compactor, _) = test_compactor().await;

        let spans: Vec<Span> = (0..250)
            .map(|i| Span::new(format!("op{}", i), "project"))
            .collect();

        let segments = compactor.build_segments(spans);

        // With batch_size=100, should create 3 segments (100, 100, 50)
        assert_eq!(segments.len(), 3);
        assert_eq!(segments[0].spans.len(), 100);
        assert_eq!(segments[1].spans.len(), 100);
        assert_eq!(segments[2].spans.len(), 50);
    }

    #[tokio::test]
    async fn test_config_default() {
        let config = CompactionConfig::default();
        assert_eq!(config.interval, Duration::from_secs(10));
        assert_eq!(config.batch_size, 100_000);
        assert!(config.enabled);
    }
}
