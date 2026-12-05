//! Span scan operator

use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::StreamExt;
use lmql_core::Result;
use lmql_storage::segment_reader::{ScanFilter, SegmentReader, SegmentSource, CORE_COLUMNS};
use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::Arc;

use crate::exec::context::ExecutionContext;
use crate::exec::operators::{Operator, OperatorStats, OperatorTimer};
use crate::exec::{fields, Row, Value};
use crate::plan::{ScanPushdown, TimeRange};

type BatchStream = BoxStream<'static, Result<arrow::record_batch::RecordBatch>>;
type Prefetched = tokio::task::JoinHandle<Result<Vec<arrow::record_batch::RecordBatch>>>;

/// Segments read ahead concurrently (object storage reads are bound by
/// request latency, not bandwidth: a small segment costs a few round trips).
const PREFETCH_SEGMENTS: usize = 16;
/// Bytes of segment files read ahead at most (by manifest size; the batches
/// held are the filtered, projected part of those files).
const PREFETCH_BYTES: usize = 64 * 1024 * 1024;

/// Operator that scans spans from storage
///
/// Segments are read one at a time through [`SegmentReader`], which streams
/// Arrow record batches. For v2 (Vortex) segments the plan's [`ScanPushdown`]
/// is applied inside the scan: the row filter (project, time lower bounds,
/// name, service, status) and, for queries that only touch core span fields,
/// a column projection that skips attribute lists, events, links and media.
/// The plan's `Filter` node still runs above this operator, so results are
/// identical with or without pushdown.
pub struct SpanScanOperator {
    ctx: Arc<ExecutionContext>,
    project: Option<String>,
    time_range: Option<TimeRange>,
    pushdown: ScanPushdown,
    /// Current position in segment entries (manifest metadata)
    segment_index: usize,
    /// Segment entries from manifest (metadata only, no segment data)
    segment_entries: Vec<lmql_storage::SegmentEntry>,
    /// Record batch stream of the segment being read. Wrapped in a `Mutex`
    /// only to make the operator `Sync`; it is accessed via `get_mut`.
    current_stream: Option<std::sync::Mutex<BatchStream>>,
    /// Segments being read ahead, in order, with their file sizes. A
    /// segment larger than [`PREFETCH_BYTES`] is streamed instead.
    prefetch: VecDeque<(Prefetched, usize)>,
    /// Decoded spans not yet emitted
    pending: VecDeque<lmql_core::Span>,
    /// Batch size
    batch_size: usize,
    /// Whether we've loaded segment entries
    started: bool,
    /// Number of segments scanned
    segments_scanned_count: usize,
    /// Number of segments skipped (all pruning steps)
    segments_skipped_count: usize,
    /// Segments ruled out by manifest statistics
    segments_pruned_by_stats: usize,
    /// Segments ruled out by the trace index
    segments_pruned_by_trace_index: usize,
    /// Whether this operator has been cancelled (e.g., by LIMIT)
    cancelled: bool,
    /// Profiling: rows output
    rows_out: usize,
    /// Profiling: timer
    timer: OperatorTimer,
}

impl Drop for SpanScanOperator {
    fn drop(&mut self) {
        for (read, _) in self.prefetch.drain(..) {
            read.abort();
        }
    }
}

impl SpanScanOperator {
    pub fn new(
        ctx: Arc<ExecutionContext>,
        project: Option<String>,
        time_range: Option<TimeRange>,
    ) -> Self {
        Self::with_pushdown(ctx, project, time_range, ScanPushdown::default())
    }

    pub fn with_pushdown(
        ctx: Arc<ExecutionContext>,
        project: Option<String>,
        time_range: Option<TimeRange>,
        pushdown: ScanPushdown,
    ) -> Self {
        Self {
            ctx,
            project,
            time_range,
            pushdown,
            segment_index: 0,
            segment_entries: Vec::new(),
            current_stream: None,
            prefetch: VecDeque::new(),
            pending: VecDeque::new(),
            batch_size: 1000,
            started: false,
            segments_scanned_count: 0,
            segments_skipped_count: 0,
            segments_pruned_by_stats: 0,
            segments_pruned_by_trace_index: 0,
            cancelled: false,
            rows_out: 0,
            timer: OperatorTimer::new(),
        }
    }

    /// The row filter for segment scans.
    ///
    /// The source project (`from spans in "p"`) always filters rows, matching
    /// the hot (WAL) scan. Other conditions only apply when pushdown is enabled.
    pub(crate) fn scan_filter(
        project: &Option<String>,
        pushdown: &ScanPushdown,
        enabled: bool,
    ) -> ScanFilter {
        let mut filter = if enabled {
            pushdown.to_scan_filter()
        } else {
            ScanFilter::default()
        };
        if project.is_some() {
            filter.project = project.clone();
        }
        filter
    }

    /// Load segment entries (metadata only) from manifest.
    /// Actual segment data is loaded lazily in next_batch().
    ///
    /// Segments are pruned in three steps before any file is opened: tier,
    /// time range and project ([`select_segments`]); the pushed filter
    /// against the manifest statistics; and, for `trace_id` lookups, the
    /// trace index.
    async fn load_segment_entries(&mut self) -> Result<()> {
        let manifest = lmql_storage::ManifestManager::new(self.ctx.storage.clone()).await?;
        let current = manifest.current().await;
        let (mut entries, skipped) = select_segments(
            current.segments().iter(),
            &self.project,
            &self.time_range,
            self.ctx.include_archive,
        );
        self.segments_skipped_count += skipped;
        if self.ctx.scan_pushdown {
            let filter = Self::scan_filter(&self.project, &self.pushdown, true);
            let before = entries.len();
            entries.retain(|e| filter.may_match_entry(e));
            self.segments_pruned_by_stats = before - entries.len();
            if let (Some(ids), Some(index)) = (&filter.trace_ids, &self.ctx.trace_index) {
                let before = entries.len();
                entries = segments_for_traces(entries, ids, index)?;
                self.segments_pruned_by_trace_index = before - entries.len();
            }
            self.segments_skipped_count +=
                self.segments_pruned_by_stats + self.segments_pruned_by_trace_index;
        }
        self.segment_entries = entries;
        self.started = true;
        Ok(())
    }

    /// Start reading ahead the next small segments, up to
    /// [`PREFETCH_SEGMENTS`] and [`PREFETCH_BYTES`] in flight.
    fn fill_prefetch(&mut self) {
        let enabled = self.ctx.scan_pushdown;
        let mut in_flight: usize = self.prefetch.iter().map(|(_, size)| size).sum();
        while self.prefetch.len() < PREFETCH_SEGMENTS
            && self.segment_index < self.segment_entries.len()
        {
            let entry = &self.segment_entries[self.segment_index];
            if entry.size_bytes > PREFETCH_BYTES
                || (in_flight + entry.size_bytes > PREFETCH_BYTES && !self.prefetch.is_empty())
            {
                break;
            }
            self.segment_index += 1;
            in_flight += entry.size_bytes;
            let source = SegmentSource::for_entry(self.ctx.storage.clone(), entry);
            let filter = Self::scan_filter(&self.project, &self.pushdown, enabled);
            let projection = (enabled && self.pushdown.core_columns_only).then_some(CORE_COLUMNS);
            let read = tokio::spawn(async move {
                let stream = SegmentReader::scan(source, projection, &filter).await?;
                stream.collect::<Vec<_>>().await.into_iter().collect()
            });
            self.prefetch.push_back((read, entry.size_bytes));
        }
    }

    /// Open the record batch stream of the next segment: a read-ahead one,
    /// or (for a large segment) a stream reading it as it goes.
    async fn open_next_segment(&mut self) -> Result<bool> {
        self.fill_prefetch();
        let stream: BatchStream = if let Some((read, _)) = self.prefetch.pop_front() {
            let batches = read
                .await
                .map_err(|e| lmql_core::Error::Internal(format!("segment read task: {}", e)))??;
            self.fill_prefetch();
            futures::stream::iter(batches.into_iter().map(Ok)).boxed()
        } else if self.segment_index < self.segment_entries.len() {
            let entry = &self.segment_entries[self.segment_index];
            self.segment_index += 1;
            let enabled = self.ctx.scan_pushdown;
            let filter = Self::scan_filter(&self.project, &self.pushdown, enabled);
            let projection = (enabled && self.pushdown.core_columns_only).then_some(CORE_COLUMNS);
            SegmentReader::scan(
                SegmentSource::for_entry(self.ctx.storage.clone(), entry),
                projection,
                &filter,
            )
            .await?
        } else {
            return Ok(false);
        };
        self.current_stream = Some(std::sync::Mutex::new(stream));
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

        while batch.len() < self.batch_size {
            if let Some(span) = self.pending.pop_front() {
                batch.push(Self::span_to_row(&span));
                continue;
            }
            // Refill from the current segment stream, or open the next one.
            match self.current_stream.as_mut() {
                Some(stream) => match stream
                    .get_mut()
                    .unwrap_or_else(|e| e.into_inner())
                    .next()
                    .await
                {
                    Some(record_batch) => {
                        let spans = lmql_storage::columnar::record_batch_to_spans(&record_batch?)?;
                        self.pending.extend(spans);
                    }
                    None => self.current_stream = None,
                },
                None => {
                    if !self.open_next_segment().await? {
                        break;
                    }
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
        for (read, _) in self.prefetch.drain(..) {
            read.abort();
        }
    }

    fn stats(&self) -> Option<OperatorStats> {
        Some(OperatorStats {
            rows_in: 0, // Scan has no input
            rows_out: self.rows_out,
            elapsed: self.timer.elapsed(),
            details: Some(format!(
                "segments: {} scanned, {} skipped ({} by stats, {} by trace index)",
                self.segments_scanned_count,
                self.segments_skipped_count,
                self.segments_pruned_by_stats,
                self.segments_pruned_by_trace_index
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

/// Keep the segments that may hold one of `trace_ids`.
///
/// A segment is ruled out only if the trace index covers it (all its trace
/// ids were indexed) and none of the ids maps to it. Segments the index does
/// not cover are always kept, so a partial index never loses rows.
pub(crate) fn segments_for_traces(
    entries: Vec<lmql_storage::SegmentEntry>,
    trace_ids: &[lmql_core::TraceId],
    index: &lmql_index::TraceIndex,
) -> Result<Vec<lmql_storage::SegmentEntry>> {
    let mut hits = std::collections::HashSet::new();
    for id in trace_ids {
        if let Some(locations) = index.lookup(*id)? {
            hits.extend(locations.into_iter().map(|l| l.segment_id));
        }
    }
    Ok(entries
        .into_iter()
        .filter(|e| {
            let id = e.id.to_string();
            hits.contains(&id) || !index.is_segment_indexed(&id)
        })
        .collect())
}

/// Choose the segments a scan must read (manifest-level pruning).
///
/// Returns the selected entries and how many were skipped. Archive-tier
/// segments are skipped unless `include_archive` is set.
pub(crate) fn select_segments<'a>(
    entries: impl Iterator<Item = &'a lmql_storage::SegmentEntry>,
    project: &Option<String>,
    time_range: &Option<TimeRange>,
    include_archive: bool,
) -> (Vec<lmql_storage::SegmentEntry>, usize) {
    let mut selected = Vec::new();
    let mut skipped = 0;
    for entry in entries {
        if !include_archive && entry.tier == lmql_storage::manifest::StorageTier::Archive {
            skipped += 1;
            continue;
        }
        // TIME RANGE FILTER - skip entire segments that don't overlap with query range
        if let Some(ref tr) = time_range {
            if entry.min_timestamp > tr.end || entry.max_timestamp < tr.start {
                skipped += 1;
                continue;
            }
        }
        // PROJECT FILTER - skip segments that don't contain the requested project
        if let Some(proj) = project {
            if !entry.projects.contains(proj) {
                skipped += 1;
                continue;
            }
        }
        selected.push(entry.clone());
    }
    (selected, skipped)
}
