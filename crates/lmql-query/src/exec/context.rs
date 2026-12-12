//! Execution context for query execution

use lmql_index::{NumericRangeIndex, PartitionIndex, TraceIndex};
use lmql_ingest::{DistributedHotWal, RecordPipelines};
use lmql_storage::ObjectStorage;
use std::collections::HashMap;
use std::sync::Arc;

use crate::catalog::TableRegistry;

/// Execution context providing access to storage and indexes
pub struct ExecutionContext {
    /// Object storage for reading segments
    pub storage: Arc<dyn ObjectStorage>,
    /// Trace index for trace_id lookups
    pub trace_index: Option<Arc<TraceIndex>>,
    /// Partition index for time range queries
    pub partition_index: Option<Arc<PartitionIndex>>,
    /// Distributed hot WAL for sub-second visibility (optional)
    pub hot_wal: Option<Arc<DistributedHotWal>>,
    /// Table registry for external tables
    pub table_registry: Arc<TableRegistry>,
    /// Numeric range indexes for latency/duration filtering
    pub numeric_indexes: HashMap<String, Arc<NumericRangeIndex>>,
    /// Push filters and column projection into segment scans (default on).
    /// Turning it off forces full decodes; results are identical.
    pub scan_pushdown: bool,
    /// Include archive-tier segments in scans (default off).
    pub include_archive: bool,
    /// Ingest buffers of events and metrics, so that `events()` and
    /// `metrics()` see records not yet flushed (None: storage only)
    pub records: Option<Arc<RecordPipelines>>,
}

impl ExecutionContext {
    /// Create a new execution context
    pub fn new(storage: Arc<dyn ObjectStorage>) -> Self {
        Self {
            storage,
            trace_index: None,
            partition_index: None,
            hot_wal: None,
            table_registry: Arc::new(TableRegistry::new()),
            numeric_indexes: HashMap::new(),
            scan_pushdown: true,
            include_archive: false,
            records: None,
        }
    }

    /// Enable or disable scan pushdown.
    pub fn with_scan_pushdown(mut self, enabled: bool) -> Self {
        self.scan_pushdown = enabled;
        self
    }

    /// Include archive-tier segments in scans.
    pub fn with_include_archive(mut self, include: bool) -> Self {
        self.include_archive = include;
        self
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

    /// Add a distributed hot WAL for sub-second visibility
    pub fn with_hot_wal(mut self, hot_wal: Arc<DistributedHotWal>) -> Self {
        self.hot_wal = Some(hot_wal);
        self
    }

    /// Read events and metrics through the ingest buffers
    pub fn with_records(mut self, records: Arc<RecordPipelines>) -> Self {
        self.records = Some(records);
        self
    }

    /// Add a table registry for external tables
    pub fn with_table_registry(mut self, table_registry: Arc<TableRegistry>) -> Self {
        self.table_registry = table_registry;
        self
    }

    /// Add a numeric range index for a field
    pub fn with_numeric_index(
        mut self,
        field_name: impl Into<String>,
        index: Arc<NumericRangeIndex>,
    ) -> Self {
        self.numeric_indexes.insert(field_name.into(), index);
        self
    }

    /// Get a numeric range index by field name
    pub fn numeric_index(&self, field_name: &str) -> Option<&Arc<NumericRangeIndex>> {
        self.numeric_indexes.get(field_name)
    }
}
