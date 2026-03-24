//! LMQL Core Types and Utilities
//!
//! This crate provides the foundational types for LMQL:
//! - Span and trace data model (OpenTelemetry-aligned)
//! - Error types
//! - Configuration
//! - Metrics (Prometheus)

pub mod config;
pub mod error;
pub mod metrics;
pub mod rkyv_wrappers;
pub mod span;

pub use config::{CompactionConfig, Config};
pub use error::{Error, Result};
pub use span::{
    AttributeValue, Resource, Span, SpanContext, SpanEvent, SpanId, SpanKind, SpanLink, SpanStatus,
    TraceId,
};
