//! LMQL Benchmarking Suite
//!
//! Provides utilities for benchmarking LMQL ingestion and query performance:
//! - Data generation for reproducible test workloads
//! - MinIO container management for S3 testing
//! - Benchmark harness for end-to-end testing

pub mod datagen;
pub mod harness;
pub mod minio;

pub use datagen::{GeneratorConfig, SpanGenerator};
pub use harness::BenchmarkHarness;
pub use minio::MinioConfig;
