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

    /// How long objects replaced by a journaled commit (old segment files,
    /// a deleted project's objects) stay in storage after the commit.
    ///
    /// A query reads the manifest once and opens its segments one after
    /// another, so a segment it planned with can be replaced while the
    /// query runs (by compaction here or on another server). With a grace
    /// period the replaced files stay readable until it passes, and the
    /// next maintenance run after that deletes them ([`recover_index_journal`]).
    /// Zero (the default) deletes at once, for tools working on a store
    /// no server reads.
    fn replaced_object_grace(&self) -> chrono::Duration {
        chrono::Duration::zero()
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
    /// Integrity data of the file and its manifest entry: `"v1"`, `"no
    /// checksum table"`, `"no footer checksum"` (table present, footer
    /// checksum not yet recorded in the manifest) or `"full"`.
    #[serde(default)]
    pub integrity: Option<String>,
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

    /// Healthy segments that `lmstore storage migrate` would still upgrade.
    pub fn needs_upgrade(&self) -> usize {
        self.checks
            .iter()
            .filter(|c| c.is_ok() && c.integrity.as_deref().is_some_and(|i| i != "full"))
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
        integrity: None,
    };
    // The footer region is checked first: it is what readers trust to find
    // everything else.
    if let Some(footer) = entry.and_then(|e| e.footer_checksum) {
        if footer.offset + footer.len != data.len() as u64 {
            check.error = Some(format!(
                "file is {} bytes, the footer checksum covers {}..{}",
                data.len(),
                footer.offset,
                footer.offset + footer.len
            ));
            return check;
        }
        if let Err(e) = footer.verify_within(0, data) {
            check.error = Some(e);
            return check;
        }
    }
    let file_integrity = match crate::segment::file_integrity(data) {
        Ok(i) => i,
        Err(e) => {
            check.error = Some(e.to_string());
            return check;
        }
    };
    check.integrity = Some(
        match (&file_integrity, entry.map(|e| e.footer_checksum)) {
            (crate::segment::FileIntegrity::V1, _) => "v1",
            (crate::segment::FileIntegrity::NoChecksumTable, _) => "no checksum table",
            (crate::segment::FileIntegrity::Checksummed(_), Some(None)) => "no footer checksum",
            (crate::segment::FileIntegrity::Checksummed(found), Some(Some(recorded)))
                if *found != recorded =>
            {
                check.error = Some(format!(
                    "footer region {}..{} differs from the manifest's {}..{}",
                    found.offset,
                    found.offset + found.len,
                    recorded.offset,
                    recorded.offset + recorded.len
                ));
                return check;
            }
            (crate::segment::FileIntegrity::Checksummed(_), None) => "checksummed",
            (crate::segment::FileIntegrity::Checksummed(_), _) => "full",
        }
        .to_string(),
    );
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
                integrity: None,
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
    /// Set once the commit is durable when deletion waits for a grace
    /// period ([`SegmentLifecycleHook::replaced_object_grace`]): the
    /// operation is committed and is finished from this time on.
    #[serde(default)]
    pub finish_after: Option<DateTime<Utc>>,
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
            finish_after: None,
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
    ///
    /// With a [grace period](SegmentLifecycleHook::replaced_object_grace)
    /// the journal record is kept, marked committed, and a later
    /// [`recover_index_journal`] finishes it once the period has passed;
    /// until then readers holding an older manifest still find every file.
    pub async fn committed(self) -> Result<()> {
        let grace = self.hook.replaced_object_grace();
        if grace <= chrono::Duration::zero() {
            return finish_committed(self.storage, self.hook, &self.journal).await;
        }
        let mut journal = self.journal;
        journal.finish_after = Some(Utc::now() + grace);
        let body = serde_json::to_vec(&journal).map_err(|e| Error::Serialization(e.to_string()))?;
        self.storage
            .put(&journal.key(), bytes::Bytes::from(body))
            .await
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
    /// Committed operations whose replaced objects were deleted now that
    /// their grace period has passed (normal operation, not a repair).
    #[serde(default)]
    pub finished_after_grace: Vec<String>,
    /// Committed operations still inside their grace period.
    #[serde(default)]
    pub awaiting_grace: Vec<String>,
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
        if let Some(finish_after) = journal.finish_after {
            // Committed; its replaced objects wait out the grace period.
            if now < finish_after {
                report.awaiting_grace.push(journal.id);
            } else {
                finish_committed(storage, hook, &journal).await?;
                report.finished_after_grace.push(journal.id);
            }
            continue;
        }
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
    /// Why it was rewritten: `"v1"` or `"no checksum table"`.
    #[serde(default)]
    pub reason: String,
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
    /// Checksummed v2 segments whose footer checksum (and attribute value
    /// statistics) were recorded in the manifest without a rewrite (to be
    /// recorded, in a dry run).
    #[serde(default)]
    pub footers_recorded: Vec<String>,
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

/// Which segments [`migrate_segments`] upgrades.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrateScope {
    /// Legacy v1 segments and every integrity upgrade below.
    #[default]
    All,
    /// Only integrity upgrades: rewrite v2 files without a checksum table,
    /// and record the footer checksum of checksummed files whose manifest
    /// entry lacks it.
    Checksums,
}

/// Rewrite every legacy v1 (`.seg`) segment in the manifest as v2, and
/// bring v2 segments up to the current integrity level (see
/// [`migrate_segments`]).
pub async fn migrate_legacy_segments(
    storage: Arc<dyn ObjectStorage>,
    manifest: &ManifestManager,
    dry_run: bool,
    hook: &dyn SegmentLifecycleHook,
) -> Result<MigrationReport> {
    migrate_segments(storage, manifest, MigrateScope::All, dry_run, None, hook).await
}

/// Upgrade segments to the current format and integrity level.
///
/// * Legacy v1 (`.seg`) segments (scope [`MigrateScope::All`]) are rewritten
///   as v2, one segment per project, keeping their tier.
/// * v2 files without a checksum table are rewritten under new ids (with
///   range checksums, a footer checksum and fresh statistics).
/// * v2 files with a table whose manifest entry has no footer checksum are
///   fully decoded and verified (range and content checksums); then their
///   footer checksum and statistics are recorded in the manifest. The file
///   is not rewritten.
///
/// Every rewrite decodes and verifies the source, encodes the new parts and
/// checks that a re-read matches, then atomically replaces the manifest
/// entry and finally deletes the old object. A failure leaves that segment
/// untouched. With `dry_run`, segments are decoded and verified but nothing
/// is written. `limit` caps the number of segments upgraded (compaction
/// uses it to spread the work over runs).
pub async fn migrate_segments(
    storage: Arc<dyn ObjectStorage>,
    manifest: &ManifestManager,
    scope: MigrateScope,
    dry_run: bool,
    limit: Option<usize>,
    hook: &dyn SegmentLifecycleHook,
) -> Result<MigrationReport> {
    let candidates: Vec<SegmentEntry> = {
        let current = manifest.current().await;
        current
            .segments()
            .iter()
            .filter(|e| {
                if e.is_legacy_format() {
                    scope == MigrateScope::All
                } else {
                    e.footer_checksum.is_none()
                }
            })
            .cloned()
            .collect()
    };

    let mut report = MigrationReport {
        dry_run,
        ..Default::default()
    };

    for entry in candidates {
        if limit.is_some_and(|l| report.migrated.len() + report.footers_recorded.len() >= l) {
            break;
        }
        let result = async {
            if entry.is_legacy_format() {
                return migrate_one(&storage, manifest, &entry, None, dry_run, hook)
                    .await
                    .map(|m| m.map(Upgrade::Rewritten));
            }
            let data = storage.get(&entry.storage_key).await?;
            let integrity = {
                let data = data.clone();
                tokio::task::spawn_blocking(move || crate::segment::file_integrity(&data))
                    .await
                    .map_err(|e| Error::Internal(format!("inspect task failed: {}", e)))??
            };
            match integrity {
                crate::segment::FileIntegrity::Checksummed(footer) => {
                    record_footer(manifest, &entry, data, footer, dry_run).await
                }
                crate::segment::FileIntegrity::NoChecksumTable
                | crate::segment::FileIntegrity::V1 => {
                    migrate_one(&storage, manifest, &entry, Some(data), dry_run, hook)
                        .await
                        .map(|m| m.map(Upgrade::Rewritten))
                }
            }
        }
        .await;
        match result {
            Ok(Some(Upgrade::Rewritten(migrated))) => report.migrated.push(migrated),
            Ok(Some(Upgrade::FooterRecorded)) => {
                report.footers_recorded.push(entry.storage_key.clone())
            }
            Ok(None) => report.skipped.push(entry.storage_key.clone()),
            Err(e) => report
                .failed
                .push((entry.storage_key.clone(), e.to_string())),
        }
    }
    Ok(report)
}

enum Upgrade {
    Rewritten(MigratedSegment),
    FooterRecorded,
}

/// Verify a checksummed file in full, then record its footer checksum and
/// statistics in its manifest entry (`None`: the entry changed meanwhile).
async fn record_footer(
    manifest: &ManifestManager,
    entry: &SegmentEntry,
    data: bytes::Bytes,
    footer: crate::integrity::FooterChecksum,
    dry_run: bool,
) -> Result<Option<Upgrade>> {
    if footer.offset + footer.len != entry.size_bytes as u64 {
        return Err(Error::SegmentCorrupted {
            segment_id: entry.id.to_string(),
            reason: format!(
                "file is {} bytes, the manifest records {}",
                footer.offset + footer.len,
                entry.size_bytes
            ),
        });
    }
    // Full decode: verifies every range checksum and the content checksum.
    let segment = tokio::task::spawn_blocking(move || Segment::deserialize(&data))
        .await
        .map_err(|e| Error::Internal(format!("decode task failed: {}", e)))??;
    if segment.metadata.id != entry.id || segment.spans.len() != entry.span_count {
        return Err(Error::SegmentCorrupted {
            segment_id: entry.id.to_string(),
            reason: format!(
                "file holds segment {} with {} spans",
                segment.metadata.id,
                segment.spans.len()
            ),
        });
    }
    if dry_run {
        return Ok(Some(Upgrade::FooterRecorded));
    }
    let stats = crate::manifest::EntryStats::from_spans(&segment.spans);
    let (id, key) = (entry.id, entry.storage_key.clone());
    let mut recorded = false;
    manifest
        .commit_edit(|m| {
            recorded = false;
            if let Some(e) = m
                .entries_mut()
                .iter_mut()
                .find(|e| e.id == id && e.storage_key == key && e.footer_checksum.is_none())
            {
                e.footer_checksum = Some(footer);
                e.stats = Some(stats.clone());
                recorded = true;
            }
        })
        .await?;
    Ok(recorded.then_some(Upgrade::FooterRecorded))
}

async fn migrate_one(
    storage: &Arc<dyn ObjectStorage>,
    manifest: &ManifestManager,
    entry: &SegmentEntry,
    data: Option<bytes::Bytes>,
    dry_run: bool,
    hook: &dyn SegmentLifecycleHook,
) -> Result<Option<MigratedSegment>> {
    let legacy = entry.is_legacy_format();
    let reason = if legacy { "v1" } else { "no checksum table" }.to_string();
    let data = match data {
        Some(d) => d,
        None => storage.get(&entry.storage_key).await?,
    };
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
            reason,
        }));
    }

    // Encode and self-check every part before touching storage.
    let mut parts = segment.split_by_project();
    if !legacy {
        // A v2 rewrite would otherwise reuse the id, and so the object key,
        // of the file it replaces: give every part a new one.
        parts = parts
            .into_iter()
            .map(|p| {
                if p.metadata.id == entry.id {
                    Segment::new(p.spans)
                } else {
                    p
                }
            })
            .collect();
    }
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
        let mut new_entry = SegmentEntry::for_segment(part, key, bytes);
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
        reason,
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
        let entry = SegmentEntry::for_segment(segment, key, &data);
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
                &v2_data,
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
    async fn test_migrate_checksums_upgrades_older_v2_files() {
        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let manifest = ManifestManager::new(storage.clone()).await.unwrap();
        let hook = RecordingHook::default();

        let legacy = Segment::new(spans("a", 4));
        let legacy_entry = put_legacy(&storage, &manifest, &legacy).await;

        // A v2 file from before range checksums.
        let bare = Segment::new(spans("b", 30));
        let bare_data = bare.serialize_without_checksums().unwrap();
        assert!(matches!(
            crate::segment::file_integrity(&bare_data).unwrap(),
            crate::segment::FileIntegrity::NoChecksumTable
        ));
        let bare_key = bare.metadata.storage_key();
        storage
            .put(&bare_key, bytes::Bytes::from(bare_data.clone()))
            .await
            .unwrap();
        manifest
            .commit_segment(SegmentEntry::for_segment(
                &bare,
                bare_key.clone(),
                &bare_data,
            ))
            .await
            .unwrap();

        // A checksummed file whose entry predates footer checksums.
        let older = Segment::new(spans("c", 12));
        let older_data = older.serialize().unwrap();
        let older_key = older.metadata.storage_key();
        storage
            .put(&older_key, bytes::Bytes::from(older_data.clone()))
            .await
            .unwrap();
        let mut older_entry = SegmentEntry::for_segment(&older, older_key.clone(), &older_data);
        let expected_footer = older_entry.footer_checksum.take();
        older_entry.stats = None;
        manifest.commit_segment(older_entry).await.unwrap();

        let before = verify_segments(&*storage, &manifest, None).await.unwrap();
        assert_eq!(before.failed(), 0, "{:?}", before.checks);
        assert_eq!(before.needs_upgrade(), 3);

        let dry = migrate_segments(
            storage.clone(),
            &manifest,
            MigrateScope::Checksums,
            true,
            None,
            &hook,
        )
        .await
        .unwrap();
        assert_eq!(dry.migrated.len(), 1);
        assert_eq!(dry.footers_recorded, vec![older_key.clone()]);
        assert_eq!(
            manifest
                .current()
                .await
                .find_segment(bare.metadata.id)
                .unwrap()
                .storage_key,
            bare_key
        );

        let report = migrate_segments(
            storage.clone(),
            &manifest,
            MigrateScope::Checksums,
            false,
            None,
            &hook,
        )
        .await
        .unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert_eq!(report.migrated.len(), 1);
        assert_eq!(report.migrated[0].reason, "no checksum table");
        assert_eq!(report.footers_recorded, vec![older_key.clone()]);

        let current = manifest.current().await;
        // The bare file was rewritten under a new id; the old object is gone.
        assert!(current.find_segment(bare.metadata.id).is_none());
        assert!(!storage.exists(&bare_key).await.unwrap());
        let rewritten = &report.migrated[0].new_entries[0];
        assert_ne!(rewritten.storage_key, bare_key);
        assert!(rewritten.footer_checksum.is_some());
        // The checksummed file kept its object; the entry gained the footer
        // checksum and statistics.
        let older_now = current.find_segment(older.metadata.id).unwrap();
        assert_eq!(older_now.footer_checksum, expected_footer);
        assert!(older_now.stats.is_some());
        // The checksums scope leaves v1 segments alone.
        assert!(current.find_segment(legacy_entry.id).is_some());
        assert_eq!(current.total_span_count(), 4 + 30 + 12);
        drop(current);

        let after = verify_segments(&*storage, &manifest, None).await.unwrap();
        assert_eq!(after.failed(), 0, "{:?}", after.checks);
        assert_eq!(after.needs_upgrade(), 1); // the v1 segment

        // The full migration then handles the v1 segment.
        let all = migrate_legacy_segments(storage.clone(), &manifest, false, &hook)
            .await
            .unwrap();
        assert_eq!(all.migrated.len(), 1);
        assert!(all.footers_recorded.is_empty());
        let done = verify_segments(&*storage, &manifest, None).await.unwrap();
        assert_eq!(done.needs_upgrade(), 0, "{:?}", done.checks);
    }

    #[tokio::test]
    async fn test_verify_checks_footer_against_manifest() {
        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let manifest = ManifestManager::new(storage.clone()).await.unwrap();
        let seg = Segment::new(spans("a", 40));
        let key = seg.metadata.storage_key();
        let data = seg.serialize().unwrap();
        let entry = SegmentEntry::for_segment(&seg, key.clone(), &data);
        manifest.commit_segment(entry.clone()).await.unwrap();
        // Corrupt the postscript region (near the end of the file).
        let mut bad = data.clone();
        let at = bad.len() - 20;
        bad[at] ^= 0x10;
        storage.put(&key, bytes::Bytes::from(bad)).await.unwrap();
        let report = verify_segments(&*storage, &manifest, None).await.unwrap();
        assert_eq!(report.failed(), 1);
        let error = report.checks[0].error.clone().unwrap();
        assert!(error.contains("footer checksum"), "{}", error);
    }

    #[tokio::test]
    async fn test_verify_detects_corruption_and_missing_objects() {
        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let manifest = ManifestManager::new(storage.clone()).await.unwrap();
        let seg = Segment::new(spans("a", 50));
        let key = seg.metadata.storage_key();
        let mut data = seg.serialize().unwrap();
        manifest
            .commit_segment(SegmentEntry::for_segment(&seg, key.clone(), &data))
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
