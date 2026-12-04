//! Segment builder for batching spans from WAL
//!
//! Collects spans from the WAL and builds segments when thresholds are met.

use lmql_core::{Config, Result, Span};
use lmql_storage::Segment;
use std::sync::Arc;
use tracing::instrument;

use crate::wal::Wal;

/// Segment builder that batches spans from WAL
pub struct SegmentBuilder {
    /// Reference to the WAL
    wal: Arc<Wal>,

    /// Configuration
    config: Arc<Config>,

    /// Current batch of spans
    current_batch: Vec<Span>,

    /// WAL sequence number of first span in batch
    batch_start_seq: Option<u64>,

    /// WAL sequence number of last span in batch
    batch_end_seq: Option<u64>,

    /// Estimated size of current batch in bytes
    estimated_size: usize,
}

impl SegmentBuilder {
    /// Create a new segment builder
    pub fn new(wal: Arc<Wal>, config: Arc<Config>) -> Self {
        Self {
            wal,
            config,
            current_batch: Vec::new(),
            batch_start_seq: None,
            batch_end_seq: None,
            estimated_size: 0,
        }
    }

    /// Add spans to the current batch
    ///
    /// Returns a segment if the batch is ready to flush.
    #[instrument(skip(self, spans), fields(count = spans.len()))]
    pub fn add_spans(&mut self, spans: Vec<Span>, wal_seq: u64) -> Option<BuildResult> {
        if spans.is_empty() {
            return None;
        }

        // Track WAL sequence
        if self.batch_start_seq.is_none() {
            self.batch_start_seq = Some(wal_seq);
        }
        self.batch_end_seq = Some(wal_seq);

        // Estimate size (rough: ~500 bytes per span)
        self.estimated_size += spans.len() * 500;

        // Add to batch
        self.current_batch.extend(spans);

        // Check if we should build a segment
        if self.should_flush() {
            Some(self.build())
        } else {
            None
        }
    }

    /// Check if the current batch should be flushed
    fn should_flush(&self) -> bool {
        // Flush if batch size exceeds max
        if self.current_batch.len() >= self.config.ingest.max_batch_size {
            return true;
        }

        // Flush if estimated size exceeds max segment size
        if self.estimated_size >= self.config.storage.max_segment_size_bytes {
            return true;
        }

        false
    }

    /// Force build a segment from current batch
    #[instrument(skip(self))]
    pub fn build(&mut self) -> BuildResult {
        let spans = std::mem::take(&mut self.current_batch);
        let start_seq = self.batch_start_seq.take();
        let end_seq = self.batch_end_seq.take();
        self.estimated_size = 0;

        if spans.is_empty() {
            return BuildResult {
                segment: None,
                wal_start_seq: None,
                wal_end_seq: None,
                span_count: 0,
            };
        }

        let span_count = spans.len();
        let segment = Segment::new(spans);

        tracing::info!(
            segment_id = %segment.metadata.id,
            span_count = span_count,
            wal_seq_range = ?start_seq.zip(end_seq),
            "built segment"
        );

        BuildResult {
            segment: Some(segment),
            wal_start_seq: start_seq,
            wal_end_seq: end_seq,
            span_count,
        }
    }

    /// Build a segment if there are any pending spans
    pub fn build_if_pending(&mut self) -> Option<BuildResult> {
        if self.current_batch.is_empty() {
            None
        } else {
            Some(self.build())
        }
    }

    /// Recover spans from WAL and rebuild batch
    #[instrument(skip(self))]
    pub fn recover(&mut self) -> Result<RecoveryStats> {
        let entries = self.wal.recover()?;
        let mut stats = RecoveryStats::default();

        for (seq, spans) in entries {
            stats.entries += 1;
            stats.spans += spans.len();

            if self.batch_start_seq.is_none() {
                self.batch_start_seq = Some(seq);
            }
            self.batch_end_seq = Some(seq);
            self.estimated_size += spans.len() * 500;
            self.current_batch.extend(spans);
        }

        tracing::info!(
            entries = stats.entries,
            spans = stats.spans,
            "recovered from WAL"
        );

        Ok(stats)
    }

    /// Get the number of spans in the current batch
    pub fn pending_span_count(&self) -> usize {
        self.current_batch.len()
    }

    /// Get the estimated size of the current batch
    pub fn pending_size(&self) -> usize {
        self.estimated_size
    }

    /// Check if there are pending spans
    pub fn has_pending(&self) -> bool {
        !self.current_batch.is_empty()
    }

    /// Get the WAL sequence range for pending spans
    pub fn pending_wal_range(&self) -> Option<(u64, u64)> {
        self.batch_start_seq.zip(self.batch_end_seq)
    }
}

/// Result of building a segment
#[derive(Debug)]
pub struct BuildResult {
    /// The built segment (None if batch was empty)
    pub segment: Option<Segment>,

    /// WAL sequence number of first span
    pub wal_start_seq: Option<u64>,

    /// WAL sequence number of last span
    pub wal_end_seq: Option<u64>,

    /// Number of spans in the segment
    pub span_count: usize,
}

/// Statistics from WAL recovery
#[derive(Debug, Default)]
pub struct RecoveryStats {
    /// Number of WAL entries recovered
    pub entries: usize,

    /// Total spans recovered
    pub spans: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn test_config() -> Config {
        let mut config = Config::default();
        config.ingest.max_batch_size = 10; // Small for testing
        config.storage.max_segment_size_bytes = 10000;
        config
    }

    #[test]
    fn test_add_spans_no_flush() {
        let temp = TempDir::new().unwrap();
        let wal = Arc::new(Wal::open(temp.path().join("wal")).unwrap());
        let config = Arc::new(test_config());

        let mut builder = SegmentBuilder::new(wal, config);

        // Add fewer spans than threshold
        let spans: Vec<Span> = (0..5)
            .map(|i| Span::new(format!("op{}", i), "proj"))
            .collect();
        let result = builder.add_spans(spans, 1);

        assert!(result.is_none());
        assert_eq!(builder.pending_span_count(), 5);
    }

    #[test]
    fn test_add_spans_triggers_flush() {
        let temp = TempDir::new().unwrap();
        let wal = Arc::new(Wal::open(temp.path().join("wal")).unwrap());
        let config = Arc::new(test_config());

        let mut builder = SegmentBuilder::new(wal, config);

        // Add more spans than threshold (10)
        let spans: Vec<Span> = (0..15)
            .map(|i| Span::new(format!("op{}", i), "proj"))
            .collect();
        let result = builder.add_spans(spans, 1);

        assert!(result.is_some());
        let build_result = result.unwrap();
        assert!(build_result.segment.is_some());
        assert_eq!(build_result.span_count, 15);
        assert_eq!(builder.pending_span_count(), 0);
    }

    #[test]
    fn test_build_if_pending() {
        let temp = TempDir::new().unwrap();
        let wal = Arc::new(Wal::open(temp.path().join("wal")).unwrap());
        let config = Arc::new(test_config());

        let mut builder = SegmentBuilder::new(wal, config);

        // No pending
        assert!(builder.build_if_pending().is_none());

        // Add some spans
        let spans: Vec<Span> = (0..3)
            .map(|i| Span::new(format!("op{}", i), "proj"))
            .collect();
        builder.add_spans(spans, 1);

        // Now there are pending
        let result = builder.build_if_pending();
        assert!(result.is_some());
        assert_eq!(result.unwrap().span_count, 3);
    }

    #[test]
    fn test_wal_sequence_tracking() {
        let temp = TempDir::new().unwrap();
        let wal = Arc::new(Wal::open(temp.path().join("wal")).unwrap());
        let config = Arc::new(test_config());

        let mut builder = SegmentBuilder::new(wal, config);

        builder.add_spans(vec![Span::new("op1", "proj")], 5);
        builder.add_spans(vec![Span::new("op2", "proj")], 7);
        builder.add_spans(vec![Span::new("op3", "proj")], 10);

        let result = builder.build();
        assert_eq!(result.wal_start_seq, Some(5));
        assert_eq!(result.wal_end_seq, Some(10));
    }

    #[test]
    fn test_recovery() {
        let temp = TempDir::new().unwrap();
        let wal_path = temp.path().join("wal");

        // Write some spans to WAL
        {
            let wal = Wal::open(&wal_path).unwrap();
            wal.append(&[Span::new("op1", "proj")]).unwrap();
            wal.append(&[Span::new("op2", "proj"), Span::new("op3", "proj")])
                .unwrap();
            wal.flush().unwrap();
        }

        // Recover
        let wal = Arc::new(Wal::open(&wal_path).unwrap());
        let config = Arc::new(test_config());
        let mut builder = SegmentBuilder::new(wal, config);

        let stats = builder.recover().unwrap();
        assert_eq!(stats.entries, 2);
        assert_eq!(stats.spans, 3);
        assert_eq!(builder.pending_span_count(), 3);
    }
}
