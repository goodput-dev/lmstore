//! Ingest pipeline orchestrator
//!
//! Orchestrates the full ingest flow: receive → validate → WAL → build → flush → index
//! Uses rayon for parallel index preparation.

use lmql_core::{Config, Result, Span};
use lmql_index::{NumericRangeIndex, TimeBucket, TraceIndex, TraceLocation};
use lmql_storage::{ManifestManager, ObjectStorage};
use rayon::prelude::*;
use std::sync::Arc;
use tracing::instrument;

use crate::builder::{BuildResult, SegmentBuilder};
use crate::flusher::{FlushStats, SegmentFlusher};
use crate::validator::{SpanValidator, ValidationStats};
use crate::wal::Wal;

/// Pipeline statistics
#[derive(Debug, Default, Clone)]
pub struct PipelineStats {
    /// Total spans received
    pub spans_received: u64,
    /// Spans that passed validation
    pub spans_valid: u64,
    /// Spans rejected by validation
    pub spans_rejected: u64,
    /// Segments created
    pub segments_created: u64,
    /// Total bytes written to storage
    pub bytes_written: u64,
}

/// Configuration for the ingest pipeline
#[derive(Clone)]
pub struct PipelineConfig {
    /// Maximum spans to buffer before flushing
    pub flush_threshold: usize,
    /// Whether to use strict validation
    pub strict_validation: bool,
    /// Inline media (`lmql.media` entries with `data_base64`) larger than
    /// this many bytes is moved to blob storage at ingest.
    pub inline_media_threshold: usize,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            flush_threshold: 10_000,
            strict_validation: false,
            inline_media_threshold: lmql_storage::blobs::DEFAULT_INLINE_MEDIA_THRESHOLD,
        }
    }
}

/// The ingest pipeline orchestrates the full span ingestion flow
pub struct IngestPipeline {
    /// WAL for durability
    wal: Arc<Wal>,

    /// Span validator
    validator: SpanValidator,

    /// Segment builder
    builder: SegmentBuilder,

    /// Segment flusher
    flusher: SegmentFlusher,

    /// Trace index for lookups
    trace_index: Arc<TraceIndex>,

    /// Numeric range index for duration queries (optional)
    duration_index: Option<Arc<NumericRangeIndex>>,

    /// Time bucket configuration
    time_bucket: TimeBucket,

    /// Pipeline statistics
    stats: PipelineStats,

    /// Object storage for media blobs offloaded from inline payloads
    blob_storage: Arc<dyn ObjectStorage>,

    /// Inline media size above which payloads are offloaded
    inline_media_threshold: usize,
}

impl IngestPipeline {
    /// Create a new ingest pipeline
    pub async fn new(
        wal: Arc<Wal>,
        storage: Arc<dyn ObjectStorage>,
        trace_index: Arc<TraceIndex>,
        config: Arc<Config>,
    ) -> Result<Self> {
        let manifest = Arc::new(ManifestManager::new(storage.clone()).await?);
        let blob_storage = storage.clone();
        let flusher = SegmentFlusher::new(storage, manifest);
        let builder = SegmentBuilder::new(wal.clone(), config.clone());

        let validator = SpanValidator::new();
        let time_bucket = TimeBucket::default();

        Ok(Self {
            wal,
            validator,
            builder,
            flusher,
            trace_index,
            duration_index: None,
            time_bucket,
            stats: PipelineStats::default(),
            blob_storage,
            inline_media_threshold: PipelineConfig::default().inline_media_threshold,
        })
    }

    /// Create a pipeline with custom configuration
    pub async fn with_config(
        wal: Arc<Wal>,
        storage: Arc<dyn ObjectStorage>,
        trace_index: Arc<TraceIndex>,
        config: Arc<Config>,
        pipeline_config: PipelineConfig,
    ) -> Result<Self> {
        let manifest = Arc::new(ManifestManager::new(storage.clone()).await?);
        let blob_storage = storage.clone();
        let flusher = SegmentFlusher::new(storage, manifest);
        let builder = SegmentBuilder::new(wal.clone(), config.clone());

        let validator = if pipeline_config.strict_validation {
            SpanValidator::strict()
        } else {
            SpanValidator::new()
        };

        let time_bucket = TimeBucket::default();

        Ok(Self {
            wal,
            validator,
            builder,
            flusher,
            trace_index,
            duration_index: None,
            time_bucket,
            stats: PipelineStats::default(),
            blob_storage,
            inline_media_threshold: pipeline_config.inline_media_threshold,
        })
    }

    /// Set the duration index for numeric range queries
    pub fn with_duration_index(mut self, index: Arc<NumericRangeIndex>) -> Self {
        self.duration_index = Some(index);
        self
    }

    /// Get the duration index (if configured)
    pub fn duration_index(&self) -> Option<&Arc<NumericRangeIndex>> {
        self.duration_index.as_ref()
    }

    /// Ingest a batch of spans
    ///
    /// This is the main entry point for span ingestion:
    /// 1. Validate spans
    /// 2. Write to WAL
    /// 3. Add to segment builder
    /// 4. Flush segment if threshold reached
    /// 5. Update indexes
    #[instrument(skip(self, spans), fields(count = spans.len()))]
    pub async fn ingest(&mut self, spans: Vec<Span>) -> Result<IngestResult> {
        if spans.is_empty() {
            return Ok(IngestResult::default());
        }

        self.stats.spans_received += spans.len() as u64;

        // Step 1: Validate
        let (valid_spans, validation_stats) = self.validator.validate_batch(spans);
        self.stats.spans_valid += validation_stats.valid as u64;
        self.stats.spans_rejected += validation_stats.rejected as u64;

        if valid_spans.is_empty() {
            return Ok(IngestResult {
                validation_stats,
                ..Default::default()
            });
        }

        // Step 1b: Move large inline media payloads to blob storage so that
        // neither the WAL nor segments carry media bytes.
        let mut valid_spans = valid_spans;
        lmql_storage::blobs::offload_inline_media_batch(
            &*self.blob_storage,
            &mut valid_spans,
            self.inline_media_threshold,
        )
        .await?;

        // Step 2: Write to WAL. If that fails the spans are dropped, so
        // release their blob pins.
        let wal_seq = match self.wal.append(&valid_spans) {
            Ok(seq) => seq,
            Err(e) => {
                let _ = lmql_storage::blobs::unpin_spans(&*self.blob_storage, &valid_spans).await;
                return Err(e);
            }
        };

        // Step 3: Add to segment builder
        let build_result = self.builder.add_spans(valid_spans, wal_seq);

        // Step 4: Flush if threshold reached
        let flush_stats = if let Some(build_result) = build_result {
            self.flush_and_index(build_result).await?
        } else {
            None
        };

        Ok(IngestResult {
            validation_stats,
            wal_sequence: wal_seq,
            flush_stats,
        })
    }

    /// Force flush any pending spans
    #[instrument(skip(self))]
    pub async fn flush(&mut self) -> Result<Option<FlushStats>> {
        let build_result = self.builder.build_if_pending();

        if let Some(result) = build_result {
            self.flush_and_index(result).await
        } else {
            Ok(None)
        }
    }

    /// Internal: flush segment and update indexes
    ///
    /// Uses rayon to prepare index entries in parallel, then batch inserts them.
    async fn flush_and_index(&mut self, build_result: BuildResult) -> Result<Option<FlushStats>> {
        let segment = match build_result.segment {
            Some(s) => s,
            None => return Ok(None),
        };
        let wal_end_seq = build_result.wal_end_seq;

        // One project per stored segment (v2 layout); index each part under
        // the id it is stored with.
        let segments = segment.split_by_project();

        for segment in &segments {
            let segment_id = segment.metadata.id.to_string();

            // Prepare index entries in parallel using rayon
            // Each span -> (trace_id, TraceLocation)
            let time_bucket = &self.time_bucket;
            let index_entries: Vec<_> = segment
                .spans
                .par_iter()
                .map(|span| {
                    let bucket = time_bucket.bucket_for(span.start_time);
                    let location = TraceLocation::new(&segment_id, bucket);
                    (span.trace_id(), location)
                })
                .collect();

            // Batch insert all index entries at once
            self.trace_index
                .insert_segment(&segment_id, index_entries)?;

            // Update duration index if configured
            if let Some(duration_index) = &self.duration_index {
                if let (Some(min_ns), Some(max_ns)) =
                    (segment.stats.duration_min_ns, segment.stats.duration_max_ns)
                {
                    duration_index.insert(&segment_id, min_ns, max_ns, segment.spans.len())?;
                }
            }
        }

        // Flush to storage (one atomic manifest commit)
        let flush_stats = self.flusher.flush_batch(segments).await?;
        self.stats.segments_created += flush_stats.segments as u64;
        self.stats.bytes_written += flush_stats.bytes as u64;

        // Truncate WAL up to the flushed sequence
        if let Some(seq) = wal_end_seq {
            self.wal.truncate(seq)?;
        }

        Ok(Some(flush_stats))
    }

    /// Recover from WAL after a crash/restart
    #[instrument(skip(self))]
    pub async fn recover(&mut self) -> Result<RecoveryResult> {
        // Recover spans from WAL into builder
        let recovery_stats = self.builder.recover()?;

        // If we have pending spans, flush them
        let flush_stats = self.flush().await?;

        Ok(RecoveryResult {
            wal_entries: recovery_stats.entries,
            spans_recovered: recovery_stats.spans,
            flush_stats,
        })
    }

    /// Get pipeline statistics
    pub fn stats(&self) -> &PipelineStats {
        &self.stats
    }

    /// Get the number of pending spans (not yet flushed)
    pub fn pending_span_count(&self) -> usize {
        self.builder.pending_span_count()
    }

    /// Check if there are pending spans
    pub fn has_pending(&self) -> bool {
        self.builder.has_pending()
    }

    /// Flush the trace index to disk
    pub fn flush_index(&self) -> Result<()> {
        self.trace_index.flush()
    }
}

/// Result of an ingest operation
#[derive(Debug, Default)]
pub struct IngestResult {
    /// Validation statistics
    pub validation_stats: ValidationStats,
    /// WAL sequence number
    pub wal_sequence: u64,
    /// Flush statistics (if a segment was flushed)
    pub flush_stats: Option<FlushStats>,
}

/// Result of recovery operation
#[derive(Debug)]
pub struct RecoveryResult {
    /// Number of WAL entries recovered
    pub wal_entries: usize,
    /// Total spans recovered
    pub spans_recovered: usize,
    /// Flush statistics (if recovery triggered a flush)
    pub flush_stats: Option<FlushStats>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use lmql_storage::MemoryBackend;
    use tempfile::TempDir;

    async fn test_pipeline() -> (IngestPipeline, TempDir) {
        let temp = TempDir::new().unwrap();
        let wal = Arc::new(Wal::open(temp.path().join("wal")).unwrap());
        let storage = Arc::new(MemoryBackend::new());
        let trace_index = Arc::new(TraceIndex::new());

        let mut config = Config::default();
        config.ingest.max_batch_size = 5; // Small for testing

        let pipeline = IngestPipeline::new(wal, storage, trace_index, Arc::new(config))
            .await
            .unwrap();

        (pipeline, temp)
    }

    #[tokio::test]
    async fn test_ingest_small_batch() {
        let (mut pipeline, _temp) = test_pipeline().await;

        let spans = vec![Span::new("op1", "project"), Span::new("op2", "project")];

        let result = pipeline.ingest(spans).await.unwrap();

        assert_eq!(result.validation_stats.valid, 2);
        assert_eq!(result.wal_sequence, 1);
        assert!(result.flush_stats.is_none()); // Below threshold
        assert_eq!(pipeline.pending_span_count(), 2);
    }

    #[tokio::test]
    async fn test_ingest_triggers_flush() {
        let (mut pipeline, _temp) = test_pipeline().await;

        // Threshold is 5, so 6 spans should trigger a flush
        let spans: Vec<Span> = (0..6)
            .map(|i| Span::new(format!("op{}", i), "project"))
            .collect();

        let result = pipeline.ingest(spans).await.unwrap();

        assert!(result.flush_stats.is_some());
        let stats = result.flush_stats.unwrap();
        assert_eq!(stats.spans, 6);
        assert_eq!(pipeline.pending_span_count(), 0);
    }

    #[tokio::test]
    async fn test_manual_flush() {
        let (mut pipeline, _temp) = test_pipeline().await;

        let spans = vec![Span::new("op1", "project")];
        pipeline.ingest(spans).await.unwrap();

        assert_eq!(pipeline.pending_span_count(), 1);

        let stats = pipeline.flush().await.unwrap();
        assert!(stats.is_some());
        assert_eq!(pipeline.pending_span_count(), 0);
    }

    #[tokio::test]
    async fn test_index_updated() {
        let temp = TempDir::new().unwrap();
        let wal = Arc::new(Wal::open(temp.path().join("wal")).unwrap());
        let storage = Arc::new(MemoryBackend::new());
        let trace_index = Arc::new(TraceIndex::new());

        let mut config = Config::default();
        config.ingest.max_batch_size = 1; // Flush every span

        let mut pipeline = IngestPipeline::new(wal, storage, trace_index.clone(), Arc::new(config))
            .await
            .unwrap();

        let span = Span::new("op1", "project");
        let trace_id = span.trace_id();

        pipeline.ingest(vec![span]).await.unwrap();

        // Index should have the trace
        let locations = trace_index.lookup(trace_id).unwrap();
        assert!(locations.is_some());
        assert_eq!(locations.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn test_inline_media_moved_to_blob_storage() {
        use lmql_storage::media::{span_media, MEDIA_ATTRIBUTE};
        use lmql_storage::{ObjectStorage, Segment};

        let temp = TempDir::new().unwrap();
        let wal = Arc::new(Wal::open(temp.path().join("wal")).unwrap());
        let storage = Arc::new(MemoryBackend::new());
        let trace_index = Arc::new(TraceIndex::new());
        let mut config = Config::default();
        config.ingest.max_batch_size = 1;
        let mut pipeline = IngestPipeline::with_config(
            wal,
            storage.clone(),
            trace_index,
            Arc::new(config),
            PipelineConfig {
                inline_media_threshold: 1024,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // "QUFB" is base64 for "AAA": 3000 bytes of payload.
        let payload = "QUFB".repeat(1000);
        let media = format!(
            r#"[{{"direction":"input","mime":"image/png","data_base64":"{}"}}]"#,
            payload
        );
        let span = Span::new("vision", "proj").with_attribute(MEDIA_ATTRIBUTE, media);
        pipeline.ingest(vec![span]).await.unwrap();

        let blob_prefix = lmql_storage::blobs::project_blob_prefix("proj");
        let blobs = storage.list(&blob_prefix).await.unwrap();
        assert_eq!(blobs.len(), 1);
        assert_eq!(storage.get(&blobs[0]).await.unwrap().len(), 3000);

        // The stored segment references the blob and carries no payload.
        let segments = storage.list("segments/").await.unwrap();
        assert_eq!(segments.len(), 1);
        let segment = Segment::deserialize(&storage.get(&segments[0]).await.unwrap()).unwrap();
        let refs = span_media(&segment.spans[0]);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].blob_key.as_deref(), Some(blobs[0].as_str()));
        assert_eq!(refs[0].size_bytes, Some(3000));
        assert!(refs[0].data_base64.is_none());
    }

    /// A span whose blob was offloaded but which still sits in the WAL (not
    /// flushed) keeps its blob through blob GC however old the blob is, also
    /// across a restart; after the flush the segment references it.
    #[tokio::test]
    async fn blob_of_span_held_in_wal_survives_gc() {
        use lmql_storage::media::MEDIA_ATTRIBUTE;
        use lmql_storage::retention::{gc_blobs, BlobGcOptions};
        use lmql_storage::{ManifestManager, ObjectStorage};

        let temp = TempDir::new().unwrap();
        let wal_path = temp.path().join("wal");
        let storage = Arc::new(MemoryBackend::new());
        let make = |wal: Arc<Wal>| {
            let storage = storage.clone();
            async move {
                let mut config = Config::default();
                config.ingest.max_batch_size = 1000; // never flush on its own
                IngestPipeline::with_config(
                    wal,
                    storage,
                    Arc::new(TraceIndex::new()),
                    Arc::new(config),
                    PipelineConfig {
                        inline_media_threshold: 1024,
                        ..Default::default()
                    },
                )
                .await
                .unwrap()
            }
        };

        let payload = "QUFB".repeat(1000);
        let media = format!(
            r#"[{{"direction":"input","mime":"image/png","data_base64":"{}"}}]"#,
            payload
        );
        {
            let mut pipeline = make(Arc::new(Wal::open(&wal_path).unwrap())).await;
            pipeline
                .ingest(vec![
                    Span::new("vision", "proj").with_attribute(MEDIA_ATTRIBUTE, media)
                ])
                .await
                .unwrap();
            // Dropped without flushing: the span lives only in the WAL.
        }
        let blob_prefix = lmql_storage::blobs::project_blob_prefix("proj");
        let blobs = storage.list(&blob_prefix).await.unwrap();
        assert_eq!(blobs.len(), 1);
        assert!(storage.list("segments/").await.unwrap().is_empty());

        // The blob is a week old and no segment references it.
        let week_ago = chrono::Utc::now() - chrono::Duration::days(7);
        storage.set_last_modified(&blobs[0], week_ago);
        let manifest = ManifestManager::new(storage.clone()).await.unwrap();
        let report = gc_blobs(storage.clone(), &manifest, &BlobGcOptions::default())
            .await
            .unwrap();
        assert!(report.entries.is_empty(), "{:?}", report.entries);
        assert_eq!(report.kept_pinned, 1);
        assert!(storage.exists(&blobs[0]).await.unwrap());

        // Restart: WAL recovery flushes the span; the pin is released and
        // the committed segment now references the blob.
        let mut pipeline = make(Arc::new(Wal::open(&wal_path).unwrap())).await;
        pipeline.recover().await.unwrap();
        assert_eq!(storage.list("segments/").await.unwrap().len(), 1);
        assert!(storage
            .list(lmql_storage::blobs::PIN_PREFIX)
            .await
            .unwrap()
            .is_empty());
        storage.set_last_modified(&blobs[0], week_ago);
        let report = gc_blobs(storage.clone(), &manifest, &BlobGcOptions::default())
            .await
            .unwrap();
        assert!(report.entries.is_empty());
        assert_eq!(report.referenced, 1);
        assert!(storage.exists(&blobs[0]).await.unwrap());
    }

    #[tokio::test]
    async fn test_validation_rejects_invalid() {
        let (mut pipeline, _temp) = test_pipeline().await;

        let mut invalid_span = Span::new("op1", "project");
        invalid_span.project = "".to_string(); // Invalid: empty project

        let result = pipeline.ingest(vec![invalid_span]).await.unwrap();

        assert_eq!(result.validation_stats.rejected, 1);
        assert_eq!(result.validation_stats.valid, 0);
    }

    #[tokio::test]
    async fn test_recovery() {
        let temp = TempDir::new().unwrap();
        let wal_path = temp.path().join("wal");

        // Write spans to WAL without flushing
        {
            let wal = Arc::new(Wal::open(&wal_path).unwrap());
            wal.append(&[Span::new("op1", "proj")]).unwrap();
            wal.append(&[Span::new("op2", "proj")]).unwrap();
            wal.flush().unwrap();
        }

        // Create new pipeline and recover
        let wal = Arc::new(Wal::open(&wal_path).unwrap());
        let storage = Arc::new(MemoryBackend::new());
        let trace_index = Arc::new(TraceIndex::new());

        let mut config = Config::default();
        config.ingest.max_batch_size = 100;

        let mut pipeline = IngestPipeline::new(wal, storage, trace_index.clone(), Arc::new(config))
            .await
            .unwrap();

        let result = pipeline.recover().await.unwrap();

        assert_eq!(result.wal_entries, 2);
        assert_eq!(result.spans_recovered, 2);
        assert!(result.flush_stats.is_some());
    }
}
