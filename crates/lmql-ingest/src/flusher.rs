//! Segment flusher for persisting segments to storage
//!
//! Serializes segments and writes them to object storage, updating the manifest.
//! Uses rayon for parallel serialization (CPU-bound) and tokio for parallel uploads (IO-bound).

use bytes::Bytes;
use lmql_core::{Error, Result};
use lmql_storage::{ManifestManager, ObjectStorage, Segment, SegmentEntry, SegmentMetadata};
use rayon::prelude::*;
use std::sync::Arc;
use tracing::instrument;

/// Intermediate structure holding serialized segment data for parallel upload
struct SerializedSegment {
    data: Vec<u8>,
    storage_key: String,
    metadata: SegmentMetadata,
    size_bytes: usize,
    stats: lmql_storage::manifest::EntryStats,
    footer_checksum: Option<lmql_storage::integrity::FooterChecksum>,
}

/// Statistics from a flush operation
#[derive(Debug, Default, Clone)]
pub struct FlushStats {
    /// Number of segments flushed
    pub segments: usize,
    /// Total spans flushed
    pub spans: usize,
    /// Total bytes written
    pub bytes: usize,
    /// New manifest version
    pub manifest_version: u64,
}

/// Segment flusher that writes segments to storage
pub struct SegmentFlusher {
    /// Object storage backend
    storage: Arc<dyn ObjectStorage>,

    /// Manifest manager for atomic commits
    manifest: Arc<ManifestManager>,
}

impl SegmentFlusher {
    /// Create a new segment flusher
    pub fn new(storage: Arc<dyn ObjectStorage>, manifest: Arc<ManifestManager>) -> Self {
        Self { storage, manifest }
    }

    /// Flush a single segment to storage
    #[instrument(skip(self, segment), fields(segment_id = %segment.metadata.id, span_count = segment.metadata.span_count))]
    pub async fn flush(&self, segment: Segment) -> Result<FlushStats> {
        // One project per stored segment: split mixed-project segments.
        if segment.metadata.projects.len() > 1 {
            return self.flush_batch(segment.split_by_project()).await;
        }

        // Serialize the segment
        let data = segment.serialize()?;
        let size_bytes = data.len();

        // Get storage key
        let storage_key = segment.metadata.storage_key();
        let entry = SegmentEntry::for_segment(&segment, storage_key.clone(), &data);

        // Write to storage
        self.storage.put(&storage_key, Bytes::from(data)).await?;

        tracing::debug!(
            storage_key = %storage_key,
            size_bytes = size_bytes,
            "wrote segment to storage"
        );

        // Commit to manifest
        let manifest_version = self.manifest.commit_segment(entry).await?;
        self.unpin(&segment.spans).await;

        tracing::info!(
            manifest_version = manifest_version,
            "committed segment to manifest"
        );

        Ok(FlushStats {
            segments: 1,
            spans: segment.metadata.span_count,
            bytes: size_bytes,
            manifest_version,
        })
    }

    /// Flush multiple segments atomically with parallel serialization and upload
    ///
    /// Uses rayon for CPU-bound parallel serialization, then tokio for parallel
    /// I/O uploads to storage. The manifest commit is atomic after all uploads succeed.
    #[instrument(skip(self, segments), fields(count = segments.len()))]
    pub async fn flush_batch(&self, segments: Vec<Segment>) -> Result<FlushStats> {
        self.flush_batch_inner(segments, None).await
    }

    /// Like [`Self::flush_batch`], but idempotent per segment id: segments
    /// whose id the manifest already holds are not added again (their
    /// uploaded copies are deleted), and every upload goes to a key of its
    /// own so that two writers of the same id never overwrite each other's
    /// committed file. With ids derived from the source (see the WAL
    /// compactor) a source flushed twice, by a retry or by two servers at
    /// once, is committed once. `admit` is checked against the manifest in
    /// the same atomic commit (e.g. that the segment's project was not
    /// deleted since its spans were written); a segment it rejects is not
    /// added either. `also` makes further edits in the same commit (e.g.
    /// recording the sources as committed); it runs even when no segment
    /// is added.
    #[instrument(skip(self, segments, admit, also), fields(count = segments.len()))]
    pub async fn flush_batch_once(
        &self,
        segments: Vec<Segment>,
        admit: impl Fn(&lmql_storage::manifest::Manifest, &SegmentEntry) -> bool + Send + Sync,
        also: impl Fn(&mut lmql_storage::manifest::Manifest) + Send + Sync,
    ) -> Result<FlushStats> {
        self.flush_batch_inner(segments, Some((&admit, &also)))
            .await
    }

    async fn flush_batch_inner(
        &self,
        segments: Vec<Segment>,
        once: Option<(&Admit<'_>, &Also<'_>)>,
    ) -> Result<FlushStats> {
        if segments.is_empty() && once.is_none() {
            return Ok(FlushStats::default());
        }

        // One project per stored segment.
        let segments: Vec<Segment> = segments
            .into_iter()
            .flat_map(Segment::split_by_project)
            .collect();

        // Spans holding blob pins, released after the commit.
        let pinned: Vec<lmql_core::Span> = segments
            .iter()
            .flat_map(|s| s.spans.iter())
            .filter(|s| !lmql_storage::blobs::span_blob_keys(s).is_empty())
            .cloned()
            .collect();

        // Phase 1: Parallel serialization (CPU-bound) using rayon
        // Each segment is serialized independently
        let serialized: Vec<Result<SerializedSegment>> = segments
            .into_par_iter()
            .map(|segment| {
                let data = segment.serialize()?;
                let size_bytes = data.len();
                let storage_key = if once.is_some() {
                    attempt_key(&segment.metadata.storage_key())
                } else {
                    segment.metadata.storage_key()
                };
                let stats = lmql_storage::manifest::EntryStats::from_spans(&segment.spans);
                let footer_checksum = lmql_storage::segment::footer_checksum(&data);
                Ok(SerializedSegment {
                    footer_checksum,
                    data,
                    storage_key,
                    metadata: segment.metadata,
                    size_bytes,
                    stats,
                })
            })
            .collect();

        // Check for serialization errors and collect successful results
        let mut prepared = Vec::with_capacity(serialized.len());
        for result in serialized {
            prepared.push(result?);
        }

        // Phase 2: Parallel upload (IO-bound) using tokio
        let upload_futures: Vec<_> = prepared
            .into_iter()
            .map(|seg| {
                let storage = self.storage.clone();
                async move {
                    storage.put(&seg.storage_key, Bytes::from(seg.data)).await?;

                    Ok::<_, Error>(SegmentEntry {
                        id: seg.metadata.id,
                        storage_key: seg.storage_key,
                        created_at: seg.metadata.created_at,
                        span_count: seg.metadata.span_count,
                        min_timestamp: seg.metadata.min_timestamp,
                        max_timestamp: seg.metadata.max_timestamp,
                        size_bytes: seg.size_bytes,
                        projects: seg.metadata.projects,
                        checksum: seg.metadata.checksum,
                        tier: lmql_storage::StorageTier::Hot,
                        stats: Some(seg.stats),
                        footer_checksum: seg.footer_checksum,
                    })
                }
            })
            .collect();

        // Wait for all uploads to complete
        let upload_results = futures::future::join_all(upload_futures).await;

        // Collect successful uploads and aggregate stats
        let mut entries = Vec::with_capacity(upload_results.len());
        let mut total_spans = 0;
        let mut total_bytes = 0;

        for result in upload_results {
            let entry = result?;
            total_spans += entry.span_count;
            total_bytes += entry.size_bytes;
            entries.push(entry);
        }

        // Phase 3: Atomic manifest commit
        let (segment_count, manifest_version) = if let Some((admit, also)) = once {
            let mut added = std::collections::HashSet::new();
            let version = self
                .manifest
                .commit_edit(|m| {
                    added.clear();
                    // Judged against the manifest before this commit's edits.
                    let admitted: Vec<SegmentEntry> = entries
                        .iter()
                        .filter(|e| m.find_segment(e.id).is_none() && admit(m, e))
                        .cloned()
                        .collect();
                    for entry in admitted {
                        added.insert(entry.id);
                        m.add_segment(entry);
                    }
                    also(m);
                })
                .await?;
            for entry in entries.iter().filter(|e| !added.contains(&e.id)) {
                total_spans -= entry.span_count;
                total_bytes -= entry.size_bytes;
                if let Err(e) = self.storage.delete(&entry.storage_key).await {
                    tracing::warn!(key = %entry.storage_key, error = %e, "failed to delete duplicate segment upload");
                }
            }
            (added.len(), version)
        } else {
            let count = entries.len();
            (count, self.manifest.commit_segments(entries).await?)
        };
        self.unpin(&pinned).await;

        tracing::info!(
            segments = segment_count,
            spans = total_spans,
            bytes = total_bytes,
            manifest_version = manifest_version,
            "committed batch to manifest (parallel)"
        );

        Ok(FlushStats {
            segments: segment_count,
            spans: total_spans,
            bytes: total_bytes,
            manifest_version,
        })
    }

    /// Release the blob pins of spans whose segments are now committed (the
    /// manifest references their blobs from here on). A pin left behind by a
    /// failure only keeps its blob alive; it never makes data unreadable.
    async fn unpin(&self, spans: &[lmql_core::Span]) {
        if spans.is_empty() {
            return;
        }
        if let Err(e) = lmql_storage::blobs::unpin_spans(&*self.storage, spans).await {
            tracing::warn!(error = %e, "failed to release blob pins of flushed spans");
        }
    }

    /// Get the current manifest version
    pub async fn manifest_version(&self) -> u64 {
        self.manifest.current().await.version
    }

    /// Get the total number of segments in the manifest
    pub async fn segment_count(&self) -> usize {
        self.manifest.current().await.segment_count()
    }
}

/// Whether a segment may be committed, judged against the manifest it would
/// be committed to.
type Admit<'a> =
    dyn Fn(&lmql_storage::manifest::Manifest, &SegmentEntry) -> bool + Send + Sync + 'a;
/// Further edits made in the same commit.
type Also<'a> = dyn Fn(&mut lmql_storage::manifest::Manifest) + Send + Sync + 'a;

/// `segments/.../{id}.vortex` -> `segments/.../{id}.{attempt}.vortex`: a key
/// no other upload uses.
fn attempt_key(key: &str) -> String {
    let attempt = &uuid::Uuid::new_v4().simple().to_string()[..12];
    match key.rsplit_once('.') {
        Some((stem, ext)) => format!("{}.{}.{}", stem, attempt, ext),
        None => format!("{}.{}", key, attempt),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lmql_core::Span;
    use lmql_storage::MemoryBackend;

    async fn test_flusher() -> SegmentFlusher {
        let storage = Arc::new(MemoryBackend::new());
        let manifest = Arc::new(ManifestManager::new(storage.clone()).await.unwrap());
        SegmentFlusher::new(storage, manifest)
    }

    #[tokio::test]
    async fn test_flush_single_segment() {
        let flusher = test_flusher().await;

        let spans = vec![Span::new("op1", "project"), Span::new("op2", "project")];
        let segment = Segment::new(spans);

        let stats = flusher.flush(segment).await.unwrap();

        assert_eq!(stats.segments, 1);
        assert_eq!(stats.spans, 2);
        assert!(stats.bytes > 0);
        assert_eq!(stats.manifest_version, 1);
    }

    #[tokio::test]
    async fn test_flush_multiple_segments() {
        let flusher = test_flusher().await;

        // Flush first segment
        let segment1 = Segment::new(vec![Span::new("op1", "proj")]);
        flusher.flush(segment1).await.unwrap();

        // Flush second segment
        let segment2 = Segment::new(vec![Span::new("op2", "proj")]);
        let stats = flusher.flush(segment2).await.unwrap();

        assert_eq!(stats.manifest_version, 2);
        assert_eq!(flusher.segment_count().await, 2);
    }

    #[tokio::test]
    async fn test_flush_batch() {
        let flusher = test_flusher().await;

        let segments = vec![
            Segment::new(vec![Span::new("op1", "proj")]),
            Segment::new(vec![Span::new("op2", "proj")]),
            Segment::new(vec![Span::new("op3", "proj")]),
        ];

        let stats = flusher.flush_batch(segments).await.unwrap();

        assert_eq!(stats.segments, 3);
        assert_eq!(stats.spans, 3);
        assert_eq!(stats.manifest_version, 1); // Single atomic commit
        assert_eq!(flusher.segment_count().await, 3);
    }

    #[tokio::test]
    async fn test_flush_empty_batch() {
        let flusher = test_flusher().await;

        let stats = flusher.flush_batch(vec![]).await.unwrap();

        assert_eq!(stats.segments, 0);
        assert_eq!(stats.spans, 0);
        assert_eq!(stats.manifest_version, 0);
    }
}
