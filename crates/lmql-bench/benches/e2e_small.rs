//! Small end-to-end benchmark
//!
//! Tests the full pipeline (ingest -> S3 storage -> query) with minimal data
//! (~1000 spans, ~2MB) to avoid disk space issues while still exercising the
//! complete system.

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use criterion::{criterion_group, criterion_main, Criterion};
use lmql_bench::{BenchmarkHarness, GeneratorConfig, MinioConfig, SpanGenerator};
use std::time::Instant;

/// Small config optimized for E2E testing with minimal disk usage
fn small_config() -> GeneratorConfig {
    GeneratorConfig {
        span_count: 1000,
        trace_depth_range: (1, 3),
        spans_per_trace_range: (2, 5),
        service_count: 3,
        operation_variety: 10,
        attribute_count_range: (2, 4),
        error_rate: 0.05,
        seed: Some(42),
        project: "e2e-small".to_string(),
    }
}

/// Full pipeline benchmark: ingest -> flush to S3 -> query
fn e2e_full_pipeline(c: &mut Criterion) {
    let rt = tokio::runtime::Runtime::new().unwrap();

    // Check if MinIO is available
    let minio_available = rt.block_on(async {
        let config = MinioConfig::from_env();
        config.is_available().await
    });

    if !minio_available {
        eprintln!("MinIO not available, skipping S3 E2E benchmarks");
        return;
    }

    let mut group = c.benchmark_group("e2e_small");

    // Full pipeline: ingest + flush + query
    group.bench_function("full_pipeline", |b| {
        b.iter_custom(|iters| {
            let mut total = std::time::Duration::ZERO;
            for _ in 0..iters {
                let start = Instant::now();
                rt.block_on(async {
                    // Setup
                    let minio_config = MinioConfig::from_env();
                    let harness = BenchmarkHarness::with_s3(minio_config).await.unwrap();

                    // Ingest
                    let mut pipeline = harness.create_pipeline().await.unwrap();
                    let mut generator = SpanGenerator::new(small_config());
                    let spans = generator.generate_all();
                    pipeline.ingest(spans).await.unwrap();
                    pipeline.flush().await.unwrap();

                    // Query
                    let executor = harness.create_executor().await.unwrap();
                    executor
                        .execute("from spans() | limit 100")
                        .await
                        .unwrap();
                });
                total += start.elapsed();
            }
            total
        });
    });

    group.finish();
}

/// Query-only benchmarks with pre-loaded data
fn e2e_queries(c: &mut Criterion) {
    let rt = tokio::runtime::Runtime::new().unwrap();

    // Check if MinIO is available
    let minio_available = rt.block_on(async {
        let config = MinioConfig::from_env();
        config.is_available().await
    });

    if !minio_available {
        eprintln!("MinIO not available, skipping S3 query benchmarks");
        return;
    }

    // Setup: create harness with pre-populated data
    let executor = rt.block_on(async {
        let minio_config = MinioConfig::from_env();
        let harness = BenchmarkHarness::with_s3(minio_config).await.unwrap();
        let mut pipeline = harness.create_pipeline().await.unwrap();

        // Ingest test data
        harness
            .ingest_test_data(&mut pipeline, small_config())
            .await
            .unwrap();

        harness.create_executor().await.unwrap()
    });

    let mut group = c.benchmark_group("e2e_small_query");

    // Simple scan
    group.bench_function("scan_limit_100", |b| {
        b.iter_custom(|iters| {
            let mut total = std::time::Duration::ZERO;
            for _ in 0..iters {
                let start = Instant::now();
                rt.block_on(async {
                    executor
                        .execute("from spans() | limit 100")
                        .await
                        .unwrap()
                });
                total += start.elapsed();
            }
            total
        });
    });

    // Filter by duration
    group.bench_function("filter_duration", |b| {
        b.iter_custom(|iters| {
            let mut total = std::time::Duration::ZERO;
            for _ in 0..iters {
                let start = Instant::now();
                rt.block_on(async {
                    executor
                        .execute("from spans() | where span.duration_ms > 100 | limit 50")
                        .await
                        .unwrap()
                });
                total += start.elapsed();
            }
            total
        });
    });

    // Aggregation
    group.bench_function("aggregate_by_service", |b| {
        b.iter_custom(|iters| {
            let mut total = std::time::Duration::ZERO;
            for _ in 0..iters {
                let start = Instant::now();
                rt.block_on(async {
                    executor
                        .execute("from spans() | summarize count() by span.resource.service_name")
                        .await
                        .unwrap()
                });
                total += start.elapsed();
            }
            total
        });
    });

    group.finish();
}

criterion_group!(benches, e2e_full_pipeline, e2e_queries);
criterion_main!(benches);
