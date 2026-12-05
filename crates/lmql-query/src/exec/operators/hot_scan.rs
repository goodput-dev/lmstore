//! Hot WAL scan operator
//!
//! Scans spans from the distributed hot WAL for sub-second visibility.
//! Uses scatter-gather to query across all ingest nodes' WAL files.

use async_trait::async_trait;
use lmql_core::{Result, Span};
use lmql_ingest::DistributedHotWal;
use std::borrow::Cow;
use std::sync::Arc;

use crate::exec::operators::Operator;
use crate::exec::{fields, Row, Value};
use crate::plan::TimeRange;

/// Operator that scans spans from the distributed hot WAL
///
/// This operator queries recently ingested spans that haven't been
/// compacted to cold storage yet, providing sub-second visibility.
pub struct HotScanOperator {
    /// Reference to the distributed hot WAL
    hot_wal: Arc<DistributedHotWal>,

    /// Project filter
    project: Option<String>,

    /// Time range filter
    time_range: Option<TimeRange>,

    /// Spans fetched from hot WAL (populated on first call)
    spans: Option<Vec<Span>>,

    /// Current position in spans
    span_index: usize,

    /// Batch size for returning results
    batch_size: usize,

    /// Whether this operator has been cancelled
    cancelled: bool,

    /// The query's pushed filter (a superset of its result), applied to
    /// hot spans before they become rows. A trace-id lookup then keeps
    /// only that trace's spans instead of every hot span.
    filter: Option<lmql_storage::segment_reader::ScanFilter>,

    /// Store whose manifest lists deleted projects: their spans written
    /// before the deletion are hidden here as compaction drops them.
    storage: Option<Arc<dyn lmql_storage::ObjectStorage>>,
}

impl HotScanOperator {
    /// Create a new hot scan operator
    pub fn new(
        hot_wal: Arc<DistributedHotWal>,
        project: Option<String>,
        time_range: Option<TimeRange>,
    ) -> Self {
        Self {
            hot_wal,
            project,
            time_range,
            spans: None,
            span_index: 0,
            batch_size: 1000,
            cancelled: false,
            filter: None,
            storage: None,
        }
    }

    /// Hide spans of projects deleted after they were written (read from
    /// the manifest in `storage`).
    pub fn with_deletions_from(mut self, storage: Arc<dyn lmql_storage::ObjectStorage>) -> Self {
        self.storage = Some(storage);
        self
    }

    /// Apply the query's pushed filter to hot spans as they are read.
    pub fn with_filter(mut self, filter: Option<lmql_storage::segment_reader::ScanFilter>) -> Self {
        self.filter = filter;
        self
    }

    /// Fetch spans from hot WAL with filters
    async fn fetch_spans(&mut self) -> Result<()> {
        let project = self.project.clone();
        let time_range = self.time_range.clone();
        let filter = self.filter.clone();
        let deleted = match &self.storage {
            Some(storage) => lmql_storage::ManifestManager::new(storage.clone())
                .await?
                .current()
                .await
                .deleted_projects()
                .clone(),
            None => Default::default(),
        };

        // Query all WAL files with combined filter
        let spans = self
            .hot_wal
            .query_all_written(move |written_at_ms, span| {
                if deleted
                    .get(&span.project)
                    .is_some_and(|at| written_at_ms <= *at)
                {
                    return false;
                }
                // Project filter
                if let Some(ref proj) = project {
                    if &span.project != proj {
                        return false;
                    }
                }

                // Time range filter
                if let Some(ref tr) = time_range {
                    if span.start_time < tr.start || span.start_time > tr.end {
                        return false;
                    }
                }

                filter.as_ref().is_none_or(|f| f.matches(span))
            })
            .await?;

        self.spans = Some(spans);
        Ok(())
    }

    /// Convert span to row (same as cold scan)
    fn span_to_row(span: &Span) -> Row {
        let mut row = Row::new();

        // Add standard span fields
        row.insert(
            Cow::Borrowed(fields::SPAN_NAME),
            Value::String(span.name.clone()),
        );
        row.insert(
            Cow::Borrowed(fields::SPAN_PROJECT),
            Value::String(span.project.clone()),
        );
        row.insert(
            Cow::Borrowed(fields::SPAN_TRACE_ID),
            Value::String(span.context.trace_id.to_string()),
        );
        row.insert(
            Cow::Borrowed(fields::SPAN_SPAN_ID),
            Value::String(span.context.span_id.to_string()),
        );
        row.insert(
            Cow::Borrowed(fields::SPAN_PARENT_ID),
            if let Some(parent) = &span.parent_span_id {
                Value::String(parent.to_string())
            } else {
                Value::Null
            },
        );
        row.insert(
            Cow::Borrowed(fields::SPAN_START_TIME),
            Value::Timestamp(span.start_time),
        );
        row.insert(
            Cow::Borrowed(fields::SPAN_END_TIME),
            Value::Timestamp(span.end_time),
        );

        let duration = span.end_time - span.start_time;
        row.insert(
            Cow::Borrowed(fields::SPAN_DURATION_MS),
            Value::Int(duration.num_milliseconds()),
        );
        row.insert(
            Cow::Borrowed(fields::SPAN_DURATION_NS),
            Value::Duration(duration.num_nanoseconds().unwrap_or(0)),
        );

        row.insert(
            Cow::Borrowed(fields::SPAN_STATUS),
            Value::String(span.status.to_string()),
        );
        row.insert(
            Cow::Borrowed(fields::SPAN_KIND),
            Value::String(span.kind.to_string()),
        );

        // Add resource fields
        if let Some(service_name) = span.resource.service_name() {
            row.insert(
                Cow::Borrowed(fields::SPAN_SERVICE_NAME),
                Value::String(service_name.to_string()),
            );
        }

        // Add attributes
        for (key, value) in &span.attributes {
            let col_name = format!("span.attributes.{}", key);
            let val = match value {
                lmql_core::AttributeValue::String(s) => Value::String(s.clone()),
                lmql_core::AttributeValue::Int(n) => Value::Int(*n),
                lmql_core::AttributeValue::Float(n) => Value::Float(*n),
                lmql_core::AttributeValue::Bool(b) => Value::Bool(*b),
                lmql_core::AttributeValue::StringArray(_)
                | lmql_core::AttributeValue::IntArray(_)
                | lmql_core::AttributeValue::FloatArray(_)
                | lmql_core::AttributeValue::BoolArray(_) => Value::String("<array>".to_string()),
            };
            row.insert(Cow::Owned(col_name), val);
        }

        // Store the full span for expression evaluation
        row.insert(
            Cow::Borrowed(fields::INTERNAL_SPAN),
            Value::Span(Box::new(span.clone())),
        );

        row
    }
}

#[async_trait]
impl Operator for HotScanOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        // Early exit if cancelled
        if self.cancelled {
            return Ok(None);
        }

        // Fetch spans on first call
        if self.spans.is_none() {
            self.fetch_spans().await?;
        }

        let spans = self.spans.as_ref().unwrap();

        // Check if exhausted
        if self.span_index >= spans.len() {
            return Ok(None);
        }

        // Build batch
        let mut batch = Vec::with_capacity(self.batch_size);
        while self.span_index < spans.len() && batch.len() < self.batch_size {
            let span = &spans[self.span_index];
            self.span_index += 1;
            batch.push(Self::span_to_row(span));
        }

        if batch.is_empty() {
            Ok(None)
        } else {
            Ok(Some(batch))
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    fn cancel(&mut self) {
        self.cancelled = true;
    }
}

/// Unified scan operator that queries both hot WAL and cold segments
///
/// Provides seamless access to both recent (hot) and historical (cold) data,
/// automatically merging and deduplicating results.
pub struct UnifiedScanOperator {
    /// Hot WAL scan (optional - only if hot WAL is configured)
    hot_scan: Option<HotScanOperator>,

    /// Cold segment scan
    cold_scan: Box<dyn Operator>,

    /// Whether we're still reading from hot
    reading_hot: bool,

    /// Span IDs already seen (for deduplication)
    seen_span_ids: std::collections::HashSet<String>,

    /// Whether to deduplicate (enabled by default)
    deduplicate: bool,

    /// Whether this operator has been cancelled
    cancelled: bool,
}

impl UnifiedScanOperator {
    /// Create a unified scan with both hot and cold sources
    pub fn new(hot_scan: Option<HotScanOperator>, cold_scan: Box<dyn Operator>) -> Self {
        Self {
            hot_scan,
            cold_scan,
            reading_hot: true,
            seen_span_ids: std::collections::HashSet::new(),
            deduplicate: true,
            cancelled: false,
        }
    }

    /// Create a unified scan without deduplication (faster, may have duplicates)
    pub fn without_dedup(hot_scan: Option<HotScanOperator>, cold_scan: Box<dyn Operator>) -> Self {
        Self {
            hot_scan,
            cold_scan,
            reading_hot: true,
            seen_span_ids: std::collections::HashSet::new(),
            deduplicate: false,
            cancelled: false,
        }
    }
}

#[async_trait]
impl Operator for UnifiedScanOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        if self.cancelled {
            return Ok(None);
        }

        // First, read from hot WAL
        if self.reading_hot {
            if let Some(ref mut hot) = self.hot_scan {
                if let Some(batch) = hot.next_batch().await? {
                    if self.deduplicate {
                        // Track span IDs for deduplication
                        for row in &batch {
                            if let Some(Value::String(span_id)) = row.get(fields::SPAN_SPAN_ID) {
                                self.seen_span_ids.insert(span_id.clone());
                            }
                        }
                    }
                    return Ok(Some(batch));
                }
            }
            // Hot exhausted, switch to cold
            self.reading_hot = false;
        }

        // Read from cold segments
        loop {
            match self.cold_scan.next_batch().await? {
                None => return Ok(None),
                Some(batch) => {
                    if self.deduplicate {
                        // Filter out duplicates
                        let filtered: Vec<Row> = batch
                            .into_iter()
                            .filter(|row| {
                                if let Some(Value::String(span_id)) = row.get(fields::SPAN_SPAN_ID)
                                {
                                    !self.seen_span_ids.contains(span_id)
                                } else {
                                    true
                                }
                            })
                            .collect();

                        if filtered.is_empty() {
                            continue; // Get next batch
                        }
                        return Ok(Some(filtered));
                    } else {
                        return Ok(Some(batch));
                    }
                }
            }
        }
    }

    fn segments_scanned(&self) -> usize {
        self.cold_scan.segments_scanned()
    }

    fn segments_skipped(&self) -> usize {
        self.cold_scan.segments_skipped()
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    fn cancel(&mut self) {
        self.cancelled = true;
        if let Some(ref mut hot) = self.hot_scan {
            hot.cancel();
        }
        self.cold_scan.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::Row;

    /// Mock cold scan for testing
    struct MockColdScan {
        batches: Vec<Vec<Row>>,
        index: usize,
    }

    impl MockColdScan {
        fn new(batches: Vec<Vec<Row>>) -> Self {
            Self { batches, index: 0 }
        }
    }

    #[async_trait]
    impl Operator for MockColdScan {
        async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
            if self.index >= self.batches.len() {
                return Ok(None);
            }
            let batch = self.batches[self.index].clone();
            self.index += 1;
            Ok(Some(batch))
        }
    }

    #[tokio::test]
    async fn test_unified_scan_cold_only() {
        let mut row = Row::new();
        row.insert(
            Cow::Borrowed(fields::SPAN_NAME),
            Value::String("test".to_string()),
        );
        row.insert(
            Cow::Borrowed(fields::SPAN_SPAN_ID),
            Value::String("span1".to_string()),
        );

        let cold_scan = Box::new(MockColdScan::new(vec![vec![row]]));
        let mut unified = UnifiedScanOperator::new(None, cold_scan);

        let batch = unified.next_batch().await.unwrap();
        assert!(batch.is_some());
        assert_eq!(batch.unwrap().len(), 1);

        let batch = unified.next_batch().await.unwrap();
        assert!(batch.is_none());
    }

    #[tokio::test]
    async fn test_unified_scan_cancellation() {
        let cold_scan = Box::new(MockColdScan::new(vec![vec![Row::new()]]));
        let mut unified = UnifiedScanOperator::new(None, cold_scan);

        unified.cancel();
        assert!(unified.is_cancelled());

        let batch = unified.next_batch().await.unwrap();
        assert!(batch.is_none());
    }
}
