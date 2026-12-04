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
use lmql_core::{Error, Result};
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
}

/// A hook that does nothing.
pub struct NoopHook;

impl SegmentLifecycleHook for NoopHook {}

// ---------------------------------------------------------------------------
// Verification
// ---------------------------------------------------------------------------

/// Result of checking one segment.
#[derive(Clone, Debug)]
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
#[derive(Clone, Debug, Default)]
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
// Migration
// ---------------------------------------------------------------------------

/// One legacy segment rewritten (or, in a dry run, to be rewritten) as v2.
#[derive(Clone, Debug)]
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
#[derive(Clone, Debug, Default)]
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
        storage.put(&key, bytes::Bytes::from(bytes.clone())).await?;
        let mut new_entry = SegmentEntry::for_segment(part, key, bytes.len());
        new_entry.tier = entry.tier;
        new_entries.push(new_entry);
    }

    // Swap the entries atomically, unless the legacy segment vanished
    // meanwhile (e.g. compacted by another process).
    let old_id = entry.id;
    let mut replaced = false;
    let commit_entries = new_entries.clone();
    manifest
        .commit_edit(|m| {
            let entries = m.entries_mut();
            if let Some(pos) = entries.iter().position(|e| e.id == old_id) {
                entries.remove(pos);
                entries.extend(commit_entries);
                replaced = true;
            }
        })
        .await?;

    if !replaced {
        for new_entry in &new_entries {
            if new_entry.id != old_id {
                let _ = storage.delete(&new_entry.storage_key).await;
            }
        }
        return Ok(None);
    }

    // The manifest no longer points at the legacy object.
    if !new_entries
        .iter()
        .any(|e| e.storage_key == entry.storage_key)
    {
        storage.delete(&entry.storage_key).await?;
    }

    // Indexes: a single-project segment keeps its id; split parts are new.
    let new_ids: HashSet<SegmentId> = new_entries.iter().map(|e| e.id).collect();
    if !new_ids.contains(&old_id) {
        hook.segment_removed(&old_id)?;
        for (part, _) in &encoded {
            hook.segment_written(part)?;
        }
    }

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

        // Only the split segment changes ids, so only it touches the indexes.
        assert_eq!(*hook.removed.lock().unwrap(), vec![mixed_entry.id]);
        assert_eq!(hook.written.lock().unwrap().len(), 2);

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
