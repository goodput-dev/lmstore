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

    /// Age after which a WAL file still registered is deleted (default:
    /// 12 h). Compaction deletes each file once its spans are committed, so
    /// only a file that cannot be read stays this long; a shorter age would
    /// delete files a slow compaction has not reached yet.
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
            hot_retention: Duration::from_secs(12 * 3600),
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

    /// Internal compaction logic.
    ///
    /// Exactly once per WAL file, across retries and servers: each file is
    /// turned into segments whose ids derive from the file key
    /// ([`wal_segment_id`]), committed with [`SegmentFlusher::flush_batch_once`]
    /// (an id already in the manifest is not added again), and only then
    /// unregistered and deleted. A server that compacts a file another one
    /// just committed adds nothing; a crash between the commit and the
    /// unregistration is repaired by the next cycle the same way. Spans of a
    /// project deleted after their file was written are dropped in the same
    /// atomic commit (the deletion's tombstone in the manifest). Readers
    /// list the hot WAL before they read the manifest, so the file's spans
    /// are always visible in one of them (the unified scan removes the
    /// overlap).
    async fn do_compact(&self, files: &[WalFileMeta]) -> Result<CompactionStats> {
        let mut stats = CompactionStats::default();
        let mut segments = Vec::new();
        // When each segment's spans were written (its WAL file's time).
        let mut written_at = std::collections::HashMap::new();
        // Which file each segment comes from (identity hash).
        let mut source = std::collections::HashMap::new();
        let mut done = Vec::new();
        let mut done_files = Vec::new();
        for file in files {
            let (written_at_ms, spans) = match self.read_wal_file(file).await {
                Ok(read) => read,
                Err(Error::SegmentNotFound { .. }) => {
                    // Compacted and deleted by another server.
                    self.coordinator.remove_wal_file(&file.key).await?;
                    continue;
                }
                Err(e) => {
                    warn!(key = %file.key, error = %e, "Failed to read WAL file, skipping");
                    continue;
                }
            };
            stats.files_compacted += 1;
            stats.spans_compacted += spans.len();
            let file_id = wal_file_identity(&file.key, written_at_ms);
            for (i, mut segment) in self.build_segments(spans).into_iter().enumerate() {
                segment.metadata.id = wal_segment_id(&file.key, written_at_ms, i);
                written_at.insert(segment.metadata.id, written_at_ms);
                source.insert(segment.metadata.id, file_id);
                segments.push(segment);
            }
            done.push(file.key.clone());
            done_files.push(file_id);
        }
        if done.is_empty() {
            return Ok(stats);
        }

        // Index before the manifest commit: the trace index then always
        // covers every committed segment (a crash before the commit leaves
        // entries for segments the manifest never references, which readers
        // ignore).
        for segment in &segments {
            self.update_trace_index(segment)?;
        }
        // One commit for the cycle, which also records the files as
        // committed. Segments of a file committed before (by another server,
        // or before a crash; its segments may since have been merged away)
        // and spans of a project deleted after they were written are not
        // added.
        let flush_stats = self
            .flusher
            .flush_batch_once(
                segments,
                |manifest, entry| {
                    let at = written_at.get(&entry.id).copied().unwrap_or(i64::MAX);
                    let committed = source
                        .get(&entry.id)
                        .is_some_and(|f| manifest.wal_file_committed(*f));
                    !committed
                        && !entry
                            .projects
                            .iter()
                            .any(|p| manifest.is_deleted_before(p, at))
                },
                |manifest| manifest.record_wal_files(&done_files, Utc::now()),
            )
            .await?;
        stats.segments_created += flush_stats.segments;
        stats.bytes_written += flush_stats.bytes;

        for key in &done {
            self.coordinator.remove_wal_file(key).await?;
            if let Err(e) = self.storage.delete(key).await {
                if !matches!(e, Error::SegmentNotFound { .. }) {
                    warn!(key = %key, error = %e, "Failed to delete compacted WAL file");
                }
            }
        }

        info!(
            files = stats.files_compacted,
            segments = stats.segments_created,
            bytes = stats.bytes_written,
            "Flushed compacted segments"
        );

        Ok(stats)
    }

    /// Read a WAL file from S3 and deserialize spans
    async fn read_wal_file(&self, meta: &WalFileMeta) -> Result<(i64, Vec<Span>)> {
        let data = self.storage.get(&meta.key).await?;

        // Validated and copied to an aligned buffer if needed (object
        // storage bodies can start at any address).
        let wal_file: WireWalFile =
            lmql_storage::wire::decode_rkyv(&data).map_err(Error::Serialization)?;

        Ok((wal_file.created_at_ms, wal_file.into_spans()))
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

/// Identity of the WAL file at `key` written at `written_at_ms`, as recorded
/// in the manifest once its spans are committed
/// ([`lmql_storage::manifest::Manifest::record_wal_files`]).
pub fn wal_file_identity(key: &str, written_at_ms: i64) -> u64 {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("lmql-wal-file\0{}\0{}", key, written_at_ms).as_bytes());
    u64::from_le_bytes(digest[..8].try_into().expect("8 bytes"))
}

/// The id of segment `index` built from the WAL file at `key` written at
/// `written_at_ms` (from the file's own header): the same on every server
/// and every retry, so the manifest commit can tell a file already compacted
/// (see [`CompactionManager::do_compact`]). The write time keeps a key reused
/// after a sequence reset (a new Redis) from matching an older file.
pub fn wal_segment_id(key: &str, written_at_ms: i64, index: usize) -> lmql_storage::SegmentId {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(
        format!("lmql-wal-segment\0{}\0{}\0{}", key, written_at_ms, index).as_bytes(),
    );
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    let uuid = uuid::Builder::from_random_bytes(bytes).into_uuid();
    lmql_storage::SegmentId::from_uuid(uuid)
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

    /// Two servers compacting the same WAL files, concurrently and
    /// repeatedly, commit every span exactly once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn wal_files_are_compacted_exactly_once_across_servers() {
        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let coordinator = Arc::new(MockWalCoordinator::new());
        let mut expected = 0;
        let mut first = None;
        for f in 0..6u64 {
            let spans: Vec<Span> = (0..(50 + f as usize * 10))
                .map(|i| Span::new(format!("op{}", i % 3), format!("p{}", i % 4)))
                .collect();
            expected += spans.len();
            let file = crate::distributed_wal::WireWalFile::new("node-x".into(), f, spans);
            let data = rkyv::to_bytes::<_, 4096>(&file).unwrap();
            let key = format!("wal/node-x/wal_{:016}.rkyv", f);
            let meta = WalFileMeta {
                node_id: "node-x".into(),
                key: key.clone(),
                created_at: Utc::now(),
                span_count: file.spans.len(),
                size_bytes: data.len(),
            };
            if f == 0 {
                first = Some((meta, data.to_vec()));
            }
            storage
                .put(&key, bytes::Bytes::copy_from_slice(&data))
                .await
                .unwrap();
            coordinator
                .register_wal_file(&WalFileMeta {
                    node_id: "node-x".into(),
                    key,
                    created_at: Utc::now(),
                    span_count: file.spans.len(),
                    size_bytes: data.len(),
                })
                .await
                .unwrap();
        }
        let server = || {
            let (storage, coordinator) = (storage.clone(), coordinator.clone());
            async move {
                Arc::new(
                    CompactionManager::new(
                        storage,
                        coordinator,
                        Arc::new(TraceIndex::new()),
                        Arc::new(Config::default()),
                        CompactionConfig {
                            batch_size: 40,
                            min_files_to_compact: 1,
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap(),
                )
            }
        };
        let (a, b) = (server().await, server().await);
        let runs = (0..3)
            .flat_map(|_| [a.clone(), b.clone()])
            .map(|c| tokio::spawn(async move { c.compact().await.unwrap() }));
        for run in futures::future::join_all(runs).await {
            run.unwrap();
        }
        let total = |m: &lmql_storage::manifest::Manifest| {
            m.segments().iter().map(|e| e.span_count).sum::<usize>()
        };
        let manifest = ManifestManager::new(storage.clone()).await.unwrap();
        assert_eq!(total(&*manifest.current().await), expected);

        // A file whose unregistration was lost (crash after the commit) is
        // compacted again without adding anything.
        let (meta, data) = first.unwrap();
        let reput = || {
            let (storage, key, data) = (storage.clone(), meta.key.clone(), data.clone());
            async move { storage.put(&key, bytes::Bytes::from(data)).await.unwrap() }
        };
        reput().await;
        coordinator.register_wal_file(&meta).await.unwrap();
        a.compact().await.unwrap();
        manifest.reload().await.unwrap();
        assert_eq!(total(&*manifest.current().await), expected);

        // ...also after storage compaction merged its segments away (the
        // segment ids alone no longer tell).
        let written_at = lmql_storage::wire::decode_rkyv::<WireWalFile>(&data)
            .unwrap()
            .created_at_ms;
        let ids: Vec<_> = (0..10)
            .map(|i| wal_segment_id(&meta.key, written_at, i))
            .collect();
        manifest
            .commit_edit(|m| {
                let merged: Vec<_> = m
                    .segments()
                    .iter()
                    .filter(|e| ids.contains(&e.id))
                    .cloned()
                    .collect();
                assert!(!merged.is_empty());
                m.remove_segments_by_id(&merged.iter().map(|e| e.id).collect::<Vec<_>>());
                for mut e in merged {
                    e.id = lmql_storage::SegmentId::new();
                    m.add_segment(e);
                }
            })
            .await
            .unwrap();
        reput().await;
        coordinator.register_wal_file(&meta).await.unwrap();
        b.compact().await.unwrap();
        manifest.reload().await.unwrap();
        assert_eq!(total(&*manifest.current().await), expected);
        assert!(coordinator.list_wal_files().await.unwrap().is_empty());
        let segments = storage.list("segments/").await.unwrap();
        assert_eq!(
            segments.len(),
            manifest.current().await.segment_count(),
            "duplicate uploads are deleted"
        );
    }

    /// Spans still in a WAL when their project is deleted are never
    /// committed; spans written after the deletion are.
    #[tokio::test]
    async fn deleted_projects_in_flight_spans_are_dropped() {
        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let coordinator = Arc::new(MockWalCoordinator::new());
        let write = |seq: u64, spans: Vec<Span>| {
            let (storage, coordinator) = (storage.clone(), coordinator.clone());
            async move {
                let file = crate::distributed_wal::WireWalFile::new("n".into(), seq, spans);
                let data = rkyv::to_bytes::<_, 4096>(&file).unwrap();
                let key = format!("wal/n/wal_{:016}.rkyv", seq);
                storage
                    .put(&key, bytes::Bytes::copy_from_slice(&data))
                    .await
                    .unwrap();
                coordinator
                    .register_wal_file(&WalFileMeta {
                        node_id: "n".into(),
                        key,
                        created_at: Utc::now(),
                        span_count: file.spans.len(),
                        size_bytes: data.len(),
                    })
                    .await
                    .unwrap();
            }
        };
        let spans = |project: &str, n: usize| -> Vec<Span> {
            (0..n)
                .map(|i| Span::new(format!("op{}", i), project))
                .collect()
        };
        write(1, [spans("gone", 7), spans("kept", 5)].concat()).await;
        tokio::time::sleep(Duration::from_millis(5)).await;
        let manifest = ManifestManager::new(storage.clone()).await.unwrap();
        manifest
            .commit_edit(|m| m.delete_project_spans_before("gone", Utc::now()))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        // The name used again after the deletion.
        write(2, spans("gone", 3)).await;

        let compactor = CompactionManager::new(
            storage.clone(),
            coordinator.clone(),
            Arc::new(TraceIndex::new()),
            Arc::new(Config::default()),
            CompactionConfig {
                min_files_to_compact: 1,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        compactor.compact().await.unwrap();
        manifest.reload().await.unwrap();
        let current = manifest.current().await;
        let count = |p: &str| {
            current
                .segments()
                .iter()
                .filter(|e| e.projects.iter().any(|x| x == p))
                .map(|e| e.span_count)
                .sum::<usize>()
        };
        assert_eq!(count("kept"), 5);
        assert_eq!(
            count("gone"),
            3,
            "only the spans written after the deletion"
        );
        assert!(coordinator.list_wal_files().await.unwrap().is_empty());
        assert_eq!(
            storage.list("segments/").await.unwrap().len(),
            current.segment_count()
        );
    }

    #[tokio::test]
    async fn test_config_default() {
        let config = CompactionConfig::default();
        assert_eq!(config.interval, Duration::from_secs(10));
        assert_eq!(config.batch_size, 100_000);
        assert!(config.enabled);
    }
}
