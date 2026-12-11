//! Ingest of non-span records (`events`, `metrics`): WAL, buffering and
//! segment flushes.
//!
//! The flow mirrors the local span pipeline: an accepted batch is appended
//! to a sled WAL before the export is acknowledged, buffered in memory, and
//! written as one segment per project to the kind's [`RecordStore`] when the
//! buffer reaches its threshold, on the server's flush ticker, and at
//! shutdown. A restart replays the WAL entries that were not flushed.
//!
//! Buffered records are visible to queries right away: [`RecordBuffer::scan`]
//! takes the buffer and the committed segments as one snapshot, so a record
//! is seen exactly once while a flush moves it from the buffer to storage.

use lmql_core::{Error, Result};
use lmql_storage::records::{
    read_record_segments, select_record_segments, RecordScanBounds, TelemetryRecord,
};
use lmql_storage::{EventRecord, MetricRecord, ObjectStorage, RecordKind, RecordStore};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};
use tracing::{debug, info};

/// Records buffered before a flush is triggered by size.
pub const DEFAULT_RECORD_FLUSH_THRESHOLD: usize = 10_000;

fn wal_error(e: impl std::fmt::Display) -> Error {
    Error::WalWriteFailed {
        reason: e.to_string(),
    }
}

/// WAL, buffer and store of one record kind.
pub struct RecordBuffer<R: TelemetryRecord> {
    store: RecordStore,
    root: Arc<dyn ObjectStorage>,
    wal: sled::Tree,
    sequence: AtomicU64,
    /// Unflushed batches in WAL order, keyed by their WAL sequence number.
    /// Readers hold the read lock across their manifest snapshot; a flush
    /// holds the write lock across its commit (see [`Self::scan`]).
    pending: RwLock<Vec<(u64, Vec<R>)>>,
    /// Serializes flushes.
    flush_lock: Mutex<()>,
    flush_threshold: usize,
    received: AtomicU64,
}

impl<R: TelemetryRecord> RecordBuffer<R> {
    async fn open(
        db: &sled::Db,
        root: Arc<dyn ObjectStorage>,
        flush_threshold: usize,
    ) -> Result<Self> {
        let wal = db.open_tree(R::KIND.as_str()).map_err(wal_error)?;
        let store = RecordStore::open(root.clone(), R::KIND).await?;
        let mut pending = Vec::new();
        let mut sequence = 0;
        for item in wal.iter() {
            let (key, value) = item.map_err(wal_error)?;
            let seq = u64::from_be_bytes(
                key.as_ref()
                    .try_into()
                    .map_err(|_| wal_error("invalid record WAL key"))?,
            );
            let records: Vec<R> = serde_json::from_slice(&value)
                .map_err(|e| Error::Serialization(format!("record WAL entry {}: {}", seq, e)))?;
            sequence = sequence.max(seq);
            pending.push((seq, records));
        }
        if !pending.is_empty() {
            info!(
                kind = %R::KIND,
                entries = pending.len(),
                records = pending.iter().map(|(_, r)| r.len()).sum::<usize>(),
                "Recovered unflushed records from WAL"
            );
        }
        Ok(Self {
            store,
            root,
            wal,
            sequence: AtomicU64::new(sequence),
            pending: RwLock::new(pending),
            flush_lock: Mutex::new(()),
            flush_threshold,
            received: AtomicU64::new(0),
        })
    }

    /// Durably accept a batch: append it to the WAL and buffer it. Flushes
    /// when the buffer reaches the flush threshold.
    pub async fn ingest(&self, records: Vec<R>) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let count = records.len();
        let value =
            serde_json::to_vec(&records).map_err(|e| Error::Serialization(e.to_string()))?;
        let buffered = {
            // The sequence is taken under the lock so that `pending` stays in
            // WAL order.
            let mut pending = self.pending.write().await;
            let seq = self.sequence.fetch_add(1, Ordering::SeqCst) + 1;
            self.wal
                .insert(seq.to_be_bytes(), value)
                .map_err(wal_error)?;
            pending.push((seq, records));
            pending.iter().map(|(_, r)| r.len()).sum::<usize>()
        };
        self.received.fetch_add(count as u64, Ordering::Relaxed);
        lmql_core::metrics::record_records_received(R::KIND.as_str(), count);
        if buffered >= self.flush_threshold {
            self.flush().await?;
        }
        Ok(())
    }

    /// Records accepted since start.
    pub fn received(&self) -> u64 {
        self.received.load(Ordering::Relaxed)
    }

    /// Whether any records are buffered.
    pub async fn has_pending(&self) -> bool {
        !self.pending.read().await.is_empty()
    }

    /// Write the buffered records to storage. Returns how many were written.
    pub async fn flush(&self) -> Result<usize> {
        let _guard = self.flush_lock.lock().await;
        let (upto, records): (u64, Vec<R>) = {
            let pending = self.pending.read().await;
            let Some((last, _)) = pending.last() else {
                return Ok(0);
            };
            (
                *last,
                pending
                    .iter()
                    .flat_map(|(_, r)| r.iter().cloned())
                    .collect(),
            )
        };
        // Files first (invisible until committed), then commit and drop the
        // flushed batches in one step as far as readers are concerned.
        let entries = self.store.put_segments(&records).await?;
        {
            let mut pending = self.pending.write().await;
            self.store.commit(entries).await?;
            pending.retain(|(seq, _)| *seq > upto);
        }
        let mut batch = sled::Batch::default();
        for item in self.wal.range(..=upto.to_be_bytes()) {
            let (key, _) = item.map_err(wal_error)?;
            batch.remove(key);
        }
        self.wal.apply_batch(batch).map_err(wal_error)?;
        debug!(kind = %R::KIND, records = records.len(), "Flushed records");
        Ok(records.len())
    }

    /// Records of `project` (all projects when None) inside `bounds`: the
    /// committed segments plus the buffer, as one consistent snapshot.
    /// Returns the records and the number of segments read.
    pub async fn scan(
        &self,
        project: Option<&str>,
        bounds: RecordScanBounds,
        include_archive: bool,
    ) -> Result<(Vec<R>, usize)> {
        let (mut records, entries) = {
            let pending = self.pending.read().await;
            let buffered: Vec<R> = pending
                .iter()
                .flat_map(|(_, r)| r.iter())
                .filter(|r| bounds.matches(project, *r))
                .cloned()
                .collect();
            let entries =
                select_record_segments::<R>(self.root.clone(), project, bounds, include_archive)
                    .await?;
            (buffered, entries)
        };
        let committed =
            read_record_segments::<R>(self.root.clone(), &entries, project, bounds).await?;
        records.splice(0..0, committed);
        Ok((records, entries.len()))
    }
}

/// The record buffers of every kind, sharing one sled WAL database.
pub struct RecordPipelines {
    /// `events` (OTLP log records)
    pub events: RecordBuffer<EventRecord>,
    /// `metrics` (OTLP metric data points)
    pub metrics: RecordBuffer<MetricRecord>,
    db: sled::Db,
}

impl RecordPipelines {
    /// Open the record WAL at `wal_path` (replaying unflushed records) and
    /// the record stores inside `storage`.
    pub async fn open(wal_path: impl AsRef<Path>, storage: Arc<dyn ObjectStorage>) -> Result<Self> {
        Self::with_threshold(wal_path, storage, DEFAULT_RECORD_FLUSH_THRESHOLD).await
    }

    /// [`open`](Self::open) with a custom flush threshold.
    pub async fn with_threshold(
        wal_path: impl AsRef<Path>,
        storage: Arc<dyn ObjectStorage>,
        flush_threshold: usize,
    ) -> Result<Self> {
        let db = sled::open(wal_path.as_ref()).map_err(wal_error)?;
        Ok(Self {
            events: RecordBuffer::open(&db, storage.clone(), flush_threshold).await?,
            metrics: RecordBuffer::open(&db, storage, flush_threshold).await?,
            db,
        })
    }

    /// Whether any kind has buffered records.
    pub async fn has_pending(&self) -> bool {
        self.events.has_pending().await || self.metrics.has_pending().await
    }

    /// Flush every kind, then sync the WAL. Returns the records written.
    pub async fn flush(&self) -> Result<usize> {
        let events = self.events.flush().await?;
        let metrics = self.metrics.flush().await?;
        self.db.flush_async().await.map_err(wal_error)?;
        Ok(events + metrics)
    }

    /// The stores' kinds.
    pub fn kinds(&self) -> [RecordKind; 2] {
        RecordKind::ALL
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use lmql_storage::LocalFsBackend;

    fn event(project: &str, name: &str) -> EventRecord {
        EventRecord {
            time: Utc.timestamp_opt(1_700_000_000, 0).unwrap(),
            project: project.into(),
            event_name: Some(name.into()),
            ..Default::default()
        }
    }

    async fn storage(dir: &Path) -> Arc<dyn ObjectStorage> {
        Arc::new(LocalFsBackend::new(dir.join("store")).await.unwrap())
    }

    #[tokio::test]
    async fn buffered_records_are_visible_then_flushed_once() {
        let dir = tempfile::tempdir().unwrap();
        let pipelines = RecordPipelines::open(dir.path().join("wal"), storage(dir.path()).await)
            .await
            .unwrap();
        pipelines
            .events
            .ingest(vec![event("a", "x"), event("b", "y")])
            .await
            .unwrap();
        let bounds = RecordScanBounds::default();
        let (rows, segments) = pipelines.events.scan(None, bounds, false).await.unwrap();
        assert_eq!((rows.len(), segments), (2, 0));

        assert_eq!(pipelines.flush().await.unwrap(), 2);
        assert!(!pipelines.has_pending().await);
        let (rows, segments) = pipelines.events.scan(None, bounds, false).await.unwrap();
        assert_eq!((rows.len(), segments), (2, 2));
        let (rows, _) = pipelines
            .events
            .scan(Some("a"), bounds, false)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(pipelines.flush().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn unflushed_records_are_replayed_from_the_wal() {
        let dir = tempfile::tempdir().unwrap();
        {
            let pipelines =
                RecordPipelines::open(dir.path().join("wal"), storage(dir.path()).await)
                    .await
                    .unwrap();
            pipelines
                .events
                .ingest(vec![event("a", "x")])
                .await
                .unwrap();
            pipelines.events.flush().await.unwrap();
            pipelines
                .events
                .ingest(vec![event("a", "y")])
                .await
                .unwrap();
            pipelines
                .metrics
                .ingest(vec![MetricRecord {
                    project: "a".into(),
                    metric: "m".into(),
                    kind: "sum".into(),
                    ..Default::default()
                }])
                .await
                .unwrap();
            pipelines.db.flush().unwrap();
        }
        let pipelines = RecordPipelines::open(dir.path().join("wal"), storage(dir.path()).await)
            .await
            .unwrap();
        assert!(pipelines.has_pending().await);
        let bounds = RecordScanBounds::default();
        let (mut rows, _) = pipelines.events.scan(None, bounds, false).await.unwrap();
        rows.sort_by(|a, b| a.event_name.cmp(&b.event_name));
        let names: Vec<_> = rows.iter().map(|r| r.event_name.clone().unwrap()).collect();
        assert_eq!(names, vec!["x", "y"]);
        let (metrics, _) = pipelines.metrics.scan(None, bounds, false).await.unwrap();
        assert_eq!(metrics.len(), 1);
        // New appends continue after the replayed sequence numbers
        pipelines
            .events
            .ingest(vec![event("a", "z")])
            .await
            .unwrap();
        assert_eq!(pipelines.flush().await.unwrap(), 3);
        let (rows, _) = pipelines.events.scan(None, bounds, false).await.unwrap();
        assert_eq!(rows.len(), 3);
    }

    #[tokio::test]
    async fn reaching_the_threshold_flushes() {
        let dir = tempfile::tempdir().unwrap();
        let pipelines =
            RecordPipelines::with_threshold(dir.path().join("wal"), storage(dir.path()).await, 2)
                .await
                .unwrap();
        pipelines
            .events
            .ingest(vec![event("a", "x")])
            .await
            .unwrap();
        assert!(pipelines.events.has_pending().await);
        pipelines
            .events
            .ingest(vec![event("a", "y")])
            .await
            .unwrap();
        assert!(!pipelines.events.has_pending().await);
        assert_eq!(pipelines.events.received(), 2);
    }
}
