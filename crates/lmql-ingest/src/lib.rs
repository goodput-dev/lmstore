//! LMQL Ingest Pipeline
//!
//! This crate provides:
//! - OTLP/gRPC receiver for OpenTelemetry spans
//! - Write-ahead log (WAL) using sled
//! - Distributed hot WAL with S3 storage and Redis coordination
//! - In-memory hot index for sub-second queries
//! - Cluster management for node discovery and heartbeats
//! - Compaction from hot WAL to cold segments
//! - Span normalization and validation
//! - Segment builder (WAL → segment)
//! - Segment flusher (segment → storage)
//! - Full pipeline orchestration (local and distributed)

pub mod builder;
pub mod cluster;
pub mod compactor;
pub mod distributed_pipeline;
pub mod distributed_wal;
pub mod flusher;
pub mod hot_index;
pub mod otlp;
pub mod pipeline;
pub mod profiles;
pub mod receiver;
pub mod records;
pub mod validator;
pub mod wal;
pub mod wal_coordinator;

pub use builder::{BuildResult, RecoveryStats, SegmentBuilder};
pub use cluster::{
    ClusterConfig, ClusterManager, ClusterManagerBuilder, NodeInfo, NodeRole, NodeStatus,
};
pub use compactor::{CompactionConfig, CompactionManager, CompactionStats};
pub use distributed_pipeline::{
    DistributedIngestPipeline, DistributedIngestResult, DistributedPipelineBuilder,
    DistributedPipelineConfig, DistributedPipelineStats,
};
pub use distributed_wal::{DistributedHotWal, DistributedWalConfig, WalFileMeta, WireWalFile};
pub use flusher::{FlushStats, SegmentFlusher};
pub use hot_index::HotIndex;
pub use otlp::{OtlpReceiver, OtlpStats};
pub use pipeline::{IngestPipeline, IngestResult, PipelineConfig, PipelineStats, RecoveryResult};
pub use profiles::{Deduper, Profile, ProfileSet};
pub use receiver::{SpanReceiver, SpanSender};
pub use records::{RecordBuffer, RecordPipelines};
pub use validator::{SpanValidator, ValidationStats};
pub use wal::Wal;
pub use wal_coordinator::{
    MockWalCoordinator, ShardReplicaInfo, WalCoordinator, WalCoordinatorTrait,
};
