//! Query operators

mod aggregate;
mod distinct;
mod filter;
mod having;
mod limit;
mod pattern_match;
mod project;
mod scan;
mod sort;
mod to_traces;
mod trace_scan;
mod window;

pub use aggregate::HashAggregateOperator;
pub use distinct::DistinctOperator;
pub use filter::FilterOperator;
pub use having::HavingFilterOperator;
pub use limit::LimitOperator;
pub use pattern_match::PatternMatchOperator;
pub use project::ProjectOperator;
pub use scan::SpanScanOperator;
pub use sort::SortOperator;
pub use to_traces::ToTracesOperator;
pub use trace_scan::TraceScanOperator;
pub use window::WindowOperator;

use async_trait::async_trait;
use lmql_core::Result;

use super::Row;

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
}
