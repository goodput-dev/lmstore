//! Trace scan operator

use async_trait::async_trait;
use lmql_core::{Result, Span as DataSpan, TraceId};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use crate::exec::context::ExecutionContext;
use crate::exec::operators::Operator;
use crate::exec::{fields, Row, Trace, Value};
use crate::plan::TimeRange;

/// Operator that scans traces from storage
pub struct TraceScanOperator {
    ctx: Arc<ExecutionContext>,
    project: Option<String>,
    time_range: Option<TimeRange>,
    /// Traces collected from segments
    traces: Vec<Trace>,
    /// Current output position
    output_index: usize,
    /// Batch size
    batch_size: usize,
    /// Whether we've loaded and grouped spans
    loaded: bool,
    /// Number of segments scanned
    segments_scanned_count: usize,
    /// Number of segments skipped due to time/project filtering
    segments_skipped_count: usize,
}

impl TraceScanOperator {
    pub fn new(
        ctx: Arc<ExecutionContext>,
        project: Option<String>,
        time_range: Option<TimeRange>,
    ) -> Self {
        Self {
            ctx,
            project,
            time_range,
            traces: Vec::new(),
            output_index: 0,
            batch_size: 100, // Traces are larger, smaller batches
            loaded: false,
            segments_scanned_count: 0,
            segments_skipped_count: 0,
        }
    }

    /// Load segments lazily (one at a time) and group spans by trace_id.
    ///
    /// Note: Traces can span multiple segments, so we must collect all spans
    /// before producing trace output. However, we load segments one at a time
    /// to reduce peak memory usage (segment data is dropped after processing).
    async fn load_and_group_traces(&mut self) -> Result<()> {
        // Group spans by trace_id
        let mut trace_spans: HashMap<TraceId, Vec<DataSpan>> = HashMap::new();

        // First pass: collect segment entries (metadata only)
        let manifest = lmql_storage::ManifestManager::new(self.ctx.storage.clone()).await?;
        let current = manifest.current().await;

        let mut segment_entries = Vec::new();
        for entry in current.segments() {
            // TIME RANGE FILTER - skip entire segments that don't overlap with query range
            if let Some(ref time_range) = self.time_range {
                // Skip if segment starts after query range ends
                if entry.min_timestamp > time_range.end {
                    self.segments_skipped_count += 1;
                    continue;
                }
                // Skip if segment ends before query range starts
                if entry.max_timestamp < time_range.start {
                    self.segments_skipped_count += 1;
                    continue;
                }
            }

            // PROJECT FILTER - skip segments that don't contain the requested project
            if let Some(proj) = &self.project {
                if !entry.projects.contains(proj) {
                    self.segments_skipped_count += 1;
                    continue;
                }
            }

            segment_entries.push(entry.clone());
        }

        // Second pass: load segments one at a time and extract spans
        for entry in segment_entries {
            let data = self.ctx.storage.get(&entry.storage_key).await?;
            let segment = lmql_storage::Segment::deserialize(&data)?;
            self.segments_scanned_count += 1;

            // Extract spans and drop segment immediately after
            for span in segment.spans {
                trace_spans
                    .entry(span.trace_id())
                    .or_insert_with(Vec::new)
                    .push(span);
            }
            // segment is dropped here, freeing memory
        }

        // Convert to Trace objects
        self.traces = trace_spans
            .into_iter()
            .map(|(trace_id, spans)| Trace::new(trace_id, spans))
            .collect();

        self.loaded = true;
        Ok(())
    }

    fn trace_to_row(trace: &Trace) -> Row {
        let mut row = Row::new();

        // Add standard trace fields using static field names (zero-copy)
        row.insert(
            Cow::Borrowed(fields::TRACE_TRACE_ID),
            Value::String(trace.trace_id.to_string()),
        );
        row.insert(
            Cow::Borrowed(fields::TRACE_SPAN_COUNT),
            Value::Int(trace.span_count() as i64),
        );
        row.insert(
            Cow::Borrowed(fields::TRACE_DURATION_MS),
            Value::Int(trace.duration_ms()),
        );
        row.insert(
            Cow::Borrowed(fields::TRACE_SERVICE_COUNT),
            Value::Int(trace.service_count() as i64),
        );
        row.insert(
            Cow::Borrowed(fields::TRACE_ERROR_COUNT),
            Value::Int(trace.error_count() as i64),
        );

        // Add root span info if available
        if let Some(root) = &trace.root_span {
            row.insert(
                Cow::Borrowed(fields::TRACE_ROOT_SPAN_NAME),
                Value::String(root.name.clone()),
            );
            row.insert(
                Cow::Borrowed(fields::TRACE_ROOT_SERVICE),
                root.resource
                    .service_name()
                    .map(|s| Value::String(s.to_string()))
                    .unwrap_or(Value::Null),
            );
        }

        // Store full trace for expression evaluation
        row.insert(
            Cow::Borrowed(fields::INTERNAL_TRACE),
            Value::Trace(Box::new(trace.clone())),
        );

        row
    }
}

#[async_trait]
impl Operator for TraceScanOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        if !self.loaded {
            self.load_and_group_traces().await?;
        }

        if self.output_index >= self.traces.len() {
            return Ok(None);
        }

        let end = (self.output_index + self.batch_size).min(self.traces.len());
        let batch: Vec<Row> = self.traces[self.output_index..end]
            .iter()
            .map(Self::trace_to_row)
            .collect();

        self.output_index = end;

        if batch.is_empty() {
            Ok(None)
        } else {
            Ok(Some(batch))
        }
    }

    fn segments_scanned(&self) -> usize {
        self.segments_scanned_count
    }

    fn segments_skipped(&self) -> usize {
        self.segments_skipped_count
    }
}
