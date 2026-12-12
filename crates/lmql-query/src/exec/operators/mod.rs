//! Query operators

mod aggregate;
mod anomaly;
mod cte;
mod distinct;
mod filter;
mod hash_join;
mod having;
mod hot_scan;
mod limit;
mod nested_loop_join;
mod pattern_match;
mod project;
pub mod record_scan;
mod scan;
mod set_ops;
mod sort;
mod table_scan;
mod to_traces;
mod trace_scan;
mod window;
mod window_fn;

pub use aggregate::{compare_values, HashAggregateOperator};
pub use anomaly::AnomalyOperator;
pub use cte::{CTEContext, CTEScanOperator};
pub use distinct::DistinctOperator;
pub use filter::FilterOperator;
pub use hash_join::HashJoinOperator;
pub use having::HavingFilterOperator;
pub use hot_scan::{HotScanOperator, UnifiedScanOperator};
pub use limit::LimitOperator;
pub use nested_loop_join::NestedLoopJoinOperator;
pub use pattern_match::PatternMatchOperator;
pub use project::ProjectOperator;
pub use record_scan::RecordScanOperator;
pub use scan::SpanScanOperator;
pub use set_ops::{ExceptOperator, IntersectOperator, UnionOperator};
pub use sort::SortOperator;
pub use table_scan::{CsvScanOperator, ParquetScanOperator, TableScanOperator, VortexScanOperator};
pub use to_traces::ToTracesOperator;
pub use trace_scan::TraceScanOperator;
pub use window::WindowOperator;
pub use window_fn::WindowFunctionOperator;

use async_trait::async_trait;
use lmql_core::Result;
use std::time::{Duration, Instant};

use super::Row;

/// Runtime statistics collected by an operator during execution
#[derive(Debug, Clone, Default)]
pub struct OperatorStats {
    /// Number of rows received as input
    pub rows_in: usize,
    /// Number of rows produced as output
    pub rows_out: usize,
    /// Time spent in this operator (excluding child operators)
    pub elapsed: Duration,
    /// Optional details about the operator's work
    pub details: Option<String>,
}

impl OperatorStats {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn time_ms(&self) -> f64 {
        self.elapsed.as_secs_f64() * 1000.0
    }
}

/// Trait for query operators (volcano/iterator model)
#[async_trait]
pub trait Operator: Send + Sync {
    /// Get the next batch of rows
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>>;

    /// Get the number of segments scanned (for stats)
    fn segments_scanned(&self) -> usize {
        0
    }

    /// Get the number of segments skipped due to filtering (for stats)
    fn segments_skipped(&self) -> usize {
        0
    }

    /// Check if this operator has been cancelled (e.g., by LIMIT)
    fn is_cancelled(&self) -> bool {
        false
    }

    /// Signal this operator to stop producing data.
    /// Used by LIMIT to enable early termination.
    fn cancel(&mut self) {}

    /// Get the operator's runtime statistics.
    /// Returns None if the operator doesn't collect stats.
    fn stats(&self) -> Option<OperatorStats> {
        None
    }

    /// Get the operator's name for profiling
    fn operator_name(&self) -> &'static str {
        "Unknown"
    }

    /// Get the operator's type for profiling
    fn operator_type(&self) -> &'static str {
        "Unknown"
    }

    /// Get child operators for profile traversal.
    /// Returns references to child operators in the operator tree.
    fn children(&self) -> Vec<&dyn Operator> {
        vec![]
    }
}

/// A helper struct for timing operator execution
pub struct OperatorTimer {
    start: Instant,
    total: Duration,
}

impl OperatorTimer {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
            total: Duration::ZERO,
        }
    }

    /// Start timing
    pub fn start(&mut self) {
        self.start = Instant::now();
    }

    /// Stop timing and accumulate
    pub fn stop(&mut self) {
        self.total += self.start.elapsed();
    }

    /// Get total elapsed time
    pub fn elapsed(&self) -> Duration {
        self.total
    }
}

impl Default for OperatorTimer {
    fn default() -> Self {
        Self::new()
    }
}
