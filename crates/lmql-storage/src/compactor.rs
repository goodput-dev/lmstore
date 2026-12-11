//! Segment compaction
//!
//! Identifies and merges small segments to improve query performance.
//! Compaction runs in the background and uses atomic manifest commits.

use bytes::Bytes;
use chrono::{Duration, Utc};
use lmql_core::{CompactionConfig, Result};
use std::collections::HashMap;
use std::sync::Arc;
use tracing::instrument;

use crate::backend::ObjectStorage;
use crate::lifecycle::{
    recover_index_journal, JournalSegment, JournaledCommit, NoopHook, SegmentLifecycleHook,
};
use crate::manifest::{ManifestManager, SegmentEntry};
use crate::segment::{Segment, SegmentId};
use crate::segment_merger::{MergeStats, SegmentMerger};

/// Statistics from a compaction run
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct CompactionStats {
    /// Number of compaction tasks identified
    pub tasks_identified: usize,
    /// Number of tasks completed successfully
    pub tasks_completed: usize,
    /// Total segments merged
    pub segments_merged: usize,
    /// Total segments created
    pub segments_created: usize,
    /// Total bytes freed (source - merged)
    pub bytes_freed: i64,
    /// Total spans processed
    pub spans_processed: usize,
    /// v2 segments brought up to the current integrity level (rewritten
    /// with a checksum table, or footer checksum recorded); see
    /// [`crate::lifecycle::migrate_segments`].
    #[serde(default)]
    pub segments_upgraded: usize,
}

/// Segments upgraded by [`Compactor::run`] at most per run (the rest are
/// picked up by later runs).
pub const INTEGRITY_UPGRADES_PER_RUN: usize = 64;

/// A compaction task to merge a group of segments
#[derive(Debug, Clone)]
pub struct CompactionTask {
    /// Source segments to merge
    pub source_segments: Vec<SegmentEntry>,
    /// Time bucket these segments belong to (optional grouping key)
    pub time_bucket: Option<u64>,
    /// Estimated total size of source segments
    pub estimated_size: usize,
}

impl CompactionTask {
    /// Get source segment IDs
    pub fn source_ids(&self) -> Vec<SegmentId> {
        self.source_segments.iter().map(|e| e.id).collect()
    }
}

/// Compaction policy configuration
#[derive(Debug, Clone)]
pub struct CompactionPolicy {
    /// Maximum number of segments before triggering compaction
    pub max_segments: usize,
    /// Maximum total size before compaction (bytes)
    pub max_total_size: usize,
    /// Compact segments older than this duration
    pub age_threshold: std::time::Duration,
    /// Minimum segments to merge (avoid single-segment compaction)
    pub min_segments_to_merge: usize,
    /// Target merged segment size (bytes)
    pub target_segment_size: usize,
}

impl Default for CompactionPolicy {
    fn default() -> Self {
        Self {
            max_segments: 100,
            max_total_size: 1024 * 1024 * 1024, // 1GB
            age_threshold: std::time::Duration::from_secs(3600), // 1 hour
            min_segments_to_merge: 4,
            target_segment_size: 128 * 1024 * 1024, // 128MB
        }
    }
}

impl From<&CompactionConfig> for CompactionPolicy {
    fn from(config: &CompactionConfig) -> Self {
        Self {
            max_segments: config.max_segments,
            max_total_size: config.max_total_size_bytes,
            age_threshold: config.age_threshold,
            min_segments_to_merge: config.min_segments_to_merge,
            target_segment_size: config.target_segment_size_bytes,
        }
    }
}

/// Segment compactor
pub struct Compactor {
    storage: Arc<dyn ObjectStorage>,
    manifest: Arc<ManifestManager>,
    policy: CompactionPolicy,
    /// Index maintenance (trace, partition, duration, text) for merged and
    /// replaced segments.
    hook: Arc<dyn SegmentLifecycleHook>,
}

/// Journals older than this are assumed abandoned by a crashed compactor and
/// are repaired at the start of [`Compactor::run`].
pub const JOURNAL_RECOVERY_MIN_AGE: chrono::Duration = chrono::Duration::minutes(15);

impl Compactor {
    /// Create a new compactor with default policy
    pub fn new(storage: Arc<dyn ObjectStorage>, manifest: Arc<ManifestManager>) -> Self {
        Self {
            storage,
            manifest,
            policy: CompactionPolicy::default(),
            hook: Arc::new(NoopHook),
        }
    }

    /// Create a compactor with custom policy
    pub fn with_policy(
        storage: Arc<dyn ObjectStorage>,
        manifest: Arc<ManifestManager>,
        policy: CompactionPolicy,
    ) -> Self {
        Self {
            storage,
            manifest,
            policy,
            hook: Arc::new(NoopHook),
        }
    }

    /// Keep indexes in step with compaction (see [`JournaledCommit`]).
    pub fn with_hook(mut self, hook: Arc<dyn SegmentLifecycleHook>) -> Self {
        self.hook = hook;
        self
    }

    /// Create a compactor from config
    pub fn from_config(
        storage: Arc<dyn ObjectStorage>,
        manifest: Arc<ManifestManager>,
        config: &CompactionConfig,
    ) -> Self {
        Self::with_policy(storage, manifest, CompactionPolicy::from(config))
    }

    /// Identify segments that should be compacted
    ///
    /// Groups segments by time bucket and identifies groups that exceed thresholds.
    #[instrument(skip(self))]
    pub async fn identify_tasks(&self) -> Result<Vec<CompactionTask>> {
        let manifest = self.manifest.current().await;
        let now = Utc::now();
        let age_threshold =
            Duration::from_std(self.policy.age_threshold).unwrap_or_else(|_| Duration::hours(1));

        // Group segments by (time bucket of 6 hours, project set, tier).
        // Segments of different projects are never merged together, and
        // archived segments are never merged with hot ones.
        let bucket_duration = Duration::hours(6);
        let mut buckets: HashMap<(u64, Vec<String>, u8), Vec<SegmentEntry>> = HashMap::new();

        for segment in manifest.segments() {
            // Only consider segments older than age threshold
            if (now - segment.created_at) < age_threshold {
                continue;
            }

            // Calculate time bucket
            let bucket = (segment.min_timestamp.timestamp() / bucket_duration.num_seconds()) as u64;
            let mut projects = segment.projects.clone();
            projects.sort();
            buckets
                .entry((bucket, projects, segment.tier.as_u8()))
                .or_default()
                .push(segment.clone());
        }

        // Find buckets with enough segments to compact
        let mut tasks = Vec::new();

        for ((bucket, _, _), segments) in buckets {
            if segments.len() < self.policy.min_segments_to_merge {
                continue;
            }

            // Split into compaction groups based on target segment size
            let mut current_group = Vec::new();
            let mut current_size = 0;

            for segment in segments {
                current_group.push(segment.clone());
                current_size += segment.size_bytes;

                // If we've reached target size, create a task
                if current_size >= self.policy.target_segment_size
                    && current_group.len() >= self.policy.min_segments_to_merge
                {
                    tasks.push(CompactionTask {
                        source_segments: std::mem::take(&mut current_group),
                        time_bucket: Some(bucket),
                        estimated_size: current_size,
                    });
                    current_size = 0;
                }
            }

            // Handle remaining segments if enough
            if current_group.len() >= self.policy.min_segments_to_merge {
                tasks.push(CompactionTask {
                    source_segments: current_group,
                    time_bucket: Some(bucket),
                    estimated_size: current_size,
                });
            }
        }

        // Sort tasks by age (oldest first)
        tasks.sort_by(|a, b| {
            let a_oldest = a.source_segments.iter().map(|s| s.created_at).min();
            let b_oldest = b.source_segments.iter().map(|s| s.created_at).min();
            a_oldest.cmp(&b_oldest)
        });

        Ok(tasks)
    }

    /// Execute a single compaction task
    ///
    /// 1. Load source segments from storage
    /// 2. Merge them into a new segment
    /// 3. Write merged segment to storage
    /// 4. Atomically update manifest (add new, remove old)
    /// 5. Delete old segment files
    #[instrument(skip(self, task), fields(source_count = task.source_segments.len()))]
    pub async fn compact(&self, task: CompactionTask) -> Result<(Vec<SegmentEntry>, MergeStats)> {
        let source_ids = task.source_ids();
        let source_count = task.source_segments.len();

        tracing::info!(
            source_segments = source_count,
            estimated_size = task.estimated_size,
            "starting compaction"
        );

        // Phase 1: Load source segments (v1 or v2)
        let mut segments = Vec::with_capacity(source_count);
        for entry in &task.source_segments {
            let data = self.storage.get(&entry.storage_key).await?;
            let segment = Segment::deserialize(&data)?;
            segments.push(segment);
        }

        // Phase 2: Merge, one output segment per project
        let (merged, merge_stats) = SegmentMerger::merge_by_project(segments)?;

        // Phase 3: Serialize (always v2)
        let mut encoded = Vec::with_capacity(merged.len());
        let mut new_entries = Vec::with_capacity(merged.len());
        for segment in &merged {
            let data = segment.serialize()?;
            let storage_key = segment.metadata.storage_key();
            new_entries.push(SegmentEntry::for_segment(segment, storage_key, &data));
            encoded.push(data);
        }

        // Phase 4: journal, write, index the new segments, commit, then drop
        // the old ones from the indexes and storage. The indexes always cover
        // a superset of the manifest; a crash is repaired from the journal.
        let journal = JournaledCommit::begin(
            self.storage.as_ref(),
            self.hook.as_ref(),
            "compact",
            new_entries
                .iter()
                .map(|e| JournalSegment {
                    id: e.id,
                    storage_key: e.storage_key.clone(),
                })
                .collect(),
            source_ids.clone(),
            task.source_segments
                .iter()
                .map(|e| e.storage_key.clone())
                .collect(),
        )
        .await?;
        let write = async {
            for (entry, data) in new_entries.iter().zip(encoded) {
                self.storage
                    .put(&entry.storage_key, Bytes::from(data))
                    .await?;
            }
            journal.index_added(merged.iter())
        };
        if let Err(e) = write.await {
            journal.aborted().await?;
            return Err(e);
        }

        let added = new_entries.clone();
        let commit = self
            .manifest
            .try_commit_edit(|m| {
                // Inputs removed meanwhile (retention, another compactor):
                // committing would resurrect their spans.
                crate::manifest::require_present(m, &source_ids)?;
                m.remove_segments_by_id(&source_ids);
                m.add_segments(added.clone());
                Ok(())
            })
            .await;
        if let Err(e) = commit {
            journal.aborted().await?;
            return Err(e);
        }

        // Phase 5: drop old index entries and delete old segment files
        journal.committed().await?;

        tracing::info!(
            merged_segments = new_entries.len(),
            merged_span_count = merge_stats.total_spans,
            "compaction complete"
        );

        Ok((new_entries, merge_stats))
    }

    /// Run a full compaction cycle
    ///
    /// Identifies tasks and executes them one by one.
    #[instrument(skip(self))]
    pub async fn run(&self) -> Result<CompactionStats> {
        self.run_while(&|| true).await
    }

    /// Like [`Self::run`], but checks `keep_going` before each task (for
    /// example that a maintenance lease is still held) and stops early when
    /// it returns `false`.
    pub async fn run_while(
        &self,
        keep_going: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<CompactionStats> {
        // Plan against the newest manifest (other writers may have committed).
        self.manifest.reload().await?;
        // Finish or undo operations of a compactor that crashed mid-commit.
        let recovered = recover_index_journal(
            self.storage.as_ref(),
            &self.manifest,
            self.hook.as_ref(),
            JOURNAL_RECOVERY_MIN_AGE,
        )
        .await?;
        if !recovered.completed.is_empty() || !recovered.rolled_back.is_empty() {
            tracing::warn!(
                completed = recovered.completed.len(),
                rolled_back = recovered.rolled_back.len(),
                "repaired interrupted segment operations from the index journal"
            );
        }

        let tasks = self.identify_tasks().await?;
        let tasks_count = tasks.len();

        if tasks.is_empty() {
            tracing::debug!("no compaction tasks identified");
        } else {
            tracing::info!(tasks = tasks_count, "identified compaction tasks");
        }

        let mut stats = CompactionStats {
            tasks_identified: tasks_count,
            ..Default::default()
        };

        for task in tasks {
            if !keep_going() {
                tracing::info!("compaction stopped early");
                break;
            }
            let source_size: usize = task.source_segments.iter().map(|s| s.size_bytes).sum();
            let source_count = task.source_segments.len();

            match self.compact(task).await {
                Ok((entries, merge_stats)) => {
                    let new_size: usize = entries.iter().map(|e| e.size_bytes).sum();
                    stats.tasks_completed += 1;
                    stats.segments_merged += source_count;
                    stats.segments_created += entries.len();
                    stats.spans_processed += merge_stats.total_spans;
                    stats.bytes_freed += source_size as i64 - new_size as i64;
                }
                Err(e) => {
                    tracing::error!(error = %e, "compaction task failed");
                    // Continue with other tasks
                }
            }
        }

        // Bring older v2 files up to the current integrity level: rewrite
        // those without a checksum table, record the footer checksum of the
        // others (merged files above already have both).
        if keep_going() {
            match crate::lifecycle::migrate_segments(
                self.storage.clone(),
                &self.manifest,
                crate::lifecycle::MigrateScope::Checksums,
                false,
                Some(INTEGRITY_UPGRADES_PER_RUN),
                self.hook.as_ref(),
            )
            .await
            {
                Ok(report) => {
                    stats.segments_upgraded = report.migrated.len() + report.footers_recorded.len();
                    for (key, error) in &report.failed {
                        tracing::error!(key = %key, error = %error, "integrity upgrade failed");
                    }
                }
                Err(e) => tracing::error!(error = %e, "integrity upgrade failed"),
            }
        }

        tracing::info!(
            tasks_completed = stats.tasks_completed,
            segments_merged = stats.segments_merged,
            bytes_freed = stats.bytes_freed,
            "compaction run complete"
        );

        Ok(stats)
    }

    /// Check if compaction should run based on current state
    pub async fn should_compact(&self) -> bool {
        let manifest = self.manifest.current().await;

        // Check segment count threshold
        if manifest.segment_count() >= self.policy.max_segments {
            return true;
        }

        // Check total size threshold
        let total_size: usize = manifest.segments().iter().map(|s| s.size_bytes).sum();
        if total_size >= self.policy.max_total_size {
            return true;
        }

        // v2 files without a recorded footer checksum await an upgrade.
        manifest
            .segments()
            .iter()
            .any(|e| !e.is_legacy_format() && e.footer_checksum.is_none())
    }

    /// Get policy configuration
    pub fn policy(&self) -> &CompactionPolicy {
        &self.policy
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::MemoryBackend;
    use crate::segment::Segment;
    use lmql_core::Span;

    async fn create_test_compactor() -> (Compactor, Arc<MemoryBackend>, Arc<ManifestManager>) {
        let storage = Arc::new(MemoryBackend::new());
        let manifest = Arc::new(ManifestManager::new(storage.clone()).await.unwrap());

        let policy = CompactionPolicy {
            min_segments_to_merge: 2, // Lower threshold for testing
            age_threshold: std::time::Duration::from_secs(0), // No age threshold for testing
            ..Default::default()
        };

        let compactor = Compactor::with_policy(storage.clone(), manifest.clone(), policy);

        (compactor, storage, manifest)
    }

    async fn add_segment(
        storage: &Arc<MemoryBackend>,
        manifest: &Arc<ManifestManager>,
        span_count: usize,
    ) {
        let spans: Vec<Span> = (0..span_count)
            .map(|i| Span::new(format!("op{}", i), "test-project"))
            .collect();

        let segment = Segment::new(spans);
        let data = segment.serialize().unwrap();
        let storage_key = segment.metadata.storage_key();

        storage
            .put(&storage_key, Bytes::from(data.clone()))
            .await
            .unwrap();

        let entry = SegmentEntry::for_segment(&segment, storage_key, &data);

        manifest.commit_segment(entry).await.unwrap();
    }

    #[tokio::test]
    async fn test_identify_no_tasks() {
        let (compactor, _, _) = create_test_compactor().await;

        let tasks = compactor.identify_tasks().await.unwrap();
        assert!(tasks.is_empty());
    }

    #[tokio::test]
    async fn test_identify_tasks_with_segments() {
        let (compactor, storage, manifest) = create_test_compactor().await;

        // Add enough segments to trigger compaction
        for _ in 0..4 {
            add_segment(&storage, &manifest, 10).await;
        }

        let tasks = compactor.identify_tasks().await.unwrap();
        // Should identify at least one task
        assert!(!tasks.is_empty());
    }

    #[tokio::test]
    async fn test_compact_single_task() {
        let (compactor, storage, manifest) = create_test_compactor().await;

        // Add segments
        for _ in 0..3 {
            add_segment(&storage, &manifest, 10).await;
        }

        let tasks = compactor.identify_tasks().await.unwrap();
        assert!(!tasks.is_empty());

        let task = tasks.into_iter().next().unwrap();
        let source_count = task.source_segments.len();

        let (entries, merge_stats) = compactor.compact(task).await.unwrap();

        assert_eq!(merge_stats.source_segments, source_count);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].span_count > 0);
        assert!(entries[0].storage_key.ends_with(".vortex"));
    }

    #[tokio::test]
    async fn test_full_compaction_run() {
        let (compactor, storage, manifest) = create_test_compactor().await;

        // Add several segments
        for _ in 0..6 {
            add_segment(&storage, &manifest, 5).await;
        }

        let stats = compactor.run().await.unwrap();

        assert!(stats.tasks_identified > 0);
        assert!(stats.tasks_completed > 0);
        assert!(stats.segments_merged > 0);
    }

    #[tokio::test]
    async fn test_should_compact() {
        let (compactor, storage, manifest) = create_test_compactor().await;

        // Initially should not need compaction
        assert!(!compactor.should_compact().await);

        // Add many segments
        for _ in 0..100 {
            add_segment(&storage, &manifest, 1).await;
        }

        // Now should need compaction
        assert!(compactor.should_compact().await);
    }

    #[tokio::test]
    async fn test_mixed_v1_v2_compaction_writes_v2_per_project() {
        let (compactor, storage, manifest) = create_test_compactor().await;

        // Two legacy v1 segments: one mixed-project, one single-project.
        let legacy = [
            Segment::new(vec![
                Span::new("a", "test-project"),
                Span::new("b", "other-project"),
            ]),
            Segment::new(vec![Span::new("c", "test-project")]),
        ];
        let mut expected_spans: Vec<Span> = Vec::new();
        for seg in &legacy {
            let key = seg.metadata.legacy_storage_key();
            let data = seg.serialize_v1().unwrap();
            storage.put(&key, Bytes::from(data.clone())).await.unwrap();
            manifest
                .commit_segment(SegmentEntry::for_segment(seg, key, &data))
                .await
                .unwrap();
            expected_spans.extend(seg.spans.iter().cloned());
        }
        // Plus two v2 segments.
        for _ in 0..2 {
            add_segment(&storage, &manifest, 3).await;
        }

        // Compact everything as one task regardless of grouping.
        let entries = manifest.current().await.segments().to_vec();
        let task = CompactionTask {
            estimated_size: entries.iter().map(|e| e.size_bytes).sum(),
            source_segments: entries,
            time_bucket: None,
        };
        let (new_entries, stats) = compactor.compact(task).await.unwrap();
        assert_eq!(stats.source_segments, 4);
        assert_eq!(stats.total_spans, 3 + 6);
        assert_eq!(new_entries.len(), 2, "one output segment per project");

        let current = manifest.current().await;
        assert_eq!(current.segments().len(), 2);
        let mut total = 0;
        for entry in current.segments() {
            assert!(entry.storage_key.ends_with(".vortex"));
            assert_eq!(entry.projects.len(), 1);
            let data = storage.get(&entry.storage_key).await.unwrap();
            assert_eq!(
                crate::segment::SegmentFormat::detect(&data),
                crate::segment::SegmentFormat::V2Vortex
            );
            let seg = Segment::deserialize(&data).unwrap();
            assert!(seg.spans.iter().all(|s| s.project == entry.projects[0]));
            total += seg.spans.len();
        }
        assert_eq!(total, 9);
        // Legacy objects were deleted.
        for seg in &legacy {
            assert!(!storage
                .exists(&seg.metadata.legacy_storage_key())
                .await
                .unwrap());
        }
    }
}
