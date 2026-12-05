//! Trace-index coverage backfill.
//!
//! The trace index records which segments it covers; trace-id lookups skip
//! only covered segments and always open the rest. Segments written before
//! coverage was tracked (or by a writer without an index hook) are therefore
//! correct but never pruned. The backfill indexes them: for each manifest
//! segment (hot or archived) the index does not cover, it reads the trace ids
//! and start times (a projected scan of the core columns) and inserts them,
//! marking the segment covered.

use crate::{TimeBucket, TraceIndex, TraceLocation};
use lmql_core::Result;
use lmql_storage::segment_reader::{ScanFilter, SegmentReader, SegmentSource, CORE_COLUMNS};
use lmql_storage::{ManifestManager, ObjectStorage};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Result of [`backfill_trace_index`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BackfillReport {
    /// Segments indexed by this run.
    pub segments_indexed: usize,
    /// Spans (trace locations) inserted.
    pub spans_indexed: usize,
    /// Segments already covered.
    pub already_covered: usize,
    /// Uncovered segments left for a later run (limit reached or stopped).
    pub remaining: usize,
    /// Segments that could not be read: (storage key, error).
    pub failed: Vec<(String, String)>,
}

/// Options of [`backfill_trace_index`].
#[derive(Debug, Clone, Default)]
pub struct BackfillOptions {
    /// Index at most this many segments per run (all when `None`).
    pub max_segments: Option<usize>,
    /// Only report what would be indexed.
    pub dry_run: bool,
}

/// Index every manifest segment the trace index does not cover yet.
///
/// `keep_going` is checked before each segment (e.g. a maintenance lease
/// that is still valid); returning `false` stops the run early. The index is
/// flushed at the end.
pub async fn backfill_trace_index(
    storage: Arc<dyn ObjectStorage>,
    manifest: &ManifestManager,
    index: &TraceIndex,
    time_bucket: &TimeBucket,
    options: &BackfillOptions,
    keep_going: impl Fn() -> bool,
) -> Result<BackfillReport> {
    manifest.reload().await?;
    let entries = manifest.current().await.segments().to_vec();
    let mut report = BackfillReport::default();
    let mut pending = Vec::new();
    for entry in entries {
        if index.is_segment_indexed(&entry.id.to_string()) {
            report.already_covered += 1;
        } else {
            pending.push(entry);
        }
    }

    let limit = options.max_segments.unwrap_or(usize::MAX);
    for (i, entry) in pending.iter().enumerate() {
        if options.dry_run || report.segments_indexed >= limit || !keep_going() {
            report.remaining = pending.len() - i;
            break;
        }
        let spans = match SegmentReader::scan_spans(
            SegmentSource::for_entry(storage.clone(), entry),
            Some(CORE_COLUMNS),
            &ScanFilter::default(),
        )
        .await
        {
            Ok(spans) => spans,
            Err(lmql_core::Error::SegmentNotFound { .. }) => {
                // Removed by a concurrent commit: nothing to cover.
                continue;
            }
            Err(e) => {
                report
                    .failed
                    .push((entry.storage_key.clone(), e.to_string()));
                continue;
            }
        };
        let id = entry.id.to_string();
        let locations: Vec<_> = spans
            .iter()
            .map(|span| {
                (
                    span.trace_id(),
                    TraceLocation::new(&id, time_bucket.bucket_for(span.start_time)),
                )
            })
            .collect();
        report.spans_indexed += locations.len();
        index.insert_segment(&id, locations)?;
        report.segments_indexed += 1;
    }
    if !options.dry_run {
        index.flush()?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use lmql_core::Span;
    use lmql_storage::{MemoryBackend, Segment, SegmentEntry};

    #[tokio::test]
    async fn backfill_covers_old_segments_and_is_idempotent() {
        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let manifest = ManifestManager::new(storage.clone()).await.unwrap();
        let mut traces = Vec::new();
        for i in 0..3 {
            let spans: Vec<Span> = (0..5)
                .map(|j| Span::new(format!("op{}{}", i, j), "p"))
                .collect();
            traces.push(spans[0].trace_id());
            let segment = Segment::new(spans);
            let key = segment.metadata.storage_key();
            let data = segment.serialize().unwrap();
            storage.put(&key, Bytes::from(data.clone())).await.unwrap();
            manifest
                .commit_segment(SegmentEntry::for_segment(&segment, key, data.len()))
                .await
                .unwrap();
        }
        let index = TraceIndex::new();
        let bucket = TimeBucket::default();

        let dry = backfill_trace_index(
            storage.clone(),
            &manifest,
            &index,
            &bucket,
            &BackfillOptions {
                dry_run: true,
                ..Default::default()
            },
            || true,
        )
        .await
        .unwrap();
        assert_eq!(dry.remaining, 3);
        assert!(index.indexed_segment_ids().is_empty());

        let first = backfill_trace_index(
            storage.clone(),
            &manifest,
            &index,
            &bucket,
            &BackfillOptions {
                max_segments: Some(2),
                ..Default::default()
            },
            || true,
        )
        .await
        .unwrap();
        assert_eq!(first.segments_indexed, 2);
        assert_eq!(first.remaining, 1);

        let second = backfill_trace_index(
            storage.clone(),
            &manifest,
            &index,
            &bucket,
            &BackfillOptions::default(),
            || true,
        )
        .await
        .unwrap();
        assert_eq!(second.segments_indexed, 1);
        assert_eq!(second.already_covered, 2);
        assert_eq!(index.indexed_segment_ids().len(), 3);
        for trace in traces {
            assert_eq!(index.lookup(trace).unwrap().unwrap().len(), 1);
        }

        let stopped = backfill_trace_index(
            storage,
            &manifest,
            &index,
            &bucket,
            &BackfillOptions::default(),
            || false,
        )
        .await
        .unwrap();
        assert_eq!(stopped.segments_indexed, 0);
        assert_eq!(stopped.already_covered, 3);
    }
}
