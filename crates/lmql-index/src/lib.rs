//! LMQL Index Layer
//!
//! This crate provides:
//! - trace_id index for fast trace lookup (with sled persistence)
//! - Time bucket utilities for partitioning
//! - Partition index for time-range queries
//! - Integration with bf-tree (future) or HashMap fallback

pub mod partition_index;
pub mod time_bucket;
pub mod trace_index;

pub use partition_index::PartitionIndex;
pub use time_bucket::{BucketRange, TimeBucket};
pub use trace_index::{IndexStats, TraceIndex, TraceLocation};
