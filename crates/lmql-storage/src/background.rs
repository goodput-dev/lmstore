//! Background compaction runner
//!
//! Runs compaction periodically in the background with graceful shutdown support.

use lmql_core::{CompactionConfig, Result};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::interval;
use tracing::instrument;

use crate::backend::ObjectStorage;
use crate::compactor::{CompactionStats, Compactor};
use crate::manifest::ManifestManager;

/// Background compaction runner
///
/// Runs compaction on a configurable interval, with support for graceful shutdown.
pub struct BackgroundCompactor {
    compactor: Arc<Compactor>,
    check_interval: Duration,
    shutdown_rx: watch::Receiver<bool>,
}

impl BackgroundCompactor {
    /// Create a new background compactor
    pub fn new(
        compactor: Arc<Compactor>,
        check_interval: Duration,
        shutdown_rx: watch::Receiver<bool>,
    ) -> Self {
        Self {
            compactor,
            check_interval,
            shutdown_rx,
        }
    }

    /// Create from config
    pub fn from_config(
        storage: Arc<dyn ObjectStorage>,
        manifest: Arc<ManifestManager>,
        config: &CompactionConfig,
        shutdown_rx: watch::Receiver<bool>,
    ) -> Self {
        let compactor = Arc::new(Compactor::from_config(storage, manifest, config));
        Self::new(compactor, config.check_interval, shutdown_rx)
    }

    /// Run the compaction loop
    ///
    /// This method runs until a shutdown signal is received.
    #[instrument(skip(self), name = "background_compaction")]
    pub async fn run(mut self) -> CompactionRunStats {
        let mut ticker = interval(self.check_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let mut stats = CompactionRunStats::default();

        tracing::info!(
            interval_secs = self.check_interval.as_secs(),
            "starting background compaction"
        );

        loop {
            tokio::select! {
                biased;

                // Check for shutdown first
                _ = self.shutdown_rx.changed() => {
                    if *self.shutdown_rx.borrow() {
                        tracing::info!("background compaction shutting down");
                        break;
                    }
                }

                // Run compaction on tick
                _ = ticker.tick() => {
                    stats.runs += 1;

                    match self.compactor.run().await {
                        Ok(run_stats) => {
                            stats.total_tasks_completed += run_stats.tasks_completed;
                            stats.total_segments_merged += run_stats.segments_merged;
                            stats.total_bytes_freed += run_stats.bytes_freed;

                            if run_stats.tasks_completed > 0 {
                                tracing::debug!(
                                    tasks = run_stats.tasks_completed,
                                    segments_merged = run_stats.segments_merged,
                                    bytes_freed = run_stats.bytes_freed,
                                    "compaction run completed"
                                );
                            }
                        }
                        Err(e) => {
                            stats.errors += 1;
                            tracing::warn!(error = %e, "compaction run failed");
                        }
                    }
                }
            }
        }

        tracing::info!(
            runs = stats.runs,
            tasks_completed = stats.total_tasks_completed,
            segments_merged = stats.total_segments_merged,
            bytes_freed = stats.total_bytes_freed,
            errors = stats.errors,
            "background compaction stopped"
        );

        stats
    }

    /// Run compaction once (for testing or manual triggers)
    pub async fn run_once(&self) -> Result<CompactionStats> {
        self.compactor.run().await
    }

    /// Check if compaction should run
    pub async fn should_compact(&self) -> bool {
        self.compactor.should_compact().await
    }
}

/// Statistics from the background compaction runner
#[derive(Debug, Clone, Default)]
pub struct CompactionRunStats {
    /// Total compaction runs
    pub runs: usize,
    /// Total tasks completed across all runs
    pub total_tasks_completed: usize,
    /// Total segments merged across all runs
    pub total_segments_merged: usize,
    /// Total bytes freed across all runs
    pub total_bytes_freed: i64,
    /// Number of failed runs
    pub errors: usize,
}

/// Builder for creating a background compactor
pub struct BackgroundCompactorBuilder {
    storage: Arc<dyn ObjectStorage>,
    manifest: Arc<ManifestManager>,
    config: CompactionConfig,
    hook: Option<Arc<dyn crate::lifecycle::SegmentLifecycleHook>>,
}

impl BackgroundCompactorBuilder {
    /// Create a new builder
    pub fn new(storage: Arc<dyn ObjectStorage>, manifest: Arc<ManifestManager>) -> Self {
        Self {
            storage,
            manifest,
            config: CompactionConfig::default(),
            hook: None,
        }
    }

    /// Keep secondary indexes in step with compaction.
    pub fn with_hook(mut self, hook: Arc<dyn crate::lifecycle::SegmentLifecycleHook>) -> Self {
        self.hook = Some(hook);
        self
    }

    /// Set the compaction config
    pub fn with_config(mut self, config: CompactionConfig) -> Self {
        self.config = config;
        self
    }

    /// Build and start the background compactor
    ///
    /// Returns a handle to the background task and a shutdown sender.
    pub fn start(
        self,
    ) -> (
        tokio::task::JoinHandle<CompactionRunStats>,
        watch::Sender<bool>,
    ) {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let mut compactor = Compactor::from_config(self.storage, self.manifest, &self.config);
        if let Some(hook) = self.hook {
            compactor = compactor.with_hook(hook);
        }
        let compactor =
            BackgroundCompactor::new(Arc::new(compactor), self.config.check_interval, shutdown_rx);

        let handle = tokio::spawn(async move { compactor.run().await });

        (handle, shutdown_tx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::MemoryBackend;
    use tokio::time::sleep;

    #[tokio::test]
    async fn test_background_compactor_shutdown() {
        let storage = Arc::new(MemoryBackend::new());
        let manifest = Arc::new(ManifestManager::new(storage.clone()).await.unwrap());

        let config = CompactionConfig {
            check_interval: Duration::from_millis(10),
            ..Default::default()
        };

        let (handle, shutdown_tx) = BackgroundCompactorBuilder::new(storage, manifest)
            .with_config(config)
            .start();

        // Let it run a few cycles
        sleep(Duration::from_millis(50)).await;

        // Signal shutdown
        shutdown_tx.send(true).unwrap();

        // Wait for shutdown
        let stats = handle.await.unwrap();

        assert!(stats.runs > 0, "should have run at least once");
    }

    #[tokio::test]
    async fn test_run_once() {
        let storage = Arc::new(MemoryBackend::new());
        let manifest = Arc::new(ManifestManager::new(storage.clone()).await.unwrap());

        let (_, shutdown_rx) = watch::channel(false);
        let config = CompactionConfig::default();

        let compactor = BackgroundCompactor::from_config(storage, manifest, &config, shutdown_rx);

        let stats = compactor.run_once().await.unwrap();

        // No segments to compact
        assert_eq!(stats.tasks_identified, 0);
    }
}
