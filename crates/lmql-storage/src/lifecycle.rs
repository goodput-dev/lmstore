//! Segment maintenance: integrity verification and v1 to v2 migration.
//!
//! Both operate on a store through its manifest. Migration commits through
//! [`ManifestManager::commit_edit`], the same atomic path compaction uses, and
//! only deletes a legacy object after the manifest no longer references it.
//!
//! Index maintenance is delegated to a [`SegmentLifecycleHook`] so that this
//! crate does not depend on `lmql-index`; `lmql-index` implements the hook
//! for its trace and partition indexes.

use crate::backend::ObjectStorage;
use crate::blobs::archive_key;
use crate::manifest::{ManifestManager, SegmentEntry, StorageTier};
use crate::segment::{Segment, SegmentFormat, SegmentId};
use chrono::{DateTime, Utc};
use lmql_core::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;

/// Callbacks fired when segments disappear or appear outside the ingest path
/// (migration, retention, project deletion), so secondary indexes can follow.
pub trait SegmentLifecycleHook: Send + Sync {
    /// A segment was removed from the manifest (its id no longer exists).
    fn segment_removed(&self, _id: &SegmentId) -> Result<()> {
        Ok(())
    }

    /// A new segment was committed (e.g. a migrated part with a new id).
    fn segment_written(&self, _segment: &Segment) -> Result<()> {
        Ok(())
    }

    /// Make the changes so far durable and visible. Called at the end of
    /// each journaled operation, before its journal record is deleted.
    fn flush(&self) -> Result<()> {
        Ok(())
    }
}

/// A hook that does nothing.
pub struct NoopHook;

impl SegmentLifecycleHook for NoopHook {}

// ---------------------------------------------------------------------------
// Verification
// ---------------------------------------------------------------------------

/// Result of checking one segment.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SegmentCheck {
    pub storage_key: String,
    /// Detected on-disk format version (1 or 2), if the object was readable.
    pub format_version: Option<u32>,
    pub span_count: Option<usize>,
    /// `None` when the segment is healthy.
    pub error: Option<String>,
}

impl SegmentCheck {
    pub fn is_ok(&self) -> bool {
        self.error.is_none()
    }
}

/// Summary of [`verify_segments`].
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VerifyReport {
    pub checks: Vec<SegmentCheck>,
}

impl VerifyReport {
    pub fn checked(&self) -> usize {
        self.checks.len()
    }

    pub fn failed(&self) -> usize {
        self.checks.iter().filter(|c| !c.is_ok()).count()
    }

    pub fn count_format(&self, version: u32) -> usize {
        self.checks
            .iter()
            .filter(|c| c.format_version == Some(version))
            .count()
    }
}

/// Verify raw segment bytes (either format): structure, the semantic checksum
/// and, for v2, the content checksum over every field. When `entry` is given
/// the manifest's span count, checksum and projects must match the file.
pub fn verify_segment_bytes(
    storage_key: &str,
    data: &[u8],
    entry: Option<&SegmentEntry>,
) -> SegmentCheck {
    let format_version = SegmentFormat::detect(data).version();
    let mut check = SegmentCheck {
        storage_key: storage_key.to_string(),
        format_version: Some(format_version),
        span_count: None,
        error: None,
    };
    let segment = match Segment::deserialize(data) {
        Ok(segment) => segment,
        Err(e) => {
            check.error = Some(e.to_string());
            return check;
        }
    };
    check.span_count = Some(segment.spans.len());
    if segment.spans.len() != segment.metadata.span_count {
        check.error = Some(format!(
            "span count mismatch: metadata says {}, file holds {}",
            segment.metadata.span_count,
            segment.spans.len()
        ));
        return check;
    }
    if let Some(entry) = entry {
        let mut problems = Vec::new();
        if entry.id != segment.metadata.id {
            problems.push(format!(
                "segment id {} != manifest {}",
                segment.metadata.id, entry.id
            ));
        }
        if entry.span_count != segment.spans.len() {
            problems.push(format!(
                "span count {} != manifest {}",
                segment.spans.len(),
                entry.span_count
            ));
        }
        if entry.checksum != segment.metadata.checksum {
            problems.push("checksum differs from manifest".to_string());
        }
        let mut file_projects = segment.metadata.projects.clone();
        let mut manifest_projects = entry.projects.clone();
        file_projects.sort();
        manifest_projects.sort();
        if file_projects != manifest_projects {
            problems.push(format!(
                "projects {:?} != manifest {:?}",
                file_projects, manifest_projects
            ));
        }
        if !problems.is_empty() {
            check.error = Some(problems.join("; "));
        }
    }
    check
}

/// Verify every segment in the manifest whose storage key or id contains
/// `filter` (all segments when `None`).
pub async fn verify_segments(
    storage: &dyn ObjectStorage,
    manifest: &ManifestManager,
    filter: Option<&str>,
) -> Result<VerifyReport> {
    let entries: Vec<SegmentEntry> = {
        let current = manifest.current().await;
        current
            .segments()
            .iter()
            .filter(|e| match filter {
                None => true,
                Some(f) => e.storage_key.contains(f) || e.id.to_string().contains(f),
            })
            .cloned()
            .collect()
    };

    let mut report = VerifyReport::default();
    for entry in entries {
        let check = match storage.get(&entry.storage_key).await {
            Ok(data) => {
                // Decoding is CPU bound; keep it off the async workers.
                let key = entry.storage_key.clone();
                let entry_clone = entry.clone();
                tokio::task::spawn_blocking(move || {
                    verify_segment_bytes(&key, &data, Some(&entry_clone))
                })
                .await
                .map_err(|e| Error::Internal(format!("verify task failed: {}", e)))?
            }
            Err(e) => SegmentCheck {
                storage_key: entry.storage_key.clone(),
                format_version: None,
                span_count: None,
                error: Some(format!("cannot read object: {}", e)),
            },
        };
        report.checks.push(check);
    }
    Ok(report)
}

// ---------------------------------------------------------------------------
// Index journal: keep indexes consistent across a manifest commit
// ---------------------------------------------------------------------------

/// Storage prefix of index journal records.
pub const INDEX_JOURNAL_PREFIX: &str = "_journal/index/";

/// A segment a journaled operation adds.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JournalSegment {
    pub id: SegmentId,
    pub storage_key: String,
}

/// Durable record of an operation that replaces segments (compaction,
/// migration, project deletion, retention deletes).
///
/// Indexes and the manifest live in different stores, so one atomic commit
/// is impossible. The operation keeps this invariant instead: **the indexes
/// cover a superset of the manifest**. New segments are indexed before the
/// manifest commit, old segments are removed from the indexes after it, and
/// readers only consider segments that are in the manifest. A crash at any
/// point leaves at worst index entries (and objects) for segments that are
/// not in the manifest, which [`recover_index_journal`] removes:
///
/// - commit happened (every added segment is in the manifest under its new
///   key and no removed id is): finish it — drop the removed segments from the indexes and delete
///   `delete_after_commit`;
/// - commit did not happen: undo it — drop the added segments from the
///   indexes and delete their objects if the manifest does not reference them.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IndexJournal {
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub operation: String,
    pub added: Vec<JournalSegment>,
    pub removed: Vec<SegmentId>,
    /// Objects to delete once the commit is durable (replaced segment files).
    pub delete_after_commit: Vec<String>,
}

impl IndexJournal {
    fn key(&self) -> String {
        format!("{}{}.json", INDEX_JOURNAL_PREFIX, self.id)
    }

    /// Whether `manifest` reflects this operation's commit.
    pub fn is_committed(&self, manifest: &crate::manifest::Manifest) -> bool {
        self.added.iter().all(|a| {
            manifest
                .find_segment(a.id)
                .is_some_and(|e| e.storage_key == a.storage_key)
        }) && self
            .removed
            .iter()
            .all(|r| manifest.find_segment(*r).is_none())
    }
}

/// An operation in progress under an [`IndexJournal`]. Create it with
/// [`JournaledCommit::begin`] before writing anything, index the new
/// segments with [`JournaledCommit::index_added`] before the manifest
/// commit, then call [`JournaledCommit::committed`] or
/// [`JournaledCommit::aborted`].
pub struct JournaledCommit<'a> {
    storage: &'a dyn ObjectStorage,
    hook: &'a dyn SegmentLifecycleHook,
    journal: IndexJournal,
}

impl<'a> JournaledCommit<'a> {
    pub async fn begin(
        storage: &'a dyn ObjectStorage,
        hook: &'a dyn SegmentLifecycleHook,
        operation: &str,
        added: Vec<JournalSegment>,
        removed: Vec<SegmentId>,
        delete_after_commit: Vec<String>,
    ) -> Result<JournaledCommit<'a>> {
        let journal = IndexJournal {
            id: uuid::Uuid::new_v4().to_string(),
            created_at: Utc::now(),
            operation: operation.to_string(),
            added,
            removed,
            delete_after_commit,
        };
        let body = serde_json::to_vec(&journal).map_err(|e| Error::Serialization(e.to_string()))?;
        storage
            .put(&journal.key(), bytes::Bytes::from(body))
            .await?;
        Ok(Self {
            storage,
            hook,
            journal,
        })
    }

    /// Index the new segments (before the manifest commit).
    pub fn index_added<'s>(&self, segments: impl IntoIterator<Item = &'s Segment>) -> Result<()> {
        for segment in segments {
            self.hook.segment_written(segment)?;
        }
        Ok(())
    }

    /// The manifest commit succeeded: drop the replaced segments from the
    /// indexes, delete their objects and the journal record.
    pub async fn committed(self) -> Result<()> {
        finish_committed(self.storage, self.hook, &self.journal).await
    }

    /// The operation failed before the manifest commit: undo the index
    /// additions, delete the objects it wrote and the journal record.
    pub async fn aborted(self) -> Result<()> {
        undo_uncommitted(self.storage, self.hook, &self.journal, None).await
    }
}

async fn delete_quietly(storage: &dyn ObjectStorage, key: &str) -> Result<()> {
    if storage.exists(key).await? {
        storage.delete(key).await?;
    }
    Ok(())
}

async fn finish_committed(
    storage: &dyn ObjectStorage,
    hook: &dyn SegmentLifecycleHook,
    journal: &IndexJournal,
) -> Result<()> {
    let added: HashSet<SegmentId> = journal.added.iter().map(|a| a.id).collect();
    for id in &journal.removed {
        // A replaced segment that keeps its id (e.g. a migrated
        // single-project segment) still has valid index entries.
        if !added.contains(id) {
            hook.segment_removed(id)?;
        }
    }
    let added_keys: HashSet<&str> = journal
        .added
        .iter()
        .map(|a| a.storage_key.as_str())
        .collect();
    for key in &journal.delete_after_commit {
        if !added_keys.contains(key.as_str()) {
            delete_quietly(storage, key).await?;
        }
    }
    hook.flush()?;
    storage.delete(&journal.key()).await
}

async fn undo_uncommitted(
    storage: &dyn ObjectStorage,
    hook: &dyn SegmentLifecycleHook,
    journal: &IndexJournal,
    manifest: Option<&crate::manifest::Manifest>,
) -> Result<()> {
    let removed: HashSet<SegmentId> = journal.removed.iter().copied().collect();
    for added in &journal.added {
        // Index entries of an id the operation kept (or that the manifest
        // still references) describe a live segment: leave them.
        let id_live = removed.contains(&added.id)
            || manifest.is_some_and(|m| m.find_segment(added.id).is_some());
        if !id_live {
            hook.segment_removed(&added.id)?;
        }
        let key_live = manifest.is_some_and(|m| {
            m.segments()
                .iter()
                .any(|e| e.storage_key == added.storage_key)
        });
        if !key_live {
            delete_quietly(storage, &added.storage_key).await?;
        }
    }
    hook.flush()?;
    storage.delete(&journal.key()).await
}

/// What [`recover_index_journal`] did.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct JournalRecoveryReport {
    /// Journals whose commit had happened (finished).
    pub completed: Vec<String>,
    /// Journals whose commit had not happened (rolled back).
    pub rolled_back: Vec<String>,
    /// Journals younger than `min_age` (left alone: may be in flight).
    pub in_flight: Vec<String>,
}

/// Repair indexes and storage after a crash during a journaled operation.
///
/// Journals younger than `min_age` are skipped because another process may
/// still be running that operation; pass zero when no writer is running
/// (e.g. from the CLI with the server stopped).
pub async fn recover_index_journal(
    storage: &dyn ObjectStorage,
    manifest: &ManifestManager,
    hook: &dyn SegmentLifecycleHook,
    min_age: chrono::Duration,
) -> Result<JournalRecoveryReport> {
    let mut report = JournalRecoveryReport::default();
    let now = Utc::now();
    // Judge journals against the newest manifest, not a cached one.
    manifest.reload().await?;
    let mut keys = storage.list(INDEX_JOURNAL_PREFIX).await?;
    keys.sort();
    for key in keys {
        let data = storage.get(&key).await?;
        let journal: IndexJournal = match serde_json::from_slice(&data) {
            Ok(j) => j,
            Err(e) => {
                tracing::warn!(key = %key, error = %e, "unreadable index journal, removing");
                storage.delete(&key).await?;
                continue;
            }
        };
        if now - journal.created_at < min_age {
            report.in_flight.push(journal.id);
            continue;
        }
        let current = manifest.current().await;
        if journal.is_committed(&current) {
            finish_committed(storage, hook, &journal).await?;
            report.completed.push(journal.id);
        } else {
            undo_uncommitted(storage, hook, &journal, Some(&current)).await?;
            report.rolled_back.push(journal.id);
        }
    }
    Ok(report)
}

// ---------------------------------------------------------------------------
// Migration
// ---------------------------------------------------------------------------

/// One legacy segment rewritten (or, in a dry run, to be rewritten) as v2.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MigratedSegment {
    pub old_id: SegmentId,
    pub old_key: String,
    pub old_size: usize,
    /// New entries (one per project). Empty in a dry run.
    pub new_entries: Vec<SegmentEntry>,
    /// Projects in the legacy segment (one v2 segment is written per project).
    pub projects: Vec<String>,
}

/// Summary of [`migrate_legacy_segments`].
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MigrationReport {
    pub dry_run: bool,
    pub migrated: Vec<MigratedSegment>,
    /// Legacy segments that could not be migrated (left untouched).
    pub failed: Vec<(String, String)>,
    /// Legacy segments removed from the manifest concurrently (skipped).
    pub skipped: Vec<String>,
}

impl MigrationReport {
    pub fn bytes_before(&self) -> usize {
        self.migrated.iter().map(|m| m.old_size).sum()
    }

    pub fn bytes_after(&self) -> usize {
        self.migrated
            .iter()
            .flat_map(|m| m.new_entries.iter())
            .map(|e| e.size_bytes)
            .sum()
    }
}

/// Rewrite every legacy v1 (`.seg`) segment in the manifest as v2, one
/// segment per project, keeping its tier.
///
/// For each legacy segment: decode and verify it, write the v2 parts, decode
/// the written bytes again and check that the semantic checksum is
/// unchanged, then atomically replace the manifest entry and finally delete
/// the legacy object. A failure leaves that segment untouched. With
/// `dry_run`, segments are decoded and verified but nothing is written.
pub async fn migrate_legacy_segments(
    storage: Arc<dyn ObjectStorage>,
    manifest: &ManifestManager,
    dry_run: bool,
    hook: &dyn SegmentLifecycleHook,
) -> Result<MigrationReport> {
    let legacy: Vec<SegmentEntry> = {
        let current = manifest.current().await;
        current
            .segments()
            .iter()
            .filter(|e| e.is_legacy_format())
            .cloned()
            .collect()
    };

    let mut report = MigrationReport {
        dry_run,
        ..Default::default()
    };

    for entry in legacy {
        match migrate_one(&storage, manifest, &entry, dry_run, hook).await {
            Ok(Some(migrated)) => report.migrated.push(migrated),
            Ok(None) => report.skipped.push(entry.storage_key.clone()),
            Err(e) => report
                .failed
                .push((entry.storage_key.clone(), e.to_string())),
        }
    }
    Ok(report)
}

async fn migrate_one(
    storage: &Arc<dyn ObjectStorage>,
    manifest: &ManifestManager,
    entry: &SegmentEntry,
    dry_run: bool,
    hook: &dyn SegmentLifecycleHook,
) -> Result<Option<MigratedSegment>> {
    let data = storage.get(&entry.storage_key).await?;
    let old_size = data.len();
    let segment = tokio::task::spawn_blocking(move || Segment::deserialize(&data))
        .await
        .map_err(|e| Error::Internal(format!("decode task failed: {}", e)))??;
    if segment.metadata.id != entry.id {
        return Err(Error::SegmentCorrupted {
            segment_id: entry.id.to_string(),
            reason: format!("file holds segment {}", segment.metadata.id),
        });
    }

    let mut projects = segment.metadata.projects.clone();
    projects.sort();
    if dry_run {
        return Ok(Some(MigratedSegment {
            old_id: entry.id,
            old_key: entry.storage_key.clone(),
            old_size,
            new_entries: Vec::new(),
            projects,
        }));
    }

    // Encode and self-check every part before touching storage.
    let parts = segment.split_by_project();
    let encoded = tokio::task::spawn_blocking(move || -> Result<Vec<(Segment, Vec<u8>)>> {
        parts
            .into_iter()
            .map(|part| {
                let bytes = part.serialize()?;
                let reread = Segment::deserialize(&bytes)?;
                if reread.metadata.checksum != part.metadata.checksum
                    || reread.spans.len() != part.spans.len()
                {
                    return Err(Error::SegmentCorrupted {
                        segment_id: part.metadata.id.to_string(),
                        reason: "v2 re-read does not match the legacy segment".into(),
                    });
                }
                Ok((part, bytes))
            })
            .collect()
    })
    .await
    .map_err(|e| Error::Internal(format!("encode task failed: {}", e)))??;

    let mut new_entries = Vec::with_capacity(encoded.len());
    for (part, bytes) in &encoded {
        let hot_key = part.metadata.storage_key();
        let key = match entry.tier {
            StorageTier::Hot => hot_key,
            StorageTier::Archive => archive_key(&hot_key),
        };
        let mut new_entry = SegmentEntry::for_segment(part, key, bytes.len());
        new_entry.tier = entry.tier;
        new_entries.push(new_entry);
    }

    let old_id = entry.id;
    let journal = JournaledCommit::begin(
        storage.as_ref(),
        hook,
        "migrate",
        new_entries
            .iter()
            .map(|e| JournalSegment {
                id: e.id,
                storage_key: e.storage_key.clone(),
            })
            .collect(),
        vec![old_id],
        vec![entry.storage_key.clone()],
    )
    .await?;

    let write = async {
        for ((_, bytes), new_entry) in encoded.iter().zip(&new_entries) {
            storage
                .put(&new_entry.storage_key, bytes::Bytes::from(bytes.clone()))
                .await?;
        }
        // Every part is (re)indexed, which also marks a migrated segment
        // that keeps its id as fully covered by the trace index.
        journal.index_added(encoded.iter().map(|(part, _)| part))
    };
    if let Err(e) = write.await {
        journal.aborted().await?;
        return Err(e);
    }

    // Swap the entries atomically, unless the legacy segment vanished
    // meanwhile (e.g. compacted by another process).
    let mut replaced = false;
    let commit_entries = new_entries.clone();
    let commit = manifest
        .commit_edit(|m| {
            replaced = false;
            let entries = m.entries_mut();
            if let Some(pos) = entries.iter().position(|e| e.id == old_id) {
                entries.remove(pos);
                entries.extend(commit_entries.iter().cloned());
                replaced = true;
            }
        })
        .await;
    if commit.is_err() || !replaced {
        journal.aborted().await?;
        commit?;
        return Ok(None);
    }

    // Drops the legacy segment from the indexes (unless the id is kept) and
    // deletes the legacy object, which the manifest no longer references.
    journal.committed().await?;

    Ok(Some(MigratedSegment {
        old_id,
        old_key: entry.storage_key.clone(),
        old_size,
        new_entries,
        projects,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::MemoryBackend;
    use chrono::{Duration, Utc};
    use lmql_core::Span;
    use std::sync::Mutex;

    #[derive(Default)]
    struct RecordingHook {
        removed: Mutex<Vec<SegmentId>>,
        written: Mutex<Vec<SegmentId>>,
    }

    impl SegmentLifecycleHook for RecordingHook {
        fn segment_removed(&self, id: &SegmentId) -> Result<()> {
            self.removed.lock().unwrap().push(*id);
            Ok(())
        }
        fn segment_written(&self, segment: &Segment) -> Result<()> {
            self.written.lock().unwrap().push(segment.metadata.id);
            Ok(())
        }
    }

    fn spans(project: &str, n: usize) -> Vec<Span> {
        let now = Utc::now();
        (0..n)
            .map(|i| {
                Span::new(format!("op{}", i), project)
                    .with_start_time(now - Duration::seconds(i as i64))
                    .with_end_time(now)
            })
            .collect()
    }

    async fn put_legacy(
        storage: &Arc<dyn ObjectStorage>,
        manifest: &ManifestManager,
        segment: &Segment,
    ) -> SegmentEntry {
        let key = segment.metadata.legacy_storage_key();
        let data = segment.serialize_v1().unwrap();
        storage
            .put(&key, bytes::Bytes::from(data.clone()))
            .await
            .unwrap();
        let entry = SegmentEntry::for_segment(segment, key, data.len());
        manifest.commit_segment(entry.clone()).await.unwrap();
        entry
    }

    #[tokio::test]
    async fn test_verify_and_migrate_legacy_segments() {
        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let manifest = ManifestManager::new(storage.clone()).await.unwrap();

        let single = Segment::new(spans("a", 20));
        let mut mixed_spans = spans("b", 10);
        mixed_spans.extend(spans("c", 5));
        let mixed = Segment::new(mixed_spans);
        let single_entry = put_legacy(&storage, &manifest, &single).await;
        let mixed_entry = put_legacy(&storage, &manifest, &mixed).await;

        // A v2 segment is left alone by migration.
        let v2 = Segment::new(spans("a", 3));
        let v2_data = v2.serialize().unwrap();
        storage
            .put(
                &v2.metadata.storage_key(),
                bytes::Bytes::from(v2_data.clone()),
            )
            .await
            .unwrap();
        manifest
            .commit_segment(SegmentEntry::for_segment(
                &v2,
                v2.metadata.storage_key(),
                v2_data.len(),
            ))
            .await
            .unwrap();

        let report = verify_segments(&*storage, &manifest, None).await.unwrap();
        assert_eq!(report.checked(), 3);
        assert_eq!(report.failed(), 0, "{:?}", report.checks);
        assert_eq!(report.count_format(1), 2);
        assert_eq!(report.count_format(2), 1);

        // Dry run changes nothing.
        let hook = RecordingHook::default();
        let dry = migrate_legacy_segments(storage.clone(), &manifest, true, &hook)
            .await
            .unwrap();
        assert_eq!(dry.migrated.len(), 2);
        assert!(storage.exists(&single_entry.storage_key).await.unwrap());
        assert_eq!(manifest.current().await.segment_count(), 3);

        let report = migrate_legacy_segments(storage.clone(), &manifest, false, &hook)
            .await
            .unwrap();
        assert_eq!(report.migrated.len(), 2);
        assert!(report.failed.is_empty());

        let current = manifest.current().await;
        // a (single, same id), b and c (split from mixed), and the v2 segment.
        assert_eq!(current.segment_count(), 4);
        assert!(current.segments().iter().all(|e| !e.is_legacy_format()));
        assert!(current.segments().iter().all(|e| e.projects.len() == 1));
        assert!(current.find_segment(single_entry.id).is_some());
        assert!(current.find_segment(mixed_entry.id).is_none());
        assert_eq!(current.total_span_count(), 20 + 15 + 3);
        drop(current);

        assert!(!storage.exists(&single_entry.storage_key).await.unwrap());
        assert!(!storage.exists(&mixed_entry.storage_key).await.unwrap());

        // Only the split segment changes ids, so only it is removed from the
        // indexes. Every written part is (re)indexed: the two split parts and
        // the single-project segment that keeps its id (which marks it as
        // fully covered by the trace index).
        assert_eq!(*hook.removed.lock().unwrap(), vec![mixed_entry.id]);
        assert_eq!(hook.written.lock().unwrap().len(), 3);
        assert!(hook.written.lock().unwrap().contains(&single_entry.id));
        assert!(storage.list(INDEX_JOURNAL_PREFIX).await.unwrap().is_empty());

        let report = verify_segments(&*storage, &manifest, None).await.unwrap();
        assert_eq!(report.failed(), 0, "{:?}", report.checks);
        assert_eq!(report.count_format(2), 4);

        // Nothing left to migrate.
        let again = migrate_legacy_segments(storage.clone(), &manifest, false, &hook)
            .await
            .unwrap();
        assert!(again.migrated.is_empty());
    }

    #[tokio::test]
    async fn test_verify_detects_corruption_and_missing_objects() {
        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let manifest = ManifestManager::new(storage.clone()).await.unwrap();
        let seg = Segment::new(spans("a", 50));
        let key = seg.metadata.storage_key();
        let mut data = seg.serialize().unwrap();
        manifest
            .commit_segment(SegmentEntry::for_segment(&seg, key.clone(), data.len()))
            .await
            .unwrap();

        let report = verify_segments(&*storage, &manifest, None).await.unwrap();
        assert_eq!(report.failed(), 1);
        assert!(report.checks[0]
            .error
            .as_ref()
            .unwrap()
            .contains("cannot read"));

        // Truncation always breaks the Vortex postscript.
        data.truncate(data.len() - 16);
        storage.put(&key, bytes::Bytes::from(data)).await.unwrap();
        let report = verify_segments(&*storage, &manifest, Some(&seg.metadata.id.to_string()))
            .await
            .unwrap();
        assert_eq!(report.checked(), 1);
        assert_eq!(report.failed(), 1);
    }
}
