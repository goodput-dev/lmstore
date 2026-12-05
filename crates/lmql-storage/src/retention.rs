//! Retention (hot -> archive -> delete) and project deletion.
//!
//! Every v2 segment holds exactly one project, so both operations are object
//! moves and deletes plus one atomic manifest edit; no segment is rewritten.
//! Legacy segments that mix projects are handled conservatively: retention
//! acts on them only when every project's policy agrees, and project deletion
//! rewrites them without the deleted project.
//!
//! Ordering keeps readers safe: objects are copied before the manifest points
//! at them, and old objects are deleted only after the manifest stopped
//! pointing at them.

use crate::backend::ObjectStorage;
use crate::blobs::{archive_key, project_blob_prefix, ARCHIVE_PREFIX};
use crate::columnar::col;
use crate::lifecycle::SegmentLifecycleHook;
use crate::lifecycle::{JournalSegment, JournaledCommit};
use crate::manifest::{ManifestManager, SegmentEntry, StorageTier};
use crate::segment::{project_segment_prefix, Segment, SegmentId};
use crate::segment_reader::{ScanFilter, SegmentReader, SegmentSource};
use arrow::array::{Array, AsArray};
use chrono::{DateTime, Utc};
use futures::StreamExt;
use lmql_core::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// Retention for one project. Ages are measured from a segment's newest span
/// (`max_timestamp`). `None` means "never".
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionPolicy {
    /// Days a segment stays in the hot tier before it moves to the archive.
    #[serde(default)]
    pub hot_days: Option<u32>,
    /// Days a segment stays in the archive tier before it is deleted
    /// (used when `delete_after_days` is not set).
    #[serde(default)]
    pub archive_days: Option<u32>,
    /// Total age after which a segment is deleted, whatever its tier.
    #[serde(default)]
    pub delete_after_days: Option<u32>,
}

impl RetentionPolicy {
    /// Age (days) after which a hot segment is archived.
    pub fn archive_after(&self) -> Option<u32> {
        self.hot_days
    }

    /// Age (days) after which a segment is deleted.
    pub fn delete_after(&self) -> Option<u32> {
        self.delete_after_days
            .or(match (self.hot_days, self.archive_days) {
                (Some(hot), Some(archive)) => Some(hot.saturating_add(archive)),
                _ => None,
            })
    }
}

/// Default policy plus per-project overrides.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RetentionConfig {
    #[serde(default)]
    pub default: RetentionPolicy,
    #[serde(default)]
    pub overrides: HashMap<String, RetentionPolicy>,
    /// Storage class for archived objects (e.g. `GLACIER_IR`, `STANDARD_IA`).
    /// Ignored by backends without storage classes.
    #[serde(default)]
    pub archive_storage_class: Option<String>,
    /// Orphan blob GC grace period in hours (default 24). Unreferenced blobs
    /// younger than this are kept: their spans may not be flushed yet.
    #[serde(default)]
    pub blob_gc_grace_hours: Option<u64>,
}

impl RetentionConfig {
    pub fn policy_for(&self, project: &str) -> &RetentionPolicy {
        self.overrides.get(project).unwrap_or(&self.default)
    }

    /// The age thresholds for a segment. For a (legacy) multi-project segment
    /// the most conservative policy wins: it is archived or deleted only when
    /// every project's policy says so, at the largest age.
    fn thresholds(&self, projects: &[String]) -> (Option<u32>, Option<u32>) {
        if projects.is_empty() {
            let p = &self.default;
            return (p.archive_after(), p.delete_after());
        }
        let combine = |f: &dyn Fn(&RetentionPolicy) -> Option<u32>| {
            projects
                .iter()
                .map(|p| f(self.policy_for(p)))
                .try_fold(0u32, |acc, d| d.map(|d| acc.max(d)))
        };
        (
            combine(&|p| p.archive_after()),
            combine(&|p| p.delete_after()),
        )
    }
}

/// What retention did (or would do) to one object.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RetentionAction {
    ArchiveSegment,
    DeleteSegment,
    ArchiveBlob,
    DeleteBlob,
}

/// One audit record.
#[derive(Clone, Debug, Serialize)]
pub struct RetentionAuditEntry {
    pub action: RetentionAction,
    pub segment_id: Option<String>,
    pub projects: Vec<String>,
    pub key: String,
    /// Destination key for moves.
    pub dest_key: Option<String>,
    pub reason: String,
}

/// Result of [`apply_retention`].
#[derive(Clone, Debug, Default, Serialize)]
pub struct RetentionReport {
    pub dry_run: bool,
    pub now: Option<DateTime<Utc>>,
    pub entries: Vec<RetentionAuditEntry>,
}

impl RetentionReport {
    pub fn count(&self, action: RetentionAction) -> usize {
        self.entries.iter().filter(|e| e.action == action).count()
    }
}

/// Collect the blob keys referenced by a segment's media column.
pub async fn segment_blob_keys(
    storage: Arc<dyn ObjectStorage>,
    entry: &SegmentEntry,
) -> Result<HashSet<String>> {
    let source = SegmentSource::for_entry(storage, entry);
    let mut stream =
        SegmentReader::scan(source, Some(&[col::MEDIA][..]), &ScanFilter::all()).await?;
    let mut keys = HashSet::new();
    while let Some(batch) = stream.next().await {
        let batch = batch?;
        let Some(media) = batch.column_by_name(col::MEDIA) else {
            continue;
        };
        let list = media.as_list::<i32>();
        let items = list.values().as_struct();
        let Some(blob_keys) = items.column_by_name("blob_key") else {
            continue;
        };
        let blob_keys = blob_keys.as_string::<i32>();
        for i in 0..blob_keys.len() {
            if blob_keys.is_valid(i) {
                keys.insert(blob_keys.value(i).to_string());
            }
        }
    }
    Ok(keys)
}

fn age_days(entry: &SegmentEntry, now: DateTime<Utc>) -> i64 {
    (now - entry.max_timestamp).num_days()
}

/// Apply retention at time `now`.
///
/// 1. Hot segments older than the archive age are copied to `archive/<key>`
///    (with the configured storage class) and marked `tier = archive`.
/// 2. Segments older than the delete age are removed (any tier).
/// 3. Blobs referenced by the affected segments follow them: a blob no longer
///    referenced by any remaining segment of its project is deleted, and one
///    referenced only by archived segments is moved to the archive prefix.
///    Blobs no live segment references are then collected by [`gc_blobs`]
///    once older than the grace period (`blob_gc_grace_hours`, default 24h),
///    which protects blobs of spans that are not flushed yet.
///
/// All manifest changes are one atomic commit. With `dry_run`, the report
/// lists the actions and nothing is changed.
pub async fn apply_retention(
    storage: Arc<dyn ObjectStorage>,
    manifest: &ManifestManager,
    config: &RetentionConfig,
    now: DateTime<Utc>,
    dry_run: bool,
    hook: &dyn SegmentLifecycleHook,
) -> Result<RetentionReport> {
    let entries: Vec<SegmentEntry> = manifest.current().await.segments().to_vec();
    let mut report = RetentionReport {
        dry_run,
        now: Some(now),
        entries: Vec::new(),
    };

    let mut to_archive: Vec<(SegmentEntry, String)> = Vec::new();
    let mut to_delete: Vec<SegmentEntry> = Vec::new();
    for entry in &entries {
        let age = age_days(entry, now);
        let (archive_after, delete_after) = config.thresholds(&entry.projects);
        if let Some(days) = delete_after {
            if age >= days as i64 {
                report.entries.push(RetentionAuditEntry {
                    action: RetentionAction::DeleteSegment,
                    segment_id: Some(entry.id.to_string()),
                    projects: entry.projects.clone(),
                    key: entry.storage_key.clone(),
                    dest_key: None,
                    reason: format!("age {}d >= delete after {}d", age, days),
                });
                to_delete.push(entry.clone());
                continue;
            }
        }
        if entry.tier == StorageTier::Hot {
            if let Some(days) = archive_after {
                if age >= days as i64 {
                    let dest = archive_key(&entry.storage_key);
                    report.entries.push(RetentionAuditEntry {
                        action: RetentionAction::ArchiveSegment,
                        segment_id: Some(entry.id.to_string()),
                        projects: entry.projects.clone(),
                        key: entry.storage_key.clone(),
                        dest_key: Some(dest.clone()),
                        reason: format!("age {}d >= hot {}d", age, days),
                    });
                    to_archive.push((entry.clone(), dest));
                }
            }
        }
    }

    // Blobs referenced by the segments being moved or deleted are the only
    // candidates. Read their references before the segments move.
    let affected: Vec<&SegmentEntry> = to_archive
        .iter()
        .map(|(e, _)| e)
        .chain(to_delete.iter())
        .collect();
    let mut candidate_blobs: HashMap<String, BTreeSet<String>> = HashMap::new();
    for entry in &affected {
        let keys = segment_blob_keys(storage.clone(), entry).await?;
        for project in &entry.projects {
            let prefix = project_blob_prefix(project);
            candidate_blobs
                .entry(project.clone())
                .or_default()
                .extend(keys.iter().filter(|k| k.starts_with(&prefix)).cloned());
        }
    }

    // Remaining references per project, by tier, after this run.
    let removed: HashSet<SegmentId> = to_delete.iter().map(|e| e.id).collect();
    let archived: HashSet<SegmentId> = to_archive.iter().map(|(e, _)| e.id).collect();
    let mut hot_refs: HashSet<String> = HashSet::new();
    let mut any_refs: HashSet<String> = HashSet::new();
    for entry in &entries {
        if removed.contains(&entry.id)
            || !entry
                .projects
                .iter()
                .any(|p| candidate_blobs.get(p).is_some_and(|c| !c.is_empty()))
        {
            continue;
        }
        let keys = segment_blob_keys(storage.clone(), entry).await?;
        let hot = entry.tier == StorageTier::Hot && !archived.contains(&entry.id);
        if hot {
            hot_refs.extend(keys.iter().cloned());
        }
        any_refs.extend(keys);
    }

    let mut blob_moves: Vec<(String, String)> = Vec::new();
    let mut blob_deletes: Vec<String> = Vec::new();
    for (project, keys) in &candidate_blobs {
        for key in keys {
            if !any_refs.contains(key) {
                report.entries.push(RetentionAuditEntry {
                    action: RetentionAction::DeleteBlob,
                    segment_id: None,
                    projects: vec![project.clone()],
                    key: key.clone(),
                    dest_key: None,
                    reason: "no remaining segment references it".into(),
                });
                blob_deletes.push(key.clone());
            } else if !hot_refs.contains(key) {
                let dest = archive_key(key);
                report.entries.push(RetentionAuditEntry {
                    action: RetentionAction::ArchiveBlob,
                    segment_id: None,
                    projects: vec![project.clone()],
                    key: key.clone(),
                    dest_key: Some(dest.clone()),
                    reason: "referenced only by archived segments".into(),
                });
                blob_moves.push((key.clone(), dest));
            }
        }
    }

    if dry_run || report.entries.is_empty() {
        return with_blob_gc(storage, manifest, config, now, dry_run, report).await;
    }

    let class = config.archive_storage_class.as_deref();

    // The segment part runs under an index journal: archived copies are the
    // "added" objects (same ids, new keys), deleted segments are removed
    // from the indexes after the commit. See `JournaledCommit`.
    let journal = JournaledCommit::begin(
        storage.as_ref(),
        hook,
        "retention",
        to_archive
            .iter()
            .map(|(e, dest)| JournalSegment {
                id: e.id,
                storage_key: dest.clone(),
            })
            .collect(),
        to_delete.iter().map(|e| e.id).collect(),
        to_archive
            .iter()
            .map(|(e, _)| e.storage_key.clone())
            .chain(to_delete.iter().map(|e| e.storage_key.clone()))
            .collect(),
    )
    .await?;

    // 1. Copy segments and blobs to the archive (readers still use hot keys).
    let copy = async {
        for (entry, dest) in &to_archive {
            storage
                .copy_with_class(&entry.storage_key, dest, class)
                .await?;
        }
        for (src, dest) in &blob_moves {
            if storage.exists(src).await? {
                storage.copy_with_class(src, dest, class).await?;
            }
        }
        Ok::<_, Error>(())
    };
    if let Err(e) = copy.await {
        journal.aborted().await?;
        return Err(e);
    }

    // 2. One atomic manifest edit.
    let moves: HashMap<SegmentId, String> =
        to_archive.iter().map(|(e, d)| (e.id, d.clone())).collect();
    let commit = manifest
        .commit_edit(|m| {
            let entries = m.entries_mut();
            entries.retain(|e| !removed.contains(&e.id));
            for e in entries.iter_mut() {
                if let Some(dest) = moves.get(&e.id) {
                    e.storage_key = dest.clone();
                    e.tier = StorageTier::Archive;
                }
            }
        })
        .await;
    if let Err(e) = commit {
        journal.aborted().await?;
        return Err(e);
    }

    // 3. Delete what the manifest no longer references (segment objects and
    //    index entries through the journal, then blobs).
    journal.committed().await?;
    for (src, _) in &blob_moves {
        delete_if_exists(&*storage, src).await?;
    }
    for key in &blob_deletes {
        delete_if_exists(&*storage, key).await?;
        delete_if_exists(&*storage, &archive_key(key)).await?;
    }

    with_blob_gc(storage, manifest, config, now, dry_run, report).await
}

/// Finish a retention run with orphan blob GC ([`gc_blobs`]), adding its
/// deletions to the audit list.
async fn with_blob_gc(
    storage: Arc<dyn ObjectStorage>,
    manifest: &ManifestManager,
    config: &RetentionConfig,
    now: DateTime<Utc>,
    dry_run: bool,
    mut report: RetentionReport,
) -> Result<RetentionReport> {
    let gc = gc_blobs(
        storage,
        manifest,
        &BlobGcOptions {
            grace: config.blob_gc_grace(),
            project: None,
            dry_run,
            now,
        },
    )
    .await?;
    for entry in gc.entries {
        if !report
            .entries
            .iter()
            .any(|e| e.action == entry.action && e.key == entry.key)
        {
            report.entries.push(entry);
        }
    }
    Ok(report)
}

async fn delete_if_exists(storage: &dyn ObjectStorage, key: &str) -> Result<()> {
    if storage.exists(key).await? {
        storage.delete(key).await?;
    }
    Ok(())
}

/// A rewritten segment part: the segment, its manifest entry and its bytes.
type EncodedPart = (Segment, SegmentEntry, Vec<u8>);

/// Result of [`delete_project`].
#[derive(Clone, Debug, Default, Serialize)]
pub struct ProjectDeletionReport {
    pub project: String,
    pub dry_run: bool,
    /// Segments removed from the manifest (ids).
    pub segments_removed: Vec<String>,
    /// Legacy multi-project segments rewritten without the project.
    pub segments_rewritten: Vec<String>,
    /// Objects deleted (segments, blobs, orphans under the project prefixes).
    pub objects_deleted: Vec<String>,
}

/// Remove every trace of `project`: its segments (hot and archived), its
/// manifest entries, its blobs, and (through `hook`) its index entries.
///
/// Legacy segments that also hold other projects are rewritten as v2 without
/// the deleted project. Objects left under the project's segment or blob
/// prefixes (e.g. orphans from an interrupted write) are deleted as well.
pub async fn delete_project(
    storage: Arc<dyn ObjectStorage>,
    manifest: &ManifestManager,
    project: &str,
    dry_run: bool,
    hook: &dyn SegmentLifecycleHook,
) -> Result<ProjectDeletionReport> {
    let entries: Vec<SegmentEntry> = manifest
        .current()
        .await
        .segments()
        .iter()
        .filter(|e| e.projects.iter().any(|p| p == project))
        .cloned()
        .collect();

    let mut report = ProjectDeletionReport {
        project: project.to_string(),
        dry_run,
        ..Default::default()
    };

    // Rewrite shared legacy segments without the project.
    let mut replacements: Vec<(SegmentEntry, Vec<EncodedPart>)> = Vec::new();
    for entry in entries.iter().filter(|e| e.projects.len() > 1) {
        report.segments_rewritten.push(entry.id.to_string());
        if dry_run {
            continue;
        }
        let data = storage.get(&entry.storage_key).await?;
        let segment = tokio::task::spawn_blocking(move || Segment::deserialize(&data))
            .await
            .map_err(|e| Error::Internal(format!("decode task failed: {}", e)))??;
        let kept: Vec<_> = segment
            .spans
            .into_iter()
            .filter(|s| s.project != project)
            .collect();
        let mut parts = Vec::new();
        for part in Segment::new(kept).split_by_project() {
            let bytes = part.serialize()?;
            let hot_key = part.metadata.storage_key();
            let key = match entry.tier {
                StorageTier::Hot => hot_key,
                StorageTier::Archive => archive_key(&hot_key),
            };
            let mut new_entry = SegmentEntry::for_segment(&part, key, bytes.len());
            new_entry.tier = entry.tier;
            parts.push((part, new_entry, bytes));
        }
        replacements.push((entry.clone(), parts));
    }

    let removed: HashSet<SegmentId> = entries.iter().map(|e| e.id).collect();
    report.segments_removed = entries.iter().map(|e| e.id.to_string()).collect();

    // Everything stored under the project's prefixes.
    let mut prefix_objects: BTreeSet<String> = BTreeSet::new();
    for prefix in [
        project_segment_prefix(project),
        project_blob_prefix(project),
    ] {
        prefix_objects.extend(storage.list(&prefix).await?);
        prefix_objects.extend(
            storage
                .list(&format!("{}{}", ARCHIVE_PREFIX, prefix))
                .await?,
        );
    }
    let mut to_delete: BTreeSet<String> = prefix_objects;
    for entry in &entries {
        to_delete.insert(entry.storage_key.clone());
    }
    report.objects_deleted = to_delete.iter().cloned().collect();

    if dry_run {
        return Ok(report);
    }

    let new_entries: Vec<SegmentEntry> = replacements
        .iter()
        .flat_map(|(_, parts)| parts.iter().map(|(_, e, _)| e.clone()))
        .collect();
    let journal = JournaledCommit::begin(
        storage.as_ref(),
        hook,
        "delete-project",
        new_entries
            .iter()
            .map(|e| JournalSegment {
                id: e.id,
                storage_key: e.storage_key.clone(),
            })
            .collect(),
        removed.iter().copied().collect(),
        to_delete.iter().cloned().collect(),
    )
    .await?;
    let write = async {
        for (_, parts) in &replacements {
            for (_, entry, bytes) in parts {
                storage
                    .put(&entry.storage_key, bytes::Bytes::from(bytes.clone()))
                    .await?;
            }
        }
        journal.index_added(
            replacements
                .iter()
                .flat_map(|(_, parts)| parts.iter().map(|(part, _, _)| part)),
        )
    };
    if let Err(e) = write.await {
        journal.aborted().await?;
        return Err(e);
    }
    let commit = manifest
        .commit_edit(|m| {
            let entries = m.entries_mut();
            entries.retain(|e| !removed.contains(&e.id));
            entries.extend(new_entries.iter().cloned());
        })
        .await;
    if let Err(e) = commit {
        journal.aborted().await?;
        return Err(e);
    }
    // Removes the project's segments from the indexes and deletes every
    // object under its prefixes.
    journal.committed().await?;

    Ok(report)
}

// ---------------------------------------------------------------------------
// Orphan blob garbage collection
// ---------------------------------------------------------------------------

/// Default grace period of [`gc_blobs`].
pub const DEFAULT_BLOB_GC_GRACE: chrono::Duration = chrono::Duration::hours(24);

impl RetentionConfig {
    /// The blob GC grace period.
    pub fn blob_gc_grace(&self) -> chrono::Duration {
        self.blob_gc_grace_hours
            .map(|h| chrono::Duration::hours(h as i64))
            .unwrap_or(DEFAULT_BLOB_GC_GRACE)
    }
}

/// Options of [`gc_blobs`].
#[derive(Clone, Debug)]
pub struct BlobGcOptions {
    /// Unreferenced blobs written less than this long ago are kept.
    pub grace: chrono::Duration,
    /// Only collect this project's blobs (all projects when `None`).
    pub project: Option<String>,
    pub dry_run: bool,
    pub now: DateTime<Utc>,
}

impl Default for BlobGcOptions {
    fn default() -> Self {
        Self {
            grace: DEFAULT_BLOB_GC_GRACE,
            project: None,
            dry_run: false,
            now: Utc::now(),
        }
    }
}

/// Result of [`gc_blobs`].
#[derive(Clone, Debug, Default, Serialize)]
pub struct BlobGcReport {
    pub dry_run: bool,
    pub now: Option<DateTime<Utc>>,
    pub grace_hours: f64,
    /// Blob objects examined (hot and archived).
    pub examined: usize,
    /// Kept because a live segment references them.
    pub referenced: usize,
    /// Unreferenced but younger than the grace period (or of unknown age).
    pub kept_young: usize,
    /// One `DeleteBlob` record per deleted object.
    pub entries: Vec<RetentionAuditEntry>,
}

/// Blob directory (`blobs/{project_hash}/`) of a blob key, hot or archived.
fn blob_dir(key: &str) -> Option<&str> {
    let hot = key.strip_prefix(ARCHIVE_PREFIX).unwrap_or(key);
    let rest = hot.strip_prefix(crate::blobs::BLOB_PREFIX)?;
    let end = rest.find('/')?;
    Some(&hot[..crate::blobs::BLOB_PREFIX.len() + end + 1])
}

/// Mark-and-sweep garbage collection of media blobs, one project at a time.
///
/// Mark: the blob keys referenced by every live segment (hot and archive
/// tiers) of the project. Sweep: every object under the project's hot and
/// archived blob prefixes that no live segment references and that was
/// written more than `grace` ago is deleted. The grace period protects blobs
/// uploaded for spans that are not flushed into a segment yet (re-storing an
/// existing blob refreshes it, see [`crate::blobs::BLOB_REFRESH_AGE`]).
/// Objects whose age the backend cannot tell are never deleted.
///
/// Blob directories of projects without any live segment (e.g. all data
/// expired) are swept too: nothing references their blobs.
pub async fn gc_blobs(
    storage: Arc<dyn ObjectStorage>,
    manifest: &ManifestManager,
    options: &BlobGcOptions,
) -> Result<BlobGcReport> {
    if options.grace < crate::blobs::BLOB_REFRESH_AGE {
        return Err(Error::Config(format!(
            "blob GC grace period ({}h) must be at least the blob refresh age ({}h)",
            options.grace.num_hours(),
            crate::blobs::BLOB_REFRESH_AGE.num_hours()
        )));
    }
    let mut report = BlobGcReport {
        dry_run: options.dry_run,
        now: Some(options.now),
        grace_hours: options.grace.num_seconds() as f64 / 3600.0,
        ..Default::default()
    };

    // Blob directories to sweep, with the project names that map to them.
    let entries: Vec<SegmentEntry> = manifest.current().await.segments().to_vec();
    let mut dirs: BTreeSet<String> = BTreeSet::new();
    let mut names: HashMap<String, BTreeSet<String>> = HashMap::new();
    for entry in &entries {
        for p in &entry.projects {
            names
                .entry(project_blob_prefix(p))
                .or_default()
                .insert(p.clone());
        }
    }
    match &options.project {
        Some(project) => {
            dirs.insert(project_blob_prefix(project));
            names
                .entry(project_blob_prefix(project))
                .or_default()
                .insert(project.clone());
        }
        None => {
            for prefix in [
                crate::blobs::BLOB_PREFIX.to_string(),
                format!("{}{}", ARCHIVE_PREFIX, crate::blobs::BLOB_PREFIX),
            ] {
                for key in storage.list(&prefix).await? {
                    if let Some(dir) = blob_dir(&key) {
                        dirs.insert(dir.to_string());
                    }
                }
            }
        }
    }

    for dir in dirs {
        let projects = names.get(&dir).cloned().unwrap_or_default();
        // Mark: references from every live segment of the project.
        let mut referenced: HashSet<String> = HashSet::new();
        for entry in entries
            .iter()
            .filter(|e| e.projects.iter().any(|p| projects.contains(p)))
        {
            if entry
                .stats
                .as_ref()
                .is_some_and(|s| s.has_blob_refs == Some(false))
            {
                continue;
            }
            referenced.extend(
                segment_blob_keys(storage.clone(), entry)
                    .await?
                    .into_iter()
                    .filter(|k| k.starts_with(&dir)),
            );
        }

        // Sweep: hot and archived copies.
        let mut objects = storage.list(&dir).await?;
        objects.extend(storage.list(&archive_key(&dir)).await?);
        objects.sort();
        for key in objects {
            report.examined += 1;
            let hot_key = key.strip_prefix(ARCHIVE_PREFIX).unwrap_or(&key);
            if referenced.contains(hot_key) {
                report.referenced += 1;
                continue;
            }
            let age = match storage.last_modified(&key).await {
                Ok(Some(at)) => options.now - at,
                Ok(None) => {
                    report.kept_young += 1;
                    continue;
                }
                // Deleted meanwhile.
                Err(Error::SegmentNotFound { .. }) => continue,
                Err(e) => return Err(e),
            };
            if age < options.grace {
                report.kept_young += 1;
                continue;
            }
            report.entries.push(RetentionAuditEntry {
                action: RetentionAction::DeleteBlob,
                segment_id: None,
                projects: projects.iter().cloned().collect(),
                key: key.clone(),
                dest_key: None,
                reason: format!(
                    "unreferenced by any live segment, age {}h >= grace {}h",
                    age.num_hours(),
                    options.grace.num_hours()
                ),
            });
            if !options.dry_run {
                delete_if_exists(&*storage, &key).await?;
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::MemoryBackend;
    use crate::blobs::{put_blob, BLOB_PREFIX};
    use crate::lifecycle::NoopHook;
    use crate::media::MEDIA_ATTRIBUTE;
    use crate::segment::project_hash;
    use bytes::Bytes;
    use chrono::Duration;
    use lmql_core::Span;
    use std::sync::Mutex;

    fn media_attr(blob_key: &str) -> String {
        serde_json::json!([{"direction": "input", "mime": "image/png", "blob_key": blob_key}])
            .to_string()
    }

    async fn add_segment(
        storage: &Arc<dyn ObjectStorage>,
        manifest: &ManifestManager,
        project: &str,
        age_days: i64,
        blob: Option<&str>,
    ) -> SegmentEntry {
        let t = Utc::now() - Duration::days(age_days);
        let spans: Vec<Span> = (0..5)
            .map(|i| {
                let mut s = Span::new(format!("op{}", i), project)
                    .with_start_time(t - Duration::seconds(i))
                    .with_end_time(t);
                if let Some(b) = blob {
                    s = s.with_attribute(MEDIA_ATTRIBUTE, media_attr(b));
                }
                s
            })
            .collect();
        let seg = Segment::new(spans);
        let key = seg.metadata.storage_key();
        let data = seg.serialize().unwrap();
        storage.put(&key, Bytes::from(data.clone())).await.unwrap();
        let entry = SegmentEntry::for_segment(&seg, key, data.len());
        manifest.commit_segment(entry.clone()).await.unwrap();
        entry
    }

    #[derive(Default)]
    struct Removed(Mutex<Vec<SegmentId>>);
    impl SegmentLifecycleHook for Removed {
        fn segment_removed(&self, id: &SegmentId) -> Result<()> {
            self.0.lock().unwrap().push(*id);
            Ok(())
        }
    }

    #[test]
    fn test_policy_thresholds() {
        let mut config = RetentionConfig::default();
        config.default = RetentionPolicy {
            hot_days: Some(7),
            archive_days: Some(30),
            delete_after_days: None,
        };
        config.overrides.insert(
            "keep".into(),
            RetentionPolicy {
                hot_days: Some(90),
                ..Default::default()
            },
        );
        assert_eq!(config.thresholds(&["a".into()]), (Some(7), Some(37)));
        assert_eq!(config.thresholds(&["keep".into()]), (Some(90), None));
        // Mixed segment: most conservative wins, "never" dominates.
        assert_eq!(
            config.thresholds(&["a".into(), "keep".into()]),
            (Some(90), None)
        );
    }

    #[tokio::test]
    async fn test_retention_archives_and_deletes_segments_and_blobs() {
        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let manifest = ManifestManager::new(storage.clone()).await.unwrap();

        let blob_old = put_blob(&*storage, "a", Bytes::from_static(b"old"), "image/png")
            .await
            .unwrap();
        let blob_mid = put_blob(&*storage, "a", Bytes::from_static(b"mid"), "image/png")
            .await
            .unwrap();
        let blob_shared = put_blob(&*storage, "a", Bytes::from_static(b"shr"), "image/png")
            .await
            .unwrap();
        let blob_unref = put_blob(&*storage, "a", Bytes::from_static(b"new"), "image/png")
            .await
            .unwrap();

        let fresh = add_segment(&storage, &manifest, "a", 1, Some(&blob_shared.key)).await;
        let mid = add_segment(&storage, &manifest, "a", 10, Some(&blob_mid.key)).await;
        let mid2 = add_segment(&storage, &manifest, "a", 12, Some(&blob_shared.key)).await;
        let old = add_segment(&storage, &manifest, "a", 50, Some(&blob_old.key)).await;
        let other = add_segment(&storage, &manifest, "b", 50, None).await;

        let mut config = RetentionConfig {
            archive_storage_class: Some("GLACIER_IR".into()),
            ..Default::default()
        };
        config.default = RetentionPolicy {
            hot_days: Some(7),
            archive_days: Some(30),
            delete_after_days: None,
        };
        config
            .overrides
            .insert("b".into(), RetentionPolicy::default());

        let hook = Removed::default();
        let dry = apply_retention(storage.clone(), &manifest, &config, Utc::now(), true, &hook)
            .await
            .unwrap();
        assert_eq!(dry.count(RetentionAction::ArchiveSegment), 2);
        assert_eq!(dry.count(RetentionAction::DeleteSegment), 1);
        assert!(storage.exists(&old.storage_key).await.unwrap());
        assert_eq!(manifest.current().await.segment_count(), 5);

        let report = apply_retention(
            storage.clone(),
            &manifest,
            &config,
            Utc::now(),
            false,
            &hook,
        )
        .await
        .unwrap();
        assert_eq!(report.count(RetentionAction::ArchiveSegment), 2);
        assert_eq!(report.count(RetentionAction::DeleteSegment), 1);
        assert_eq!(report.count(RetentionAction::DeleteBlob), 1);
        assert_eq!(report.count(RetentionAction::ArchiveBlob), 1);

        let current = manifest.current().await;
        assert_eq!(current.segment_count(), 4);
        assert!(current.find_segment(old.id).is_none());
        for id in [mid.id, mid2.id] {
            let e = current.find_segment(id).unwrap();
            assert_eq!(e.tier, StorageTier::Archive);
            assert!(e.storage_key.starts_with(ARCHIVE_PREFIX));
        }
        assert_eq!(
            current.find_segment(fresh.id).unwrap().tier,
            StorageTier::Hot
        );
        assert_eq!(
            current.find_segment(other.id).unwrap().tier,
            StorageTier::Hot
        );
        drop(current);

        // Objects moved / deleted.
        assert!(!storage.exists(&mid.storage_key).await.unwrap());
        assert!(storage
            .exists(&archive_key(&mid.storage_key))
            .await
            .unwrap());
        assert!(!storage.exists(&old.storage_key).await.unwrap());
        assert!(storage.exists(&other.storage_key).await.unwrap());
        // Blob of the deleted segment is gone; blob only referenced by an
        // archived segment moved; shared blob (still referenced by a hot
        // segment) stays hot; unreferenced fresh blob untouched.
        assert!(!storage.exists(&blob_old.key).await.unwrap());
        assert!(!storage.exists(&archive_key(&blob_old.key)).await.unwrap());
        assert!(!storage.exists(&blob_mid.key).await.unwrap());
        assert!(storage.exists(&archive_key(&blob_mid.key)).await.unwrap());
        assert!(storage.exists(&blob_shared.key).await.unwrap());
        assert!(storage.exists(&blob_unref.key).await.unwrap());
        assert_eq!(*hook.0.lock().unwrap(), vec![old.id]);

        // Archived segments still decode from their new key.
        let data = storage.get(&archive_key(&mid.storage_key)).await.unwrap();
        assert_eq!(Segment::deserialize(&data).unwrap().spans.len(), 5);

        // Running again is a no-op.
        let again = apply_retention(
            storage.clone(),
            &manifest,
            &config,
            Utc::now(),
            false,
            &hook,
        )
        .await
        .unwrap();
        assert!(again.entries.is_empty(), "{:?}", again.entries);

        // Later, the archived ones expire too (age >= 37 days).
        let later = Utc::now() + Duration::days(30);
        let report = apply_retention(storage.clone(), &manifest, &config, later, false, &hook)
            .await
            .unwrap();
        assert_eq!(report.count(RetentionAction::DeleteSegment), 2);
        assert_eq!(report.count(RetentionAction::ArchiveSegment), 1);
        assert!(!storage.exists(&archive_key(&blob_mid.key)).await.unwrap());
        // Now only referenced by the archived `fresh` segment.
        assert!(!storage.exists(&blob_shared.key).await.unwrap());
        assert!(storage
            .exists(&archive_key(&blob_shared.key))
            .await
            .unwrap());
        assert_eq!(
            crate::blobs::get_blob(&*storage, &blob_shared)
                .await
                .unwrap(),
            Bytes::from_static(b"shr")
        );
    }

    #[tokio::test]
    async fn test_delete_project_is_complete() {
        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let manifest = ManifestManager::new(storage.clone()).await.unwrap();

        let blob = put_blob(&*storage, "gone", Bytes::from_static(b"x"), "image/png")
            .await
            .unwrap();
        let orphan_blob = put_blob(&*storage, "gone", Bytes::from_static(b"y"), "image/png")
            .await
            .unwrap();
        let keep_blob = put_blob(&*storage, "keep", Bytes::from_static(b"x"), "image/png")
            .await
            .unwrap();
        let hot = add_segment(&storage, &manifest, "gone", 1, Some(&blob.key)).await;
        let archived = add_segment(&storage, &manifest, "gone", 20, None).await;
        let kept = add_segment(&storage, &manifest, "keep", 1, Some(&keep_blob.key)).await;

        // Archive one of them first.
        let mut config = RetentionConfig::default();
        config.default.hot_days = Some(7);
        apply_retention(
            storage.clone(),
            &manifest,
            &config,
            Utc::now(),
            false,
            &NoopHook,
        )
        .await
        .unwrap();

        // A legacy segment mixing both projects.
        let now = Utc::now();
        let mixed_spans = vec![
            Span::new("x", "gone")
                .with_start_time(now)
                .with_end_time(now),
            Span::new("y", "keep")
                .with_start_time(now)
                .with_end_time(now),
        ];
        let mixed = Segment::new(mixed_spans);
        let mixed_key = mixed.metadata.legacy_storage_key();
        let mixed_data = mixed.serialize_v1().unwrap();
        storage
            .put(&mixed_key, Bytes::from(mixed_data.clone()))
            .await
            .unwrap();
        manifest
            .commit_segment(SegmentEntry::for_segment(
                &mixed,
                mixed_key.clone(),
                mixed_data.len(),
            ))
            .await
            .unwrap();

        let hook = Removed::default();
        let dry = delete_project(storage.clone(), &manifest, "gone", true, &hook)
            .await
            .unwrap();
        assert_eq!(dry.segments_removed.len(), 3);
        assert_eq!(manifest.current().await.segment_count(), 4);

        let report = delete_project(storage.clone(), &manifest, "gone", false, &hook)
            .await
            .unwrap();
        assert_eq!(report.segments_removed.len(), 3);
        assert_eq!(
            report.segments_rewritten,
            vec![mixed.metadata.id.to_string()]
        );

        let current = manifest.current().await;
        assert!(current.segments_for_project("gone").is_empty());
        assert_eq!(current.segment_count(), 2);
        assert!(current.find_segment(kept.id).is_some());
        let rewritten: Vec<_> = current
            .segments()
            .iter()
            .filter(|e| e.id != kept.id)
            .collect();
        assert_eq!(rewritten[0].projects, vec!["keep".to_string()]);
        assert_eq!(rewritten[0].span_count, 1);
        drop(current);

        // No object of the project is left anywhere.
        for key in storage.list("").await.unwrap() {
            assert!(!key.contains(&project_hash("gone")), "left behind: {}", key);
        }
        assert!(!storage.exists(&hot.storage_key).await.unwrap());
        assert!(!storage
            .exists(&archive_key(&archived.storage_key))
            .await
            .unwrap());
        assert!(!storage.exists(&mixed_key).await.unwrap());
        assert!(!storage.exists(&orphan_blob.key).await.unwrap());
        assert!(storage.exists(&keep_blob.key).await.unwrap());
        assert!(storage.exists(&kept.storage_key).await.unwrap());
        assert_eq!(storage.list(BLOB_PREFIX).await.unwrap().len(), 1);
        assert_eq!(hook.0.lock().unwrap().len(), 3);
    }
}

#[cfg(test)]
mod gc_tests {
    use super::*;
    use crate::backend::MemoryBackend;
    use crate::blobs::put_blob;
    use crate::media::MEDIA_ATTRIBUTE;
    use bytes::Bytes;
    use chrono::Duration;
    use lmql_core::Span;

    fn span_with_blob(project: &str, blob_key: &str) -> Span {
        let media = serde_json::json!([
            {"direction": "input", "mime": "image/png", "blob_key": blob_key}
        ]);
        Span::new("llm", project).with_attribute(MEDIA_ATTRIBUTE, media.to_string())
    }

    async fn commit(
        storage: &Arc<dyn ObjectStorage>,
        manifest: &ManifestManager,
        spans: Vec<Span>,
        tier: StorageTier,
    ) -> SegmentEntry {
        let seg = Segment::new(spans);
        let hot = seg.metadata.storage_key();
        let key = match tier {
            StorageTier::Hot => hot,
            StorageTier::Archive => archive_key(&hot),
        };
        let data = seg.serialize().unwrap();
        storage.put(&key, Bytes::from(data.clone())).await.unwrap();
        let mut entry = SegmentEntry::for_segment(&seg, key, data.len());
        entry.tier = tier;
        manifest.commit_segment(entry.clone()).await.unwrap();
        entry
    }

    struct Fixture {
        memory: Arc<MemoryBackend>,
        storage: Arc<dyn ObjectStorage>,
        manifest: ManifestManager,
        hot_ref: String,
        archived_ref: String,
        old_orphan: String,
        old_archived_orphan: String,
        unflushed: String,
        gone_project_blob: String,
        other_project_orphan: String,
    }

    async fn fixture() -> Fixture {
        let memory = Arc::new(MemoryBackend::new());
        let storage: Arc<dyn ObjectStorage> = memory.clone();
        let manifest = ManifestManager::new(storage.clone()).await.unwrap();
        let old = Utc::now() - Duration::days(3);
        let put = |project: &'static str, bytes: &'static [u8]| {
            let storage = storage.clone();
            async move {
                put_blob(&*storage, project, Bytes::from_static(bytes), "image/png")
                    .await
                    .unwrap()
                    .key
            }
        };

        // Referenced by a hot segment, and by an archived segment (blob
        // moved to the archive with it).
        let hot_ref = put("a", b"hot").await;
        let archived_ref = put("a", b"arch").await;
        storage
            .copy(&archived_ref, &archive_key(&archived_ref))
            .await
            .unwrap();
        storage.delete(&archived_ref).await.unwrap();
        commit(
            &storage,
            &manifest,
            vec![span_with_blob("a", &hot_ref)],
            StorageTier::Hot,
        )
        .await;
        commit(
            &storage,
            &manifest,
            vec![span_with_blob("a", &archived_ref)],
            StorageTier::Archive,
        )
        .await;
        // A segment without media (skipped by the mark phase).
        commit(
            &storage,
            &manifest,
            vec![Span::new("plain", "a")],
            StorageTier::Hot,
        )
        .await;

        // Orphans: old hot, old archived, and one just uploaded for a span
        // that is not flushed yet.
        let old_orphan = put("a", b"orphan").await;
        let old_archived_orphan = archive_key(&put("a", b"orphan2").await);
        storage
            .copy(
                &old_archived_orphan[ARCHIVE_PREFIX.len()..],
                &old_archived_orphan,
            )
            .await
            .unwrap();
        storage
            .delete(&old_archived_orphan[ARCHIVE_PREFIX.len()..])
            .await
            .unwrap();
        let unflushed = put("a", b"pending").await;
        // A project whose segments are all gone.
        let gone_project_blob = put("gone", b"x").await;
        // Another live project's orphan.
        commit(
            &storage,
            &manifest,
            vec![Span::new("s", "b")],
            StorageTier::Hot,
        )
        .await;
        let other_project_orphan = put("b", b"y").await;

        for key in [
            &hot_ref,
            &archive_key(&archived_ref),
            &old_orphan,
            &old_archived_orphan,
            &gone_project_blob,
            &other_project_orphan,
        ] {
            memory.set_last_modified(key, old);
        }
        Fixture {
            memory,
            storage,
            manifest,
            hot_ref,
            archived_ref,
            old_orphan,
            old_archived_orphan,
            unflushed,
            gone_project_blob,
            other_project_orphan,
        }
    }

    #[tokio::test]
    async fn test_gc_blobs_mark_and_sweep() {
        let f = fixture().await;

        let dry = gc_blobs(
            f.storage.clone(),
            &f.manifest,
            &BlobGcOptions {
                dry_run: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut planned: Vec<String> = dry.entries.iter().map(|e| e.key.clone()).collect();
        planned.sort();
        let mut expected = vec![
            f.old_orphan.clone(),
            f.old_archived_orphan.clone(),
            f.gone_project_blob.clone(),
            f.other_project_orphan.clone(),
        ];
        expected.sort();
        assert_eq!(planned, expected);
        assert!(dry
            .entries
            .iter()
            .all(|e| e.action == RetentionAction::DeleteBlob));
        assert_eq!(dry.referenced, 2);
        assert_eq!(dry.kept_young, 1);
        for key in &expected {
            assert!(
                f.storage.exists(key).await.unwrap(),
                "dry run deleted {}",
                key
            );
        }

        let report = gc_blobs(f.storage.clone(), &f.manifest, &BlobGcOptions::default())
            .await
            .unwrap();
        assert_eq!(report.entries.len(), 4);
        for key in &expected {
            assert!(!f.storage.exists(key).await.unwrap(), "{} not deleted", key);
        }
        assert!(f.storage.exists(&f.hot_ref).await.unwrap());
        assert!(f
            .storage
            .exists(&archive_key(&f.archived_ref))
            .await
            .unwrap());
        // Uploaded but its span is not flushed yet: protected by the grace.
        assert!(f.storage.exists(&f.unflushed).await.unwrap());

        // Once it is older than the grace period and still unreferenced it goes.
        f.memory
            .set_last_modified(&f.unflushed, Utc::now() - Duration::hours(25));
        let later = gc_blobs(f.storage.clone(), &f.manifest, &BlobGcOptions::default())
            .await
            .unwrap();
        assert_eq!(later.entries.len(), 1);
        assert!(!f.storage.exists(&f.unflushed).await.unwrap());
    }

    #[tokio::test]
    async fn test_gc_blobs_project_filter_and_grace_check() {
        let f = fixture().await;
        let report = gc_blobs(
            f.storage.clone(),
            &f.manifest,
            &BlobGcOptions {
                project: Some("b".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(report.entries.len(), 1);
        assert_eq!(report.entries[0].key, f.other_project_orphan);
        assert!(f.storage.exists(&f.old_orphan).await.unwrap());

        let err = gc_blobs(
            f.storage.clone(),
            &f.manifest,
            &BlobGcOptions {
                grace: Duration::minutes(5),
                ..Default::default()
            },
        )
        .await;
        assert!(err.is_err());
    }

    #[tokio::test]
    async fn test_restoring_a_blob_refreshes_it() {
        let f = fixture().await;
        // A new span uploads the same bytes as the old orphan: the blob is
        // rewritten, so GC treats it as young until the span is flushed.
        put_blob(&*f.storage, "a", Bytes::from_static(b"orphan"), "image/png")
            .await
            .unwrap();
        gc_blobs(f.storage.clone(), &f.manifest, &BlobGcOptions::default())
            .await
            .unwrap();
        assert!(f.storage.exists(&f.old_orphan).await.unwrap());
    }

    #[tokio::test]
    async fn test_retention_apply_runs_blob_gc() {
        let f = fixture().await;
        let report = apply_retention(
            f.storage.clone(),
            &f.manifest,
            &RetentionConfig::default(),
            Utc::now(),
            false,
            &crate::lifecycle::NoopHook,
        )
        .await
        .unwrap();
        assert_eq!(report.count(RetentionAction::DeleteBlob), 4);
        assert!(!f.storage.exists(&f.old_orphan).await.unwrap());
        assert!(f.storage.exists(&f.unflushed).await.unwrap());
    }
}
