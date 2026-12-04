//! Span scan operator

use async_trait::async_trait;
use lmql_core::Result;
use std::borrow::Cow;
use std::sync::Arc;

use crate::exec::context::ExecutionContext;
use crate::exec::operators::{Operator, OperatorStats, OperatorTimer};
use crate::exec::{fields, Row, Value};
use crate::plan::TimeRange;

/// Operator that scans spans from storage
///
/// Uses lazy segment loading - only one segment is loaded at a time,
/// reducing memory usage from O(all segments) to O(one segment).
pub struct SpanScanOperator {
    ctx: Arc<ExecutionContext>,
    project: Option<String>,
    time_range: Option<TimeRange>,
    /// Current position in segment entries (manifest metadata)
    segment_index: usize,
    /// Segment entries from manifest (metadata only, no segment data)
    segment_entries: Vec<lmql_storage::SegmentEntry>,
    /// Currently loaded segment (only ONE at a time for memory efficiency)
    current_segment: Option<lmql_storage::Segment>,
    /// Current position in current segment
    span_index: usize,
    /// Batch size
    batch_size: usize,
    /// Whether we've loaded segment entries
    started: bool,
    /// Number of segments scanned
    segments_scanned_count: usize,
    /// Number of segments skipped due to time/project filtering
    segments_skipped_count: usize,
    /// Whether this operator has been cancelled (e.g., by LIMIT)
    cancelled: bool,
    /// Profiling: rows output
    rows_out: usize,
    /// Profiling: timer
    timer: OperatorTimer,
}

impl SpanScanOperator {
    pub fn new(
        ctx: Arc<ExecutionContext>,
        project: Option<String>,
        time_range: Option<TimeRange>,
    ) -> Self {
        Self {
            ctx,
            project,
            time_range,
            segment_index: 0,
            segment_entries: Vec::new(),
            current_segment: None,
            span_index: 0,
            batch_size: 1000,
            started: false,
            segments_scanned_count: 0,
            segments_skipped_count: 0,
            cancelled: false,
            rows_out: 0,
            timer: OperatorTimer::new(),
        }
    }

    /// Load segment entries (metadata only) from manifest.
    /// Actual segment data is loaded lazily in next_batch().
    async fn load_segment_entries(&mut self) -> Result<()> {
        // Get manifest to find all segments
        let manifest = lmql_storage::ManifestManager::new(self.ctx.storage.clone()).await?;
        let current = manifest.current().await;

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

            // Only store entry metadata, don't load segment data yet (lazy loading)
            self.segment_entries.push(entry.clone());
        }

        self.started = true;
        Ok(())
    }

    /// Load segment data for the current segment entry.
    async fn load_current_segment(&mut self) -> Result<bool> {
        if self.segment_index >= self.segment_entries.len() {
            return Ok(false);
        }

        let entry = &self.segment_entries[self.segment_index];
        let data = self.ctx.storage.get(&entry.storage_key).await?;
        let segment = lmql_storage::Segment::deserialize(&data)?;
        self.current_segment = Some(segment);
        self.span_index = 0;
        self.segments_scanned_count += 1;
        Ok(true)
    }

    fn span_to_row(span: &lmql_core::Span) -> Row {
        let mut row = Row::new();

        // Add standard span fields using static field names (zero-copy)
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

        // Add attributes (dynamic names use Cow::Owned)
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
impl Operator for SpanScanOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        // Early exit if cancelled (e.g., by LIMIT operator)
        if self.cancelled {
            return Ok(None);
        }

        self.timer.start();

        // Load segment entries (metadata only) on first call
        if !self.started {
            self.load_segment_entries().await?;
        }

        let mut batch = Vec::with_capacity(self.batch_size);

        loop {
            // Load next segment if we don't have one
            if self.current_segment.is_none() {
                if self.segment_index >= self.segment_entries.len() {
                    // No more segments
                    break;
                }
                self.load_current_segment().await?;
            }

            // Process current segment
            if let Some(ref segment) = self.current_segment {
                while self.span_index < segment.spans.len() && batch.len() < self.batch_size {
                    let span = &segment.spans[self.span_index];
                    self.span_index += 1;

                    // Convert span to row
                    let row = Self::span_to_row(span);
                    batch.push(row);
                }

                // Move to next segment if current is exhausted
                if self.span_index >= segment.spans.len() {
                    self.current_segment = None; // Drop current segment to free memory
                    self.segment_index += 1;
                }

                // Return batch if full
                if batch.len() >= self.batch_size {
                    break;
                }
            }
        }

        self.rows_out += batch.len();
        self.timer.stop();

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

    fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    fn cancel(&mut self) {
        self.cancelled = true;
    }

    fn stats(&self) -> Option<OperatorStats> {
        Some(OperatorStats {
            rows_in: 0, // Scan has no input
            rows_out: self.rows_out,
            elapsed: self.timer.elapsed(),
            details: Some(format!(
                "segments: {} scanned, {} skipped",
                self.segments_scanned_count, self.segments_skipped_count
            )),
        })
    }

    fn operator_name(&self) -> &'static str {
        "SpanScan"
    }

    fn operator_type(&self) -> &'static str {
        "Scan"
    }
}
