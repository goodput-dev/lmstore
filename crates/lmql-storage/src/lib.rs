//! LMQL Storage Layer
//!
//! This crate provides:
//! - Object storage abstraction (local filesystem, S3)
//! - Segment format with columnar statistics and checksums
//! - Manifest/snapshot protocol for atomic commits
//! - Compaction for merging small segments
//! - Wire format for rkyv zero-copy serialization

pub mod backend;
pub mod background;
pub mod columnar;
pub mod compactor;
pub mod manifest;
pub mod media;
pub mod s3;
pub mod segment;
pub mod segment_merger;
pub mod segment_reader;
pub mod segment_v1;
pub mod vortex_io;
pub mod wire;

pub use backend::{LocalFsBackend, MemoryBackend, ObjectStorage};
pub use background::{BackgroundCompactor, BackgroundCompactorBuilder, CompactionRunStats};
pub use compactor::{CompactionPolicy, CompactionStats, CompactionTask, Compactor};
pub use manifest::{Manifest, ManifestManager, SegmentEntry, StorageTier};
pub use s3::{S3Backend, S3Config};
pub use segment::{ColumnStats, Segment, SegmentId, SegmentMetadata};
pub use segment_merger::{MergeStats, SegmentMerger};
