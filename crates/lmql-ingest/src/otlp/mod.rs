//! OTLP gRPC receiver implementation
//!
//! This module implements the OpenTelemetry Protocol (OTLP) TraceService
//! for receiving spans via gRPC on port 4317.
//!
//! # Example
//!
//! ```ignore
//! use lmql_ingest::otlp::OtlpReceiver;
//! use lmql_ingest::SpanReceiver;
//!
//! let (rx, tx) = SpanReceiver::new(1000);
//! let receiver = OtlpReceiver::new(tx, "default-project");
//!
//! // Create gRPC server
//! let server = tonic::transport::Server::builder()
//!     .add_service(receiver.into_service())
//!     .serve("0.0.0.0:4317".parse().unwrap());
//! ```

pub mod convert;
pub mod service;

pub use convert::ConversionError;
pub use service::{OtlpReceiver, OtlpStats};
