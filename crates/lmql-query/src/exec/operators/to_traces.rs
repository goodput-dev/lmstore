//! ToTraces operator - converts span stream to trace stream

use async_trait::async_trait;
use lmql_core::{Result, Span as DataSpan, TraceId};
use std::borrow::Cow;
use std::collections::HashMap;

use crate::exec::operators::Operator;
use crate::exec::{fields, Row, Trace, Value};

/// Operator that converts a span stream to a trace stream
pub struct ToTracesOperator {
    input: Box<dyn Operator>,
    /// Grouped traces
    traces: Vec<Trace>,
    /// Current output position
    output_index: usize,
    /// Batch size
    batch_size: usize,
    /// Whether input has been consumed
    input_exhausted: bool,
}

impl ToTracesOperator {
    pub fn new(input: Box<dyn Operator>) -> Self {
        Self {
            input,
            traces: Vec::new(),
            output_index: 0,
            batch_size: 100,
            input_exhausted: false,
        }
    }

    fn extract_span(row: &Row) -> Option<DataSpan> {
        if let Some(Value::Span(span)) = row.get("_span") {
            Some((**span).clone())
        } else {
            None
        }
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
impl Operator for ToTracesOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        // First, consume all input and group by trace_id
        if !self.input_exhausted {
            let mut trace_spans: HashMap<TraceId, Vec<DataSpan>> = HashMap::new();

            while let Some(batch) = self.input.next_batch().await? {
                for row in batch {
                    if let Some(span) = Self::extract_span(&row) {
                        trace_spans
                            .entry(span.trace_id())
                            .or_insert_with(Vec::new)
                            .push(span);
                    }
                }
            }

            self.traces = trace_spans
                .into_iter()
                .map(|(trace_id, spans)| Trace::new(trace_id, spans))
                .collect();

            self.input_exhausted = true;
        }

        // Output traces in batches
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
        self.input.segments_scanned()
    }

    fn children(&self) -> Vec<&dyn Operator> {
        vec![self.input.as_ref()]
    }
}
