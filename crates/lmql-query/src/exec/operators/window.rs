//! Window operator for streaming aggregation

use async_trait::async_trait;
use lmql_core::Result;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::ast::{Expr, FieldRef, WindowType};
use crate::exec::eval::Evaluator;
use crate::exec::operators::Operator;
use crate::exec::{Row, Value};

/// Default grace period for late data (5 seconds in nanoseconds)
const DEFAULT_GRACE_PERIOD_NS: i64 = 5_000_000_000;

/// Window operator - assigns rows to time-based windows
///
/// This operator uses watermark-based flushing to emit completed windows
/// incrementally, reducing memory usage for streaming workloads.
///
/// For hopping windows, rows are stored using Arc to avoid cloning.
pub struct WindowOperator {
    input: Box<dyn Operator>,
    window_type: WindowType,
    /// Window duration in nanoseconds
    duration: i64,
    /// Slide duration in nanoseconds (for hop windows)
    slide: Option<i64>,
    /// Time field to window on
    time_field: FieldRef,
    /// Buffered rows by window start time (uses Arc for memory efficiency in hop windows)
    windows: HashMap<i64, Vec<Arc<Row>>>,
    /// Maximum timestamp seen (watermark)
    watermark: Option<i64>,
    /// Grace period for late data in nanoseconds
    grace_period: i64,
    /// Windows that have been emitted
    emitted_windows: HashSet<i64>,
    /// Whether we've consumed all input
    input_exhausted: bool,
    /// Output buffer for incremental emission
    output_buffer: Vec<Row>,
}

impl WindowOperator {
    pub fn new(
        input: Box<dyn Operator>,
        window_type: WindowType,
        duration: i64,
        slide: Option<i64>,
        time_field: FieldRef,
    ) -> Self {
        Self {
            input,
            window_type,
            duration,
            slide,
            time_field,
            windows: HashMap::new(),
            watermark: None,
            grace_period: DEFAULT_GRACE_PERIOD_NS,
            emitted_windows: HashSet::new(),
            input_exhausted: false,
            output_buffer: Vec::new(),
        }
    }

    /// Update watermark with a new timestamp
    fn update_watermark(&mut self, timestamp: i64) {
        self.watermark = Some(self.watermark.map_or(timestamp, |w| w.max(timestamp)));
    }

    /// Check which windows can be emitted based on watermark
    fn emit_completed_windows(&mut self) -> Vec<Row> {
        let mut output = Vec::new();

        if let Some(watermark) = self.watermark {
            let cutoff = watermark - self.grace_period;

            // Collect window starts that are ready to emit
            let ready_windows: Vec<i64> = self
                .windows
                .keys()
                .filter(|&&window_start| {
                    let window_end = window_start + self.duration;
                    window_end <= cutoff && !self.emitted_windows.contains(&window_start)
                })
                .copied()
                .collect();

            // Sort for deterministic output
            let mut ready_windows = ready_windows;
            ready_windows.sort();

            // Emit ready windows
            for window_start in ready_windows {
                if let Some(rows) = self.windows.remove(&window_start) {
                    for arc_row in rows {
                        // Convert Arc<Row> back to Row (clone if shared)
                        output.push(Arc::try_unwrap(arc_row).unwrap_or_else(|arc| (*arc).clone()));
                    }
                    self.emitted_windows.insert(window_start);
                }
            }
        }

        output
    }

    /// Calculate window start time(s) for a given timestamp
    fn get_window_starts(&self, timestamp_nanos: i64) -> Vec<i64> {
        match self.window_type {
            WindowType::Tumble => {
                // Tumbling windows: each timestamp belongs to exactly one window
                let window_start = (timestamp_nanos / self.duration) * self.duration;
                vec![window_start]
            }
            WindowType::Hop => {
                // Hopping windows: each timestamp may belong to multiple windows
                let slide = self.slide.unwrap_or(self.duration);
                let mut windows = Vec::new();

                // Find all windows that contain this timestamp
                // A window [start, start + duration) contains timestamp if:
                // start <= timestamp < start + duration
                // i.e., timestamp - duration < start <= timestamp

                // Use floor division for negative numbers
                let diff = timestamp_nanos - self.duration + 1;
                let earliest_window = if diff >= 0 {
                    (diff / slide + 1) * slide
                } else {
                    // Floor division for negative: round toward negative infinity
                    ((diff - slide + 1) / slide + 1) * slide
                };
                // Ensure we don't go negative
                let earliest_window = earliest_window.max(0);
                let mut window_start = earliest_window;

                while window_start <= timestamp_nanos {
                    if window_start + self.duration > timestamp_nanos {
                        windows.push(window_start);
                    }
                    window_start += slide;
                }

                windows
            }
        }
    }

    /// Extract timestamp from a row
    fn get_timestamp(&self, row: &Row) -> Option<i64> {
        // First try to get span and evaluate the time field
        if let Some(Value::Span(span)) = row.get("_span") {
            let expr = Expr::FieldRef(self.time_field.clone());
            let value = Evaluator::evaluate(&expr, span);
            return timestamp_to_nanos(&value);
        }

        // Otherwise, try to get the field directly from the row
        let field_name = self.time_field.to_string();
        if let Some(value) = row.get(field_name.as_str()) {
            return timestamp_to_nanos(value);
        }

        None
    }

    /// Process a row and assign it to window(s)
    fn process_row(&mut self, row: Row) {
        if let Some(timestamp) = self.get_timestamp(&row) {
            // Update watermark
            self.update_watermark(timestamp);

            let window_starts = self.get_window_starts(timestamp);
            let num_windows = window_starts.len();

            // For hopping windows, we may assign to multiple windows.
            // Use Arc to share the row data instead of cloning.
            for (i, window_start) in window_starts.into_iter().enumerate() {
                // Skip windows that have already been emitted (late data)
                if self.emitted_windows.contains(&window_start) {
                    continue;
                }

                let windowed_rows = self.windows.entry(window_start).or_insert_with(Vec::new);

                // Add window metadata to the row
                let mut windowed_row = if i == num_windows - 1 {
                    // Last window: move the row instead of cloning
                    row.clone()
                } else {
                    row.clone()
                };
                windowed_row.insert(
                    Cow::Owned("_window_start".to_string()),
                    Value::Int(window_start),
                );
                windowed_row.insert(
                    Cow::Owned("_window_end".to_string()),
                    Value::Int(window_start + self.duration),
                );

                windowed_rows.push(Arc::new(windowed_row));
            }
        }
    }

    /// Build output from all remaining windows (called when input is exhausted)
    fn build_remaining_output(&mut self) -> Vec<Row> {
        let mut all_rows = Vec::new();

        // Sort windows by start time for deterministic output
        let mut window_starts: Vec<_> = self.windows.keys().copied().collect();
        window_starts.sort();

        for window_start in window_starts {
            if let Some(rows) = self.windows.remove(&window_start) {
                for arc_row in rows {
                    // Convert Arc<Row> back to Row (clone if shared)
                    all_rows.push(Arc::try_unwrap(arc_row).unwrap_or_else(|arc| (*arc).clone()));
                }
            }
        }

        all_rows
    }
}

#[async_trait]
impl Operator for WindowOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        const BATCH_SIZE: usize = 1000;

        loop {
            // First, drain any buffered output
            if !self.output_buffer.is_empty() {
                let batch: Vec<Row> = self
                    .output_buffer
                    .drain(..self.output_buffer.len().min(BATCH_SIZE))
                    .collect();
                return Ok(Some(batch));
            }

            // If input is exhausted, emit remaining windows
            if self.input_exhausted {
                if self.windows.is_empty() {
                    return Ok(None);
                }
                // Emit all remaining windows
                let remaining = self.build_remaining_output();
                if remaining.is_empty() {
                    return Ok(None);
                }
                self.output_buffer = remaining;
                continue;
            }

            // Process input and periodically emit completed windows
            match self.input.next_batch().await? {
                Some(batch) => {
                    for row in batch {
                        self.process_row(row);
                    }

                    // Try to emit completed windows based on watermark
                    let completed = self.emit_completed_windows();
                    if !completed.is_empty() {
                        self.output_buffer = completed;
                        // Continue loop to drain output_buffer
                    }
                }
                None => {
                    self.input_exhausted = true;
                    // Continue loop to emit remaining windows
                }
            }
        }
    }

    fn segments_scanned(&self) -> usize {
        self.input.segments_scanned()
    }

    fn children(&self) -> Vec<&dyn Operator> {
        vec![self.input.as_ref()]
    }
}

/// Convert a Value to nanoseconds timestamp
fn timestamp_to_nanos(value: &Value) -> Option<i64> {
    match value {
        Value::Timestamp(ts) => Some(ts.timestamp_nanos_opt().unwrap_or(0)),
        Value::Int(n) => Some(*n),
        Value::Duration(n) => Some(*n),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::Span;

    fn test_field_ref() -> FieldRef {
        FieldRef::new(
            vec!["span".to_string(), "start_time".to_string()],
            Span::default(),
        )
    }

    #[test]
    fn test_tumble_window_starts() {
        let op = WindowOperator::new(
            Box::new(MockOperator),
            WindowType::Tumble,
            1_000_000_000, // 1 second in nanos
            None,
            test_field_ref(),
        );

        // Timestamp at 1.5 seconds should go to window starting at 1 second
        let windows = op.get_window_starts(1_500_000_000);
        assert_eq!(windows, vec![1_000_000_000]);

        // Timestamp at exactly 2 seconds should go to window starting at 2 seconds
        let windows = op.get_window_starts(2_000_000_000);
        assert_eq!(windows, vec![2_000_000_000]);
    }

    #[test]
    fn test_hop_window_starts() {
        let op = WindowOperator::new(
            Box::new(MockOperator),
            WindowType::Hop,
            2_000_000_000,       // 2 second window
            Some(1_000_000_000), // 1 second slide
            test_field_ref(),
        );

        // Timestamp at 1.5 seconds should be in windows starting at 0 and 1 second
        let mut windows = op.get_window_starts(1_500_000_000);
        windows.sort();
        assert_eq!(windows, vec![0, 1_000_000_000]);

        // Timestamp at 2.5 seconds should be in windows starting at 1 and 2 seconds
        let mut windows = op.get_window_starts(2_500_000_000);
        windows.sort();
        assert_eq!(windows, vec![1_000_000_000, 2_000_000_000]);
    }

    // Mock operator for testing
    struct MockOperator;

    #[async_trait]
    impl Operator for MockOperator {
        async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
            Ok(None)
        }
    }
}
