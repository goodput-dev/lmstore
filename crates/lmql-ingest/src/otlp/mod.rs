//! OTLP gRPC receiver implementation
//!
//! This module implements the OpenTelemetry Protocol (OTLP) TraceService,
//! LogsService and MetricsService for gRPC (port 4317), and the export
//! handler the OTLP/HTTP receiver (port 4318, in the server) shares.
//!
//! # Example
//!
//! ```no_run
//! use lmql_ingest::otlp::OtlpReceiver;
//! use lmql_ingest::SpanReceiver;
//!
//! # async fn run() -> Result<(), tonic::transport::Error> {
//! let (_rx, tx) = SpanReceiver::new(1000);
//! let receiver = OtlpReceiver::new(tx, "default-project");
//!
//! // Serve OTLP/gRPC.
//! tonic::transport::Server::builder()
//!     .add_service(receiver.into_service())
//!     .serve("0.0.0.0:4317".parse().unwrap())
//!     .await
//! # }
//! ```

pub mod convert;
pub mod handler;
pub mod records;
pub mod service;

pub use convert::ConversionError;
pub use handler::{
    ExportError, ExportRequest, ExportResponse, IngestContext, IngestScope, OtlpHandler, OtlpStats,
    PROJECT_HEADER,
};
pub use service::OtlpReceiver;
