//! Scheduled storage maintenance.
//!
//! Every server runs the schedule; the object-storage maintenance lease (see
//! [`lmql_index::maintenance`]) makes sure only one of them (or a CLI) works
//! at a time. Each cycle: index-journal recovery, compaction (with the
//! server's indexes as hook), retention (when a policy file is configured,
//! ending with blob GC), blob GC, and trace-index backfill.

use lmql_core::{Config, Result};
use lmql_index::maintenance::{CycleConfig, CycleReport, Maintenance};
use lmql_index::{IndexSet, PartitionIndex, TimeBucket, TraceIndex};
use lmql_storage::compactor::CompactionPolicy;
use lmql_storage::retention::RetentionConfig;
use lmql_storage::{ManifestRetention, ObjectStorage};
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{info, warn};

/// The server's maintenance runner and the outcome of its last cycle.
pub struct MaintenanceService {
    pub runner: Maintenance,
    config: Arc<Config>,
    last_cycle: RwLock<Option<CycleReport>>,
}

impl MaintenanceService {
    pub fn new(
        config: Arc<Config>,
        storage: Arc<dyn ObjectStorage>,
        trace_index: Arc<TraceIndex>,
        partition_index: Arc<PartitionIndex>,
    ) -> Self {
        let indexes = IndexSet {
            trace: Some(trace_index),
            partition: Some(partition_index),
            duration: None,
            text: None,
            time_bucket: TimeBucket::default(),
        };
        let node = config
            .distributed
            .node_id
            .clone()
            .or_else(|| hostname::get().ok().and_then(|h| h.into_string().ok()))
            .unwrap_or_else(|| "server".into());
        let holder = format!("server:{}:{}", node, uuid::Uuid::new_v4());
        let mut runner = Maintenance::new(storage, indexes, holder);
        runner.lease_ttl = chrono::Duration::from_std(config.maintenance.lease_ttl)
            .unwrap_or_else(|_| chrono::Duration::minutes(2));
        runner.lease_wait = config.maintenance.lease_wait;
        runner.journal_min_age = runner.lease_ttl;
        runner.replaced_object_grace =
            chrono::Duration::from_std(config.maintenance.replaced_segment_grace)
                .unwrap_or_else(|_| chrono::Duration::minutes(10));
        Self {
            runner,
            config,
            last_cycle: RwLock::new(None),
        }
    }

    /// What one cycle does, from the configuration (the retention policy
    /// file is read each cycle, so edits apply without a restart).
    pub fn cycle_config(&self) -> Result<CycleConfig> {
        let m = &self.config.maintenance;
        let retention = match &m.retention_policy {
            Some(path) => {
                let data = std::fs::read(path)?;
                let mut policy: RetentionConfig = serde_json::from_slice(&data).map_err(|e| {
                    lmql_core::Error::Config(format!("retention policy {}: {}", path.display(), e))
                })?;
                if policy.blob_gc_grace_hours.is_none() {
                    policy.blob_gc_grace_hours = Some(m.blob_gc_grace_hours);
                }
                Some(policy)
            }
            None => None,
        };
        Ok(CycleConfig {
            compaction: self
                .config
                .compaction
                .enabled
                .then(|| CompactionPolicy::from(&self.config.compaction)),
            retention,
            blob_gc_grace: m
                .blob_gc
                .then(|| chrono::Duration::hours(m.blob_gc_grace_hours as i64)),
            backfill_batch: (m.trace_backfill_batch > 0).then_some(m.trace_backfill_batch),
            // No longer than a requested operation waits for the lease
            // (`lease_wait`) or half the interval, and at least 10 s; the
            // rest continues next cycle. Raise `lease_wait` if compaction
            // falls behind.
            compaction_budget: Some(
                (m.interval / 2)
                    .min(m.lease_wait)
                    .max(std::time::Duration::from_secs(10)),
            ),
            manifest_retention: m.manifest_prune.then(|| ManifestRetention {
                keep_versions: m.manifest_keep_versions,
                keep_newer_than: chrono::Duration::from_std(m.manifest_keep_age)
                    .unwrap_or_else(|_| chrono::Duration::minutes(10)),
            }),
        })
    }

    /// Run one cycle now and remember its report.
    pub async fn run_cycle(&self) -> Result<CycleReport> {
        let report = self.runner.run_cycle(&self.cycle_config()?).await?;
        *self.last_cycle.write().await = Some(report.clone());
        Ok(report)
    }

    pub async fn last_cycle(&self) -> Option<CycleReport> {
        self.last_cycle.read().await.clone()
    }

    /// Run cycles every `maintenance.interval` until the task is aborted.
    pub fn spawn_schedule(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let service = Arc::clone(self);
        let interval = self
            .config
            .maintenance
            .interval
            .max(std::time::Duration::from_secs(1));
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                match service.run_cycle().await {
                    Ok(report) => log_cycle(&report),
                    Err(e) => warn!(error = %e, "storage maintenance cycle failed"),
                }
            }
        })
    }
}

fn log_cycle(report: &CycleReport) {
    if let Some(holder) = &report.skipped_lease_held_by {
        info!(holder = %holder, "storage maintenance skipped: lease held elsewhere");
        return;
    }
    let merged = report
        .compaction
        .as_ref()
        .map(|c| c.segments_merged)
        .unwrap_or(0);
    let backfilled = report
        .backfill
        .as_ref()
        .map(|b| b.segments_indexed)
        .unwrap_or(0);
    let blobs = report
        .blob_gc
        .as_ref()
        .map(|g| g.entries.len())
        .unwrap_or(0);
    let manifests = report
        .manifest_prune
        .as_ref()
        .map(|p| p.deleted)
        .unwrap_or(0);
    info!(
        segments_merged = merged,
        segments_backfilled = backfilled,
        blobs_deleted = blobs,
        manifest_versions_deleted = manifests,
        errors = report.errors.len(),
        lease_lost = report.lease_lost,
        "storage maintenance cycle done"
    );
}
