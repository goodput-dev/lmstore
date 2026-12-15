//! LMQL Core Types and Utilities
//!
//! This crate provides the foundational types for LMQL:
//! - Span and trace data model (OpenTelemetry-aligned)
//! - Error types
//! - Configuration
//! - Metrics (Prometheus)
//! - Circuit breaker for resilience

pub mod circuit_breaker;
pub mod config;
pub mod error;
pub mod metrics;
pub mod retry;
pub mod rkyv_wrappers;
pub mod span;

pub use circuit_breaker::{
    CircuitBreaker, CircuitBreakerConfig, CircuitBreakerError, CircuitBreakerMetrics, CircuitState,
};
pub use config::{
    AuthConfig, CompactionConfig, Config, DistributedConfig, IngestKeyConfig, MaintenanceConfig,
    NodeMode, QueryConfig, StorageBackend, TlsConfig,
};
pub use error::{Error, Result};
pub use retry::{
    with_retry, with_retry_all, with_retry_transient, IsTransient, RetryPolicy, RetryResult,
};
pub use span::{
    AttributeValue, Resource, Span, SpanContext, SpanEvent, SpanId, SpanKind, SpanLink, SpanStatus,
    TraceId,
};
