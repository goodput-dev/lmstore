//! LMQL Storage Layer
//!
//! This crate provides:
//! - Object storage abstraction (local filesystem, S3)
//! - Segment format with columnar statistics and checksums
//! - Manifest/snapshot protocol for atomic commits
//! - Compaction for merging small segments
//! - Wire format for rkyv zero-copy serialization

pub mod attr_stats;
pub mod backend;
pub mod background;
pub mod blobs;
pub mod columnar;
pub mod compactor;
pub mod integrity;
pub mod lease;
pub mod lifecycle;
pub mod manifest;
pub mod media;
pub mod predicate;
pub mod records;
pub mod retention;
pub mod s3;
pub mod segment;
pub mod segment_merger;
pub mod segment_reader;
pub mod segment_v1;
pub mod vortex_io;
pub mod wire;

pub use backend::{LocalFsBackend, MemoryBackend, ObjectStorage};
pub use background::{BackgroundCompactor, BackgroundCompactorBuilder, CompactionRunStats};
pub use blobs::{get_blob, put_blob, BlobRef};
pub use compactor::{CompactionPolicy, CompactionStats, CompactionTask, Compactor};
pub use lifecycle::{NoopHook, SegmentLifecycleHook};
pub use manifest::{
    Manifest, ManifestManager, ManifestPruneReport, ManifestRetention, SegmentEntry, StorageTier,
};
pub use records::{
    EventRecord, MetricRecord, PrefixedStorage, RecordKind, RecordScanBounds, RecordStore,
    TelemetryRecord,
};
pub use retention::{apply_retention, delete_project, RetentionConfig, RetentionPolicy};
pub use s3::{S3Backend, S3Config};
pub use segment::{ColumnStats, Segment, SegmentId, SegmentMetadata};
pub use segment_merger::{MergeStats, SegmentMerger};
