//! Ingestion throughput benchmarks
//!
//! Measures spans/second for different storage backends and batch sizes.

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use lmql_bench::{GeneratorConfig, SpanGenerator, BenchmarkHarness};
use std::time::Instant;

fn ingest_benchmark(c: &mut Criterion) {
    let rt = tokio::runtime::Runtime::new().unwrap();

    let mut group = c.benchmark_group("ingest");

    // Test different batch sizes with memory backend
    for size in [1_000, 10_000] {
        group.throughput(Throughput::Elements(size as u64));

        group.bench_with_input(
            BenchmarkId::new("memory", size),
            &size,
            |b, &size| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        // Setup outside timing
                        let harness = rt.block_on(async {
                            BenchmarkHarness::with_memory().await.unwrap()
                        });
                        let mut generator = SpanGenerator::new(GeneratorConfig {
                            span_count: size,
                            seed: Some(42),
                            ..Default::default()
                        });
                        let spans = generator.generate_all();

                        // Timed portion
                        let start = Instant::now();
                        rt.block_on(async {
                            let mut pipeline = harness.create_pipeline().await.unwrap();
                            pipeline.ingest(spans).await.unwrap();
                            pipeline.flush().await.unwrap();
                        });
                        total += start.elapsed();
                    }
                    total
                });
            },
        );
    }

    // Test with S3 backend if available
    let minio_available = rt.block_on(async {
        let config = lmql_bench::MinioConfig::from_env();
        config.is_available().await
    });

    if minio_available {
        for size in [1_000, 10_000] {
            group.throughput(Throughput::Elements(size as u64));

            group.bench_with_input(
                BenchmarkId::new("s3", size),
                &size,
                |b, &size| {
                    b.iter_custom(|iters| {
                        let mut total = std::time::Duration::ZERO;
                        for _ in 0..iters {
                            // Setup outside timing
                            let harness = rt.block_on(async {
                                let config = lmql_bench::MinioConfig::from_env();
                                BenchmarkHarness::with_s3(config).await.unwrap()
                            });
                            let mut generator = SpanGenerator::new(GeneratorConfig {
                                span_count: size,
                                seed: Some(42),
                                ..Default::default()
                            });
                            let spans = generator.generate_all();

                            // Timed portion
                            let start = Instant::now();
                            rt.block_on(async {
                                let mut pipeline = harness.create_pipeline().await.unwrap();
                                pipeline.ingest(spans).await.unwrap();
                                pipeline.flush().await.unwrap();
                            });
                            total += start.elapsed();
                        }
                        total
                    });
                },
            );
        }
    }

    group.finish();
}

criterion_group!(benches, ingest_benchmark);
criterion_main!(benches);
