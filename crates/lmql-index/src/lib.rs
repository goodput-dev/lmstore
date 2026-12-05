//! LMQL Index Layer
//!
//! This crate provides:
//! - trace_id index for fast trace lookup (with sled persistence)
//! - Time bucket utilities for partitioning
//! - Partition index for time-range queries
//! - Numeric range index for duration/latency filtering
//! - Full-text search index (Tantivy-based)
//! - Integration with bf-tree (future) or HashMap fallback

pub mod backfill;
pub mod maintenance;
pub mod numeric_range_index;
pub mod partition_index;
pub mod segment_hooks;
pub mod text_index;
pub mod time_bucket;
pub mod trace_index;

pub use backfill::{backfill_trace_index, BackfillOptions, BackfillReport};
pub use numeric_range_index::{NumericIndexEntry, NumericRangeIndex};
pub use partition_index::PartitionIndex;
pub use segment_hooks::IndexSet;
pub use text_index::{TextDocument, TextIndex, TextIndexConfig, TextIndexStats, TextSearchResult};
pub use time_bucket::{BucketRange, TimeBucket};
pub use trace_index::{IndexStats, TraceIndex, TraceLocation};
