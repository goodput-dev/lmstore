//! Execution context for query execution

use lmql_index::{PartitionIndex, TraceIndex};
use lmql_storage::ObjectStorage;
use std::sync::Arc;

/// Execution context providing access to storage and indexes
pub struct ExecutionContext {
    /// Object storage for reading segments
    pub storage: Arc<dyn ObjectStorage>,
    /// Trace index for trace_id lookups
    pub trace_index: Option<Arc<TraceIndex>>,
    /// Partition index for time range queries
    pub partition_index: Option<Arc<PartitionIndex>>,
}

impl ExecutionContext {
    /// Create a new execution context
    pub fn new(storage: Arc<dyn ObjectStorage>) -> Self {
        Self {
            storage,
            trace_index: None,
            partition_index: None,
        }
    }

    /// Add a trace index
    pub fn with_trace_index(mut self, trace_index: Arc<TraceIndex>) -> Self {
        self.trace_index = Some(trace_index);
        self
    }

    /// Add a partition index
    pub fn with_partition_index(mut self, partition_index: Arc<PartitionIndex>) -> Self {
        self.partition_index = Some(partition_index);
        self
    }
}
