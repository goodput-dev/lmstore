//! Storage maintenance operations, run by the server (on a schedule and
//! through its admin API) and by the CLI when no server is running.
//!
//! Every operation that changes storage runs under the object-storage
//! [maintenance lease](lmql_storage::lease::MAINTENANCE_LEASE), so at most one
//! process at a time (any server replica or CLI sharing the store) compacts,
//! applies retention, collects blobs, migrates, deletes a project, repairs or
//! backfills indexes. Read-only operations (verify, dry runs) need no lease.
//! Each operation loads the newest manifest, and all manifest commits are
//! compare-and-swap, so even work by a holder whose lease lapsed cannot lose
//! another writer's commit.

use crate::{backfill_trace_index, BackfillOptions, BackfillReport, IndexSet};
use chrono::{DateTime, Utc};
use lmql_core::{Error, Result};
use lmql_storage::compactor::{CompactionPolicy, CompactionStats, Compactor};
use lmql_storage::lease::{Lease, MAINTENANCE_LEASE};
use lmql_storage::lifecycle::{
    self, JournalRecoveryReport, MigrationReport, SegmentLifecycleHook, VerifyReport,
};
use lmql_storage::retention::{
    self, BlobGcOptions, BlobGcReport, ProjectDeletionReport, RetentionConfig, RetentionReport,
};
use lmql_storage::{ManifestManager, ManifestPruneReport, ManifestRetention, ObjectStorage};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// One maintenance operation (also the admin API request body).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum MaintenanceOp {
    Verify {
        #[serde(default)]
        segment: Option<String>,
    },
    Migrate {
        #[serde(default)]
        dry_run: bool,
        /// Only the integrity upgrades (v2 files without a checksum table,
        /// entries without a footer checksum); leave v1 segments alone.
        #[serde(default)]
        checksums: bool,
    },
    Retention {
        #[serde(default)]
        config: RetentionConfig,
        #[serde(default)]
        dry_run: bool,
    },
    DeleteProject {
        project: String,
        #[serde(default)]
        dry_run: bool,
    },
    GcBlobs {
        #[serde(default)]
        grace_hours: Option<u64>,
        #[serde(default)]
        project: Option<String>,
        #[serde(default)]
        dry_run: bool,
    },
    RepairIndexes,
    BackfillTraceIndex {
        #[serde(default)]
        max_segments: Option<usize>,
        #[serde(default)]
        dry_run: bool,
    },
    Compact,
}

impl MaintenanceOp {
    /// Whether the operation changes storage or indexes (needs the lease).
    pub fn mutates(&self) -> bool {
        match self {
            MaintenanceOp::Verify { .. } => false,
            MaintenanceOp::Migrate { dry_run, .. }
            | MaintenanceOp::Retention { dry_run, .. }
            | MaintenanceOp::DeleteProject { dry_run, .. }
            | MaintenanceOp::GcBlobs { dry_run, .. }
            | MaintenanceOp::BackfillTraceIndex { dry_run, .. } => !dry_run,
            MaintenanceOp::RepairIndexes | MaintenanceOp::Compact => true,
        }
    }
}

/// The report of one operation (also the admin API response body).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", content = "report", rename_all = "kebab-case")]
pub enum MaintenanceOutcome {
    Verify(VerifyReport),
    Migrate(MigrationReport),
    Retention(RetentionReport),
    DeleteProject(ProjectDeletionReport),
    GcBlobs(BlobGcReport),
    RepairIndexes(JournalRecoveryReport),
    BackfillTraceIndex(BackfillReport),
    Compact(CompactionStats),
}

/// What a scheduled cycle does (see [`Maintenance::run_cycle`]).
#[derive(Debug, Clone)]
pub struct CycleConfig {
    pub compaction: Option<CompactionPolicy>,
    /// Retention policy; `None` skips retention.
    pub retention: Option<RetentionConfig>,
    /// Blob GC grace period; `None` skips blob GC. (Retention ends with a
    /// blob GC of its own, so this only matters without retention.)
    pub blob_gc_grace: Option<chrono::Duration>,
    /// Segments to backfill into the trace index per cycle; `None` skips it.
    pub backfill_batch: Option<usize>,
    /// Compaction starts no new merge after this much time in the cycle
    /// (the rest waits for the next cycle), so the lease is free again for
    /// requested operations such as a project deletion. `None`: no limit.
    pub compaction_budget: Option<std::time::Duration>,
    /// Old manifest versions to keep; `None` keeps every version.
    pub manifest_retention: Option<ManifestRetention>,
}

/// Result of a scheduled cycle.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CycleReport {
    /// Another holder had the lease: nothing was done.
    pub skipped_lease_held_by: Option<String>,
    pub started_at: Option<DateTime<Utc>>,
    pub journal: Option<JournalRecoveryReport>,
    pub compaction: Option<CompactionStats>,
    pub retention: Option<RetentionReport>,
    pub blob_gc: Option<BlobGcReport>,
    pub backfill: Option<BackfillReport>,
    #[serde(default)]
    pub manifest_prune: Option<ManifestPruneReport>,
    /// Steps that failed (step, error); later steps still run.
    pub errors: Vec<(String, String)>,
    /// The lease was lost mid-cycle; remaining steps were skipped.
    pub lease_lost: bool,
}

/// Runs maintenance against one store and its indexes.
#[derive(Clone)]
pub struct Maintenance {
    pub storage: Arc<dyn ObjectStorage>,
    pub indexes: IndexSet,
    /// Lease holder identity (unique per process).
    pub holder: String,
    pub lease_ttl: chrono::Duration,
    /// How long a requested operation waits for the lease.
    pub lease_wait: std::time::Duration,
    /// Index journals younger than this are left alone by repair (they may
    /// belong to a previous lease holder still finishing a commit). Defaults
    /// to the lease ttl; a CLI working on a store no server uses can pass 0.
    pub journal_min_age: chrono::Duration,
    /// How long files replaced by compaction, migration, retention or
    /// project deletion stay readable for queries already running
    /// ([`SegmentLifecycleHook::replaced_object_grace`]). Zero deletes them
    /// at once (for a CLI on a store no server reads).
    pub replaced_object_grace: chrono::Duration,
}

/// The index set as lifecycle hook, with the maintenance grace period for
/// replaced files.
#[derive(Clone)]
struct MaintenanceHook {
    indexes: IndexSet,
    grace: chrono::Duration,
}

impl SegmentLifecycleHook for MaintenanceHook {
    fn segment_removed(&self, id: &lmql_storage::SegmentId) -> Result<()> {
        self.indexes.segment_removed(id)
    }

    fn segment_written(&self, segment: &lmql_storage::Segment) -> Result<()> {
        self.indexes.segment_written(segment)
    }

    fn flush(&self) -> Result<()> {
        self.indexes.flush()
    }

    fn replaced_object_grace(&self) -> chrono::Duration {
        self.grace
    }
}

impl Maintenance {
    pub fn new(
        storage: Arc<dyn ObjectStorage>,
        indexes: IndexSet,
        holder: impl Into<String>,
    ) -> Self {
        Self {
            storage,
            indexes,
            holder: holder.into(),
            lease_ttl: chrono::Duration::minutes(2),
            lease_wait: std::time::Duration::from_secs(30),
            journal_min_age: chrono::Duration::minutes(2),
            replaced_object_grace: chrono::Duration::zero(),
        }
    }

    fn hook(&self) -> MaintenanceHook {
        MaintenanceHook {
            indexes: self.indexes.clone(),
            grace: self.replaced_object_grace,
        }
    }

    async fn acquire(
        &self,
        wait: std::time::Duration,
    ) -> Result<std::result::Result<Arc<Lease>, String>> {
        let poll = std::time::Duration::from_millis(500)
            .min(wait.max(std::time::Duration::from_millis(1)));
        match Lease::acquire_within(
            self.storage.clone(),
            MAINTENANCE_LEASE,
            &self.holder,
            self.lease_ttl,
            wait,
            poll,
        )
        .await?
        {
            Ok(lease) => Ok(Ok(Arc::new(lease))),
            Err(record) => Ok(Err(format!(
                "{} (until {})",
                record.holder,
                record.expires_at.to_rfc3339()
            ))),
        }
    }

    /// Run one operation, under the maintenance lease when it mutates.
    pub async fn run(&self, op: MaintenanceOp) -> Result<MaintenanceOutcome> {
        let lease = if op.mutates() {
            match self.acquire(self.lease_wait).await? {
                Ok(lease) => Some(lease),
                Err(holder) => {
                    return Err(Error::Conflict {
                        reason: format!("storage maintenance is running on {}", holder),
                    })
                }
            }
        } else {
            None
        };
        let keep_alive = lease.as_ref().map(|l| l.keep_alive());
        let result = self.run_op(op, lease.as_deref()).await;
        drop(keep_alive);
        let flushed = self.indexes.flush();
        if let Some(lease) = lease {
            let _ = lease.release().await;
        }
        let outcome = result?;
        flushed?;
        Ok(outcome)
    }

    async fn run_op(&self, op: MaintenanceOp, lease: Option<&Lease>) -> Result<MaintenanceOutcome> {
        let storage = self.storage.clone();
        let manifest = ManifestManager::new(storage.clone()).await?;
        let hook = &self.hook();
        Ok(match op {
            MaintenanceOp::Verify { segment } => MaintenanceOutcome::Verify(
                lifecycle::verify_segments(&*storage, &manifest, segment.as_deref()).await?,
            ),
            MaintenanceOp::Migrate { dry_run, checksums } => {
                let scope = if checksums {
                    lifecycle::MigrateScope::Checksums
                } else {
                    lifecycle::MigrateScope::All
                };
                MaintenanceOutcome::Migrate(
                    lifecycle::migrate_segments(storage, &manifest, scope, dry_run, None, hook)
                        .await?,
                )
            }
            MaintenanceOp::Retention { config, dry_run } => MaintenanceOutcome::Retention(
                retention::apply_retention(storage, &manifest, &config, Utc::now(), dry_run, hook)
                    .await?,
            ),
            MaintenanceOp::DeleteProject { project, dry_run } => MaintenanceOutcome::DeleteProject(
                retention::delete_project(storage, &manifest, &project, dry_run, hook).await?,
            ),
            MaintenanceOp::GcBlobs {
                grace_hours,
                project,
                dry_run,
            } => MaintenanceOutcome::GcBlobs(
                retention::gc_blobs(
                    storage,
                    &manifest,
                    &BlobGcOptions {
                        grace: grace_hours
                            .map(|h| chrono::Duration::hours(h as i64))
                            .unwrap_or(retention::DEFAULT_BLOB_GC_GRACE),
                        project,
                        dry_run,
                        now: Utc::now(),
                    },
                )
                .await?,
            ),
            MaintenanceOp::RepairIndexes => {
                MaintenanceOutcome::RepairIndexes(self.recover_journals(&manifest).await?)
            }
            MaintenanceOp::BackfillTraceIndex {
                max_segments,
                dry_run,
            } => MaintenanceOutcome::BackfillTraceIndex(
                self.backfill(&manifest, max_segments, dry_run, lease)
                    .await?,
            ),
            MaintenanceOp::Compact => {
                let keep_going = lease_check(lease);
                MaintenanceOutcome::Compact(
                    Compactor::new(storage, Arc::new(manifest))
                        .with_hook(Arc::new(self.hook()))
                        .run_while(&keep_going)
                        .await?,
                )
            }
        })
    }

    /// Repair after interrupted journaled operations. Only lease holders
    /// write journals, and we hold the lease; journals younger than
    /// `journal_min_age` may still belong to a previous holder whose lease
    /// just lapsed mid-commit, so they are left for the next run.
    async fn recover_journals(&self, manifest: &ManifestManager) -> Result<JournalRecoveryReport> {
        lifecycle::recover_index_journal(
            &*self.storage,
            manifest,
            &self.hook(),
            self.journal_min_age,
        )
        .await
    }

    async fn backfill(
        &self,
        manifest: &ManifestManager,
        max_segments: Option<usize>,
        dry_run: bool,
        lease: Option<&Lease>,
    ) -> Result<BackfillReport> {
        let Some(trace) = &self.indexes.trace else {
            return Err(Error::Config("no trace index to backfill".into()));
        };
        backfill_trace_index(
            self.storage.clone(),
            manifest,
            trace,
            &self.indexes.time_bucket,
            &BackfillOptions {
                max_segments,
                dry_run,
            },
            lease_check(lease),
        )
        .await
    }

    /// One scheduled maintenance cycle: journal recovery, retention (which
    /// ends with blob GC) or blob GC alone, compaction and trace-index
    /// backfill, all under one lease. If another process holds
    /// the lease only the backfill of this process's own trace index runs. A failing step is recorded and the next one
    /// still runs; a lost lease stops the cycle.
    pub async fn run_cycle(&self, config: &CycleConfig) -> Result<CycleReport> {
        let mut report = CycleReport {
            started_at: Some(Utc::now()),
            ..Default::default()
        };
        let lease = match self.acquire(std::time::Duration::ZERO).await? {
            Ok(lease) => lease,
            Err(holder) => {
                report.skipped_lease_held_by = Some(holder);
                // The trace index is this process's own: it must cover the
                // segments other servers write and compact too, or lookups
                // here scan every segment it lacks. Backfilling only reads
                // shared storage, so it needs no lease.
                if let (Some(batch), Some(_)) = (config.backfill_batch, &self.indexes.trace) {
                    let manifest = ManifestManager::new(self.storage.clone()).await?;
                    match self.backfill(&manifest, Some(batch), false, None).await {
                        Ok(r) => report.backfill = Some(r),
                        Err(e) => report.errors.push(("backfill".into(), e.to_string())),
                    }
                    if let Err(e) = self.indexes.flush() {
                        report.errors.push(("flush_indexes".into(), e.to_string()));
                    }
                }
                return Ok(report);
            }
        };
        let keep_alive = lease.keep_alive();
        let manifest = Arc::new(ManifestManager::new(self.storage.clone()).await?);

        macro_rules! step {
            ($name:expr, $field:ident, $body:expr) => {
                if !lease.is_valid() {
                    report.lease_lost = true;
                } else {
                    match $body {
                        Ok(r) => report.$field = Some(r),
                        Err(e) => {
                            tracing::warn!(step = $name, error = %e, "maintenance step failed");
                            report.errors.push(($name.to_string(), e.to_string()));
                        }
                    }
                }
            };
        }

        step!("journal", journal, self.recover_journals(&manifest).await);
        // Retention first: deleting expired data is the obligation, and it
        // must not wait behind a long compaction (which would then also
        // merge data about to be deleted).
        if let Some(retention_config) = &config.retention {
            step!(
                "retention",
                retention,
                retention::apply_retention(
                    self.storage.clone(),
                    &manifest,
                    retention_config,
                    Utc::now(),
                    false,
                    &self.hook(),
                )
                .await
            );
        } else if let Some(grace) = config.blob_gc_grace {
            step!(
                "blob_gc",
                blob_gc,
                retention::gc_blobs(
                    self.storage.clone(),
                    &manifest,
                    &BlobGcOptions {
                        grace,
                        project: None,
                        dry_run: false,
                        now: Utc::now(),
                    },
                )
                .await
            );
        }
        if let Some(policy) = &config.compaction {
            let deadline = config
                .compaction_budget
                .map(|budget| std::time::Instant::now() + budget);
            let lease_ok = lease_check(Some(&lease));
            let keep_going =
                move || lease_ok() && deadline.is_none_or(|d| std::time::Instant::now() < d);
            step!(
                "compaction",
                compaction,
                Compactor::with_policy(self.storage.clone(), manifest.clone(), policy.clone())
                    .with_hook(Arc::new(self.hook()))
                    .run_while(&keep_going)
                    .await
            );
        }
        // After compaction and retention, which commit versions of their own.
        if let Some(retention) = &config.manifest_retention {
            step!(
                "manifest_prune",
                manifest_prune,
                manifest.prune_versions(retention, Utc::now()).await
            );
        }
        if let Some(batch) = config.backfill_batch {
            if self.indexes.trace.is_some() {
                step!(
                    "backfill",
                    backfill,
                    self.backfill(&manifest, Some(batch), false, Some(&lease))
                        .await
                );
            }
        }

        drop(keep_alive);
        if let Err(e) = self.indexes.flush() {
            report.errors.push(("flush_indexes".into(), e.to_string()));
        }
        let _ = lease.release().await;
        Ok(report)
    }
}

fn lease_check(lease: Option<&Lease>) -> impl Fn() -> bool + Send + Sync + '_ {
    move || lease.is_none_or(|l| l.is_valid())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TraceIndex;
    use bytes::Bytes;
    use lmql_core::Span;
    use lmql_storage::{MemoryBackend, Segment, SegmentEntry};

    async fn store_with_segments(n: usize) -> (Arc<dyn ObjectStorage>, Vec<lmql_core::TraceId>) {
        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let manifest = ManifestManager::new(storage.clone()).await.unwrap();
        let mut traces = Vec::new();
        for i in 0..n {
            let mut span = Span::new(format!("op{}", i), "p");
            span.start_time = Utc::now() - chrono::Duration::hours(3);
            span.end_time = span.start_time + chrono::Duration::milliseconds(5);
            traces.push(span.trace_id());
            let segment = Segment::new(vec![span]);
            let key = segment.metadata.storage_key();
            let data = segment.serialize().unwrap();
            storage.put(&key, Bytes::from(data.clone())).await.unwrap();
            manifest
                .commit_segment(SegmentEntry::for_segment(&segment, key, &data))
                .await
                .unwrap();
        }
        (storage, traces)
    }

    fn maintenance(storage: Arc<dyn ObjectStorage>, holder: &str) -> Maintenance {
        let indexes = IndexSet {
            trace: Some(Arc::new(TraceIndex::new())),
            ..Default::default()
        };
        let mut m = Maintenance::new(storage, indexes, holder);
        m.lease_wait = std::time::Duration::from_millis(50);
        m
    }

    #[tokio::test]
    async fn cycle_compacts_backfills_and_respects_the_lease() {
        let (storage, traces) = store_with_segments(6).await;
        let a = maintenance(storage.clone(), "a");
        let b = maintenance(storage.clone(), "b");

        // b holds the lease: a's cycle does nothing.
        let held = Lease::try_acquire(
            storage.clone(),
            MAINTENANCE_LEASE,
            "b",
            chrono::Duration::minutes(1),
        )
        .await
        .unwrap()
        .unwrap();
        let config = CycleConfig {
            compaction: Some(CompactionPolicy {
                age_threshold: std::time::Duration::ZERO,
                min_segments_to_merge: 2,
                ..Default::default()
            }),
            retention: None,
            blob_gc_grace: Some(chrono::Duration::hours(24)),
            backfill_batch: Some(100),
            compaction_budget: None,
            manifest_retention: None,
        };
        let skipped = a.run_cycle(&config).await.unwrap();
        assert_eq!(
            skipped
                .skipped_lease_held_by
                .as_deref()
                .map(|h| h.starts_with("b")),
            Some(true)
        );
        assert!(skipped.compaction.is_none());
        // Its own trace index is still backfilled (no lease needed).
        assert_eq!(skipped.backfill.map(|b| b.segments_indexed), Some(6));
        // ...and a requested mutating op fails clearly, a read-only one runs.
        let err = a.run(MaintenanceOp::Compact).await.unwrap_err();
        assert!(err.to_string().contains("running on b"), "{}", err);
        assert!(a.run(MaintenanceOp::Verify { segment: None }).await.is_ok());
        held.release().await.unwrap();

        let report = a.run_cycle(&config).await.unwrap();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let compaction = report.compaction.unwrap();
        assert_eq!(compaction.segments_merged, 6);
        let manifest = ManifestManager::new(storage.clone()).await.unwrap();
        assert_eq!(manifest.current().await.segment_count(), 1);
        // The merged segment was indexed through the hook; every trace
        // resolves to it.
        let merged = manifest.current().await.segments()[0].id.to_string();
        let trace = a.indexes.trace.as_ref().unwrap();
        for t in &traces {
            let locs = trace.lookup(*t).unwrap().unwrap();
            assert!(locs.iter().any(|l| l.segment_id == merged));
        }
        assert!(report.blob_gc.is_some());
        // The lease was released: b can run now.
        assert!(b.run(MaintenanceOp::RepairIndexes).await.is_ok());
    }

    #[tokio::test]
    async fn cycle_prunes_old_manifest_versions() {
        let backend = Arc::new(MemoryBackend::new());
        let storage: Arc<dyn ObjectStorage> = backend.clone();
        let manifest = ManifestManager::new(storage.clone()).await.unwrap();
        for _ in 0..80 {
            let segment = Segment::new(vec![Span::new("op", "p")]);
            let key = segment.metadata.storage_key();
            let data = segment.serialize().unwrap();
            storage.put(&key, Bytes::from(data.clone())).await.unwrap();
            manifest
                .commit_segment(SegmentEntry::for_segment(&segment, key, &data))
                .await
                .unwrap();
        }
        let hour_ago = Utc::now() - chrono::Duration::hours(1);
        for v in 1..=80 {
            backend.set_last_modified(&lmql_storage::Manifest::version_key(v), hour_ago);
        }
        let m = maintenance(storage.clone(), "a");
        let config = CycleConfig {
            compaction: None,
            retention: None,
            blob_gc_grace: None,
            backfill_batch: None,
            compaction_budget: None,
            manifest_retention: Some(ManifestRetention {
                keep_versions: 20,
                keep_newer_than: chrono::Duration::minutes(10),
            }),
        };
        let report = m.run_cycle(&config).await.unwrap();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.manifest_prune.unwrap().deleted, 60);
        let after = ManifestManager::new(storage.clone()).await.unwrap();
        assert_eq!(after.list_versions().await.unwrap().len(), 20);
        assert_eq!(after.current().await.segment_count(), 80);
    }

    #[tokio::test]
    async fn replaced_files_stay_readable_for_the_grace_period() {
        let (storage, _) = store_with_segments(4).await;
        let mut m = maintenance(storage.clone(), "a");
        m.replaced_object_grace = chrono::Duration::milliseconds(1500);
        // A query planned against this manifest...
        let before = ManifestManager::new(storage.clone()).await.unwrap();
        let planned = before.current().await.segments().to_vec();
        assert_eq!(planned.len(), 4);

        // ...while compaction replaces every one of its segments.
        let config = CycleConfig {
            compaction: Some(CompactionPolicy {
                age_threshold: std::time::Duration::ZERO,
                min_segments_to_merge: 2,
                ..Default::default()
            }),
            retention: None,
            blob_gc_grace: None,
            backfill_batch: None,
            compaction_budget: None,
            manifest_retention: None,
        };
        let report = m.run_cycle(&config).await.unwrap();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.compaction.unwrap().segments_merged, 4);
        let after = ManifestManager::new(storage.clone()).await.unwrap();
        assert_eq!(after.current().await.segment_count(), 1);
        for entry in &planned {
            assert!(storage.exists(&entry.storage_key).await.unwrap());
            let spans = lmql_storage::segment_reader::SegmentReader::scan_spans(
                lmql_storage::segment_reader::SegmentSource::for_entry(storage.clone(), entry),
                None,
                &lmql_storage::segment_reader::ScanFilter::all(),
            )
            .await
            .unwrap();
            assert_eq!(spans.len(), entry.span_count);
        }
        let waiting = match m.run(MaintenanceOp::RepairIndexes).await.unwrap() {
            MaintenanceOutcome::RepairIndexes(r) => r,
            other => panic!("unexpected {:?}", other),
        };
        assert_eq!(waiting.awaiting_grace.len(), 1);
        assert!(waiting.completed.is_empty() && waiting.rolled_back.is_empty());

        // After the grace period the next run deletes them.
        tokio::time::sleep(std::time::Duration::from_millis(1600)).await;
        let done = match m.run(MaintenanceOp::RepairIndexes).await.unwrap() {
            MaintenanceOutcome::RepairIndexes(r) => r,
            other => panic!("unexpected {:?}", other),
        };
        assert_eq!(done.finished_after_grace, waiting.awaiting_grace);
        for entry in &planned {
            assert!(!storage.exists(&entry.storage_key).await.unwrap());
            let err = lmql_storage::segment_reader::SegmentReader::scan_spans(
                lmql_storage::segment_reader::SegmentSource::for_entry(storage.clone(), entry),
                None,
                &lmql_storage::segment_reader::ScanFilter::all(),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, Error::SegmentNotFound { .. }),
                "a replaced file reads as not found, not corrupted: {}",
                err
            );
        }
        assert!(storage
            .list(lmql_storage::lifecycle::INDEX_JOURNAL_PREFIX)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn backfill_op_covers_existing_segments() {
        let (storage, _) = store_with_segments(3).await;
        let m = maintenance(storage, "a");
        let out = m
            .run(MaintenanceOp::BackfillTraceIndex {
                max_segments: None,
                dry_run: false,
            })
            .await
            .unwrap();
        match out {
            MaintenanceOutcome::BackfillTraceIndex(r) => assert_eq!(r.segments_indexed, 3),
            other => panic!("unexpected {:?}", other),
        }
        let json = serde_json::to_string(&MaintenanceOp::GcBlobs {
            grace_hours: Some(48),
            project: None,
            dry_run: true,
        })
        .unwrap();
        assert!(json.contains("\"op\":\"gc-blobs\""));
        let back: MaintenanceOp = serde_json::from_str(&json).unwrap();
        assert!(!back.mutates());
    }
}
