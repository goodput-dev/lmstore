//! In-memory Hot Index for recently ingested spans
//!
//! Provides fast lookups for spans that haven't been flushed to S3 yet.
//! Spans are kept in memory for a configurable window (default: 30s).
//!
//! Key features:
//! - O(1) lookups by trace_id
//! - Efficient time-based expiration
//! - Thread-safe concurrent access

use chrono::{DateTime, Utc};
use lmql_core::span::{SpanId, TraceId};
use lmql_core::Span;
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::RwLock;
use tracing::{debug, instrument};

/// Entry in the hot index with expiration tracking
#[derive(Clone, Debug)]
struct HotEntry {
    /// The span data
    span: Span,

    /// When this entry was added
    added_at: DateTime<Utc>,
}

/// In-memory index for hot (recent) spans
pub struct HotIndex {
    /// Spans indexed by span_id for deduplication
    spans_by_id: RwLock<HashMap<SpanId, HotEntry>>,

    /// Trace ID to span IDs mapping for trace lookups
    spans_by_trace: RwLock<HashMap<TraceId, Vec<SpanId>>>,

    /// How long to keep entries (default: 30s)
    retention: Duration,
}

impl HotIndex {
    /// Create a new hot index with the given retention period
    pub fn new(retention: Duration) -> Self {
        Self {
            spans_by_id: RwLock::new(HashMap::new()),
            spans_by_trace: RwLock::new(HashMap::new()),
            retention,
        }
    }

    /// Create a hot index with default 30-second retention
    pub fn with_default_retention() -> Self {
        Self::new(Duration::from_secs(30))
    }

    /// Insert a single span
    pub async fn insert(&self, span: &Span) {
        let entry = HotEntry {
            span: span.clone(),
            added_at: Utc::now(),
        };

        let span_id = span.span_id();
        let trace_id = span.trace_id();

        // Insert into spans_by_id
        {
            let mut spans = self.spans_by_id.write().await;
            spans.insert(span_id, entry);
        }

        // Update trace mapping
        {
            let mut traces = self.spans_by_trace.write().await;
            traces.entry(trace_id).or_default().push(span_id);
        }
    }

    /// Insert multiple spans (more efficient than individual inserts)
    #[instrument(skip(self, spans), fields(count = spans.len()))]
    pub async fn insert_many(&self, spans: &[Span]) {
        if spans.is_empty() {
            return;
        }

        let now = Utc::now();

        // Prepare entries
        let entries: Vec<_> = spans
            .iter()
            .map(|s| {
                (
                    s.span_id(),
                    s.trace_id(),
                    HotEntry {
                        span: s.clone(),
                        added_at: now,
                    },
                )
            })
            .collect();

        // Batch insert into spans_by_id
        {
            let mut spans_map = self.spans_by_id.write().await;
            for (span_id, _, entry) in &entries {
                spans_map.insert(*span_id, entry.clone());
            }
        }

        // Batch update trace mappings
        {
            let mut traces = self.spans_by_trace.write().await;
            for (span_id, trace_id, _) in entries {
                traces.entry(trace_id).or_default().push(span_id);
            }
        }

        debug!(count = spans.len(), "Inserted spans into hot index");
    }

    /// Lookup a span by its ID
    pub async fn get_by_span_id(&self, span_id: SpanId) -> Option<Span> {
        let spans = self.spans_by_id.read().await;
        spans.get(&span_id).map(|e| e.span.clone())
    }

    /// Lookup all spans for a trace
    pub async fn get_by_trace_id(&self, trace_id: TraceId) -> Vec<Span> {
        let traces = self.spans_by_trace.read().await;

        let span_ids = match traces.get(&trace_id) {
            Some(ids) => ids.clone(),
            None => return Vec::new(),
        };

        drop(traces); // Release lock before acquiring another

        let spans_map = self.spans_by_id.read().await;

        span_ids
            .iter()
            .filter_map(|id| spans_map.get(id).map(|e| e.span.clone()))
            .collect()
    }

    /// Query spans with a predicate
    #[instrument(skip(self, predicate))]
    pub async fn query(&self, predicate: &dyn Fn(&Span) -> bool) -> Vec<Span> {
        let spans = self.spans_by_id.read().await;

        spans
            .values()
            .filter(|e| predicate(&e.span))
            .map(|e| e.span.clone())
            .collect()
    }

    /// Query spans within a time range
    pub async fn query_time_range(&self, start: DateTime<Utc>, end: DateTime<Utc>) -> Vec<Span> {
        let spans = self.spans_by_id.read().await;

        spans
            .values()
            .filter(|e| e.span.start_time >= start && e.span.start_time <= end)
            .map(|e| e.span.clone())
            .collect()
    }

    /// Remove expired entries
    #[instrument(skip(self))]
    pub async fn cleanup_expired(&self) {
        let cutoff = Utc::now() - chrono::Duration::from_std(self.retention).unwrap();

        // Find expired span IDs
        let expired_spans: Vec<(SpanId, TraceId)> = {
            let spans = self.spans_by_id.read().await;
            spans
                .iter()
                .filter(|(_, e)| e.added_at < cutoff)
                .map(|(id, e)| (*id, e.span.trace_id()))
                .collect()
        };

        if expired_spans.is_empty() {
            return;
        }

        let expired_count = expired_spans.len();

        // Remove from spans_by_id
        {
            let mut spans = self.spans_by_id.write().await;
            for (span_id, _) in &expired_spans {
                spans.remove(span_id);
            }
        }

        // Clean up trace mappings
        {
            let mut traces = self.spans_by_trace.write().await;
            for (span_id, trace_id) in &expired_spans {
                if let Some(ids) = traces.get_mut(trace_id) {
                    ids.retain(|id| id != span_id);
                    if ids.is_empty() {
                        traces.remove(trace_id);
                    }
                }
            }
        }

        debug!(
            count = expired_count,
            "Cleaned up expired hot index entries"
        );
    }

    /// Get the number of spans in the index
    pub async fn len(&self) -> usize {
        self.spans_by_id.read().await.len()
    }

    /// Check if the index is empty
    pub async fn is_empty(&self) -> bool {
        self.spans_by_id.read().await.is_empty()
    }

    /// Get the number of unique traces in the index
    pub async fn trace_count(&self) -> usize {
        self.spans_by_trace.read().await.len()
    }

    /// Clear all entries (for testing)
    pub async fn clear(&self) {
        let mut spans = self.spans_by_id.write().await;
        let mut traces = self.spans_by_trace.write().await;
        spans.clear();
        traces.clear();
    }

    /// Get all spans (for iteration/export)
    pub async fn all_spans(&self) -> Vec<Span> {
        let spans = self.spans_by_id.read().await;
        spans.values().map(|e| e.span.clone()).collect()
    }

    /// Get spans grouped by trace
    pub async fn spans_by_trace(&self) -> HashMap<TraceId, Vec<Span>> {
        let traces = self.spans_by_trace.read().await;
        let spans_map = self.spans_by_id.read().await;

        let mut result = HashMap::new();
        for (trace_id, span_ids) in traces.iter() {
            let spans: Vec<Span> = span_ids
                .iter()
                .filter_map(|id| spans_map.get(id).map(|e| e.span.clone()))
                .collect();
            if !spans.is_empty() {
                result.insert(*trace_id, spans);
            }
        }

        result
    }
}

impl Default for HotIndex {
    fn default() -> Self {
        Self::with_default_retention()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lmql_core::span::{SpanContext, TraceId};

    fn make_span(name: &str, trace_id: TraceId) -> Span {
        let mut span = Span::new(name, "test-project");
        span.context = SpanContext::new(trace_id, span.span_id());
        span
    }

    #[tokio::test]
    async fn test_insert_and_lookup() {
        let index = HotIndex::with_default_retention();

        let span = Span::new("test.op", "project");
        let span_id = span.span_id();

        index.insert(&span).await;

        let result = index.get_by_span_id(span_id).await;
        assert!(result.is_some());
        assert_eq!(result.unwrap().name, "test.op");
    }

    #[tokio::test]
    async fn test_insert_many() {
        let index = HotIndex::with_default_retention();

        let spans: Vec<Span> = (0..100)
            .map(|i| Span::new(format!("op{}", i), "project"))
            .collect();

        index.insert_many(&spans).await;

        assert_eq!(index.len().await, 100);
    }

    #[tokio::test]
    async fn test_lookup_by_trace() {
        let index = HotIndex::with_default_retention();

        let trace_id = TraceId::new();
        let span1 = make_span("op1", trace_id);
        let span2 = make_span("op2", trace_id);
        let other_span = Span::new("other", "project");

        index.insert_many(&[span1, span2, other_span]).await;

        let trace_spans = index.get_by_trace_id(trace_id).await;
        assert_eq!(trace_spans.len(), 2);

        let names: Vec<_> = trace_spans.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"op1"));
        assert!(names.contains(&"op2"));
    }

    #[tokio::test]
    async fn test_query_predicate() {
        let index = HotIndex::with_default_retention();

        let spans = vec![
            Span::new("http.request", "proj"),
            Span::new("db.query", "proj"),
            Span::new("http.response", "proj"),
        ];

        index.insert_many(&spans).await;

        let http_spans = index.query(&|s| s.name.starts_with("http.")).await;
        assert_eq!(http_spans.len(), 2);
    }

    #[tokio::test]
    async fn test_cleanup_expired() {
        let index = HotIndex::new(Duration::from_millis(50));

        let spans = vec![Span::new("op1", "proj")];
        index.insert_many(&spans).await;

        assert_eq!(index.len().await, 1);

        // Wait for expiration
        tokio::time::sleep(Duration::from_millis(100)).await;

        index.cleanup_expired().await;

        assert_eq!(index.len().await, 0);
    }

    #[tokio::test]
    async fn test_trace_count() {
        let index = HotIndex::with_default_retention();

        let trace1 = TraceId::new();
        let trace2 = TraceId::new();

        let spans = vec![
            make_span("op1", trace1),
            make_span("op2", trace1),
            make_span("op3", trace2),
        ];

        index.insert_many(&spans).await;

        assert_eq!(index.trace_count().await, 2);
    }

    #[tokio::test]
    async fn test_clear() {
        let index = HotIndex::with_default_retention();

        let spans: Vec<Span> = (0..10)
            .map(|i| Span::new(format!("op{}", i), "project"))
            .collect();

        index.insert_many(&spans).await;
        assert_eq!(index.len().await, 10);

        index.clear().await;
        assert!(index.is_empty().await);
    }
}
