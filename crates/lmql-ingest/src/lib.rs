//! LMQL Ingest Pipeline
//!
//! This crate provides:
//! - OTLP/gRPC receiver for OpenTelemetry spans
//! - Write-ahead log (WAL) using sled
//! - Span normalization and validation
//! - Segment builder (WAL → segment)
//! - Segment flusher (segment → storage)
//! - Full pipeline orchestration

pub mod builder;
pub mod flusher;
pub mod otlp;
pub mod pipeline;
pub mod receiver;
pub mod validator;
pub mod wal;

pub use builder::{BuildResult, RecoveryStats, SegmentBuilder};
pub use flusher::{FlushStats, SegmentFlusher};
pub use otlp::{OtlpReceiver, OtlpStats};
pub use pipeline::{IngestPipeline, IngestResult, PipelineConfig, PipelineStats, RecoveryResult};
pub use receiver::{SpanReceiver, SpanSender};
pub use validator::{SpanValidator, ValidationStats};
pub use wal::Wal;
