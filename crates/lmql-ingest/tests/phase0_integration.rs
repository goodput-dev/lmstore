//! Phase 0 Integration Tests
//!
//! These tests verify the complete end-to-end flow:
//! Spans → WAL → Segments → Object Storage → Indexed by trace_id
//!
//! Segments are written in format v2 (Vortex), one project per segment, under
//! `segments/{project_hash}/YYYY/MM/DD/{id}.vortex`.

use lmql_core::{Config, Span, TraceId};
use lmql_index::TraceIndex;
use lmql_ingest::{IngestPipeline, Wal};
use lmql_storage::{ManifestManager, MemoryBackend, ObjectStorage};
use std::sync::Arc;
use tempfile::TempDir;

/// Helper to create a test pipeline with all components
async fn create_test_pipeline(
    temp: &TempDir,
) -> (IngestPipeline, Arc<TraceIndex>, Arc<dyn ObjectStorage>) {
    let wal = Arc::new(Wal::open(temp.path().join("wal")).unwrap());
    let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
    let trace_index = Arc::new(TraceIndex::new());

    let mut config = Config::default();
    config.ingest.max_batch_size = 1000; // High threshold to control flushing

    let pipeline = IngestPipeline::new(wal, storage.clone(), trace_index.clone(), Arc::new(config))
        .await
        .unwrap();

    (pipeline, trace_index, storage)
}

#[tokio::test]
async fn test_phase0_complete_flow() {
    let temp = TempDir::new().unwrap();
    let (mut pipeline, trace_index, storage) = create_test_pipeline(&temp).await;

    // Create 100 spans with various traces
    let mut spans = Vec::with_capacity(100);
    let mut trace_ids = Vec::new();

    for i in 0..100 {
        let span = Span::new(format!("operation.{}", i % 10), "test-project")
            .with_attribute("index", i as i64);
        trace_ids.push(span.trace_id());
        spans.push(span);
    }

    // Ingest all spans
    let result = pipeline.ingest(spans).await.unwrap();

    assert_eq!(result.validation_stats.valid, 100);
    assert_eq!(result.validation_stats.rejected, 0);

    // Force flush to ensure segment is written
    let flush_stats = pipeline.flush().await.unwrap();
    assert!(flush_stats.is_some());

    let stats = flush_stats.unwrap();
    assert_eq!(stats.spans, 100);
    assert!(stats.bytes > 0);

    // Verify all traces are indexed
    for trace_id in &trace_ids {
        let locations = trace_index.lookup(*trace_id).unwrap();
        assert!(
            locations.is_some(),
            "trace_id {:?} not found in index",
            trace_id
        );
    }

    // Verify manifest has the segment
    let manifest = ManifestManager::new(storage.clone()).await.unwrap();
    let current = manifest.current().await;
    assert_eq!(current.segment_count(), 1);
    assert_eq!(current.total_span_count(), 100);

    // Verify segment data in storage (v2 layout and format)
    let segment_key = &current.segments()[0].storage_key;
    assert!(
        segment_key.starts_with(&lmql_storage::segment::project_segment_prefix(
            "test-project"
        )),
        "{}",
        segment_key
    );
    assert!(segment_key.ends_with(".vortex"), "{}", segment_key);
    let segment_data = storage.get(segment_key).await.unwrap();
    assert!(!segment_data.is_empty());
    assert_eq!(
        lmql_storage::segment::SegmentFormat::detect(&segment_data),
        lmql_storage::segment::SegmentFormat::V2Vortex
    );

    // Verify segment can be deserialized and verified
    let segment = lmql_storage::Segment::deserialize(&segment_data).unwrap();
    assert_eq!(segment.spans.len(), 100);
    segment.verify().unwrap(); // Checksum verification
}

#[tokio::test]
async fn test_crash_recovery() {
    let temp = TempDir::new().unwrap();
    let wal_path = temp.path().join("wal");
    let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());

    // Phase 1: Ingest spans but don't flush
    let trace_ids: Vec<TraceId>;
    {
        let wal = Arc::new(Wal::open(&wal_path).unwrap());
        let trace_index = Arc::new(TraceIndex::new());

        let mut config = Config::default();
        config.ingest.max_batch_size = 1000; // High threshold to prevent auto-flush

        let mut pipeline =
            IngestPipeline::new(wal.clone(), storage.clone(), trace_index, Arc::new(config))
                .await
                .unwrap();

        // Ingest 50 spans
        let spans: Vec<Span> = (0..50)
            .map(|i| Span::new(format!("op.{}", i), "project"))
            .collect();
        trace_ids = spans.iter().map(|s| s.trace_id()).collect();

        pipeline.ingest(spans).await.unwrap();

        // Don't flush - simulate crash
        assert!(pipeline.has_pending());
    }

    // Phase 2: Recover from WAL
    {
        let wal = Arc::new(Wal::open(&wal_path).unwrap());
        let trace_index = Arc::new(TraceIndex::new());

        let mut config = Config::default();
        config.ingest.max_batch_size = 1000;

        let mut pipeline =
            IngestPipeline::new(wal, storage.clone(), trace_index.clone(), Arc::new(config))
                .await
                .unwrap();

        // Recover should find the unflushed spans
        let result = pipeline.recover().await.unwrap();
        assert_eq!(result.spans_recovered, 50);
        assert!(result.flush_stats.is_some());

        // Verify all traces are now indexed
        for trace_id in &trace_ids {
            let locations = trace_index.lookup(*trace_id).unwrap();
            assert!(locations.is_some(), "trace_id {:?} not recovered", trace_id);
        }

        // Verify WAL is now empty (truncated after flush)
        assert!(!pipeline.has_pending());
    }
}

#[tokio::test]
async fn test_one_segment_per_project() {
    let temp = TempDir::new().unwrap();
    let (mut pipeline, trace_index, storage) = create_test_pipeline(&temp).await;

    let spans: Vec<Span> = (0..60)
        .map(|i| Span::new(format!("op.{}", i), ["a", "b", "c"][i % 3]))
        .collect();
    let by_trace: Vec<(TraceId, String)> = spans
        .iter()
        .map(|s| (s.trace_id(), s.project.clone()))
        .collect();
    pipeline.ingest(spans).await.unwrap();
    pipeline.flush().await.unwrap();

    let manifest = ManifestManager::new(storage.clone()).await.unwrap();
    let current = manifest.current().await;
    assert_eq!(current.segment_count(), 3);
    for entry in current.segments() {
        assert_eq!(entry.projects.len(), 1);
        assert_eq!(entry.span_count, 20);
        assert!(entry
            .storage_key
            .starts_with(&lmql_storage::segment::project_segment_prefix(
                &entry.projects[0]
            )));
    }

    // Every trace points at the segment of its own project.
    for (trace_id, project) in by_trace {
        let locations = trace_index.lookup(trace_id).unwrap().unwrap();
        assert_eq!(locations.len(), 1);
        let entry = current
            .segments()
            .iter()
            .find(|e| e.id.to_string() == locations[0].segment_id)
            .unwrap();
        assert_eq!(entry.projects, vec![project]);
    }
}

#[tokio::test]
async fn test_segment_integrity() {
    let temp = TempDir::new().unwrap();
    let (mut pipeline, _, storage) = create_test_pipeline(&temp).await;

    // Ingest spans
    let spans: Vec<Span> = (0..50)
        .map(|i| Span::new(format!("op.{}", i), "project"))
        .collect();
    pipeline.ingest(spans).await.unwrap();
    pipeline.flush().await.unwrap();

    // Get segment from storage
    let manifest = ManifestManager::new(storage.clone()).await.unwrap();
    let current = manifest.current().await;
    let segment_entry = &current.segments()[0];

    // Verify checksum in manifest
    assert!(!segment_entry.checksum.is_empty());

    // Load and verify segment
    let data = storage.get(&segment_entry.storage_key).await.unwrap();
    let segment = lmql_storage::Segment::deserialize(&data).unwrap();

    // Checksum should match
    assert_eq!(segment.metadata.checksum, segment_entry.checksum);

    // Explicit verify should pass
    segment.verify().unwrap();
}

#[tokio::test]
async fn test_multiple_segments() {
    let temp = TempDir::new().unwrap();
    let wal = Arc::new(Wal::open(temp.path().join("wal")).unwrap());
    let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
    let trace_index = Arc::new(TraceIndex::new());

    let mut config = Config::default();
    config.ingest.max_batch_size = 25; // Small batches to create multiple segments

    let mut pipeline =
        IngestPipeline::new(wal, storage.clone(), trace_index.clone(), Arc::new(config))
            .await
            .unwrap();

    // Ingest 100 spans in multiple batches
    for batch in 0..4 {
        let spans: Vec<Span> = (0..25)
            .map(|i| Span::new(format!("batch{}.op{}", batch, i), "project"))
            .collect();
        pipeline.ingest(spans).await.unwrap();
    }

    // Flush any remaining
    pipeline.flush().await.ok();

    // Check manifest has multiple segments
    let manifest = ManifestManager::new(storage.clone()).await.unwrap();
    let current = manifest.current().await;

    assert!(current.segment_count() >= 3, "expected multiple segments");
    assert_eq!(current.total_span_count(), 100);

    // Verify stats
    let stats = pipeline.stats();
    assert_eq!(stats.spans_received, 100);
    assert_eq!(stats.spans_valid, 100);
}

#[tokio::test]
async fn test_validation_rejection() {
    let temp = TempDir::new().unwrap();
    let (mut pipeline, _, _) = create_test_pipeline(&temp).await;

    // Mix of valid and invalid spans
    let valid = Span::new("valid.operation", "project");
    let mut invalid = Span::new("invalid.operation", "project");
    invalid.project = "".to_string(); // Empty project is invalid

    let result = pipeline.ingest(vec![valid, invalid]).await.unwrap();

    assert_eq!(result.validation_stats.total, 2);
    assert_eq!(result.validation_stats.valid, 1);
    assert_eq!(result.validation_stats.rejected, 1);
}

#[tokio::test]
async fn test_index_persistence() {
    let temp = TempDir::new().unwrap();
    let trace_id: TraceId;

    // Create persistent index
    let index_path = temp.path().join("trace_index");

    // Phase 1: Insert and flush
    {
        let wal = Arc::new(Wal::open(temp.path().join("wal")).unwrap());
        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let trace_index = Arc::new(TraceIndex::with_persistence(&index_path).unwrap());

        let mut config = Config::default();
        config.ingest.max_batch_size = 10;

        let mut pipeline = IngestPipeline::new(wal, storage, trace_index.clone(), Arc::new(config))
            .await
            .unwrap();

        let span = Span::new("test.op", "project");
        trace_id = span.trace_id();

        pipeline.ingest(vec![span]).await.unwrap();
        pipeline.flush().await.unwrap();
        pipeline.flush_index().unwrap();
    }

    // Phase 2: Verify persistence
    {
        let trace_index = TraceIndex::with_persistence(&index_path).unwrap();
        let locations = trace_index.lookup(trace_id).unwrap();
        assert!(locations.is_some(), "trace should be persisted in index");
    }
}
