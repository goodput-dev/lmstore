//! Query latency benchmarks
//!
//! Measures query execution time for different query types.

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use criterion::{criterion_group, criterion_main, Criterion};
use lmql_bench::{GeneratorConfig, BenchmarkHarness};
use std::time::Instant;

fn query_benchmark(c: &mut Criterion) {
    let rt = tokio::runtime::Runtime::new().unwrap();

    // Setup: create harness with pre-populated data
    let executor = rt.block_on(async {
        let harness = BenchmarkHarness::with_memory().await.unwrap();
        let mut pipeline = harness.create_pipeline().await.unwrap();

        // Ingest test data
        let config = GeneratorConfig {
            span_count: 10_000,
            seed: Some(42),
            ..Default::default()
        };
        harness.ingest_test_data(&mut pipeline, config).await.unwrap();

        harness.create_executor().await.unwrap()
    });

    let mut group = c.benchmark_group("query");

    // Q1: Simple scan with limit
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

    // Q2: Filter by attribute
    group.bench_function("filter_status_code", |b| {
        b.iter_custom(|iters| {
            let mut total = std::time::Duration::ZERO;
            for _ in 0..iters {
                let start = Instant::now();
                rt.block_on(async {
                    executor
                        .execute("from spans() | where span.attributes.http.status_code = 200 | limit 100")
                        .await
                        .unwrap()
                });
                total += start.elapsed();
            }
            total
        });
    });

    // Q3: Filter by duration
    group.bench_function("filter_duration", |b| {
        b.iter_custom(|iters| {
            let mut total = std::time::Duration::ZERO;
            for _ in 0..iters {
                let start = Instant::now();
                rt.block_on(async {
                    executor
                        .execute("from spans() | where span.duration_ms > 100 | limit 100")
                        .await
                        .unwrap()
                });
                total += start.elapsed();
            }
            total
        });
    });

    // Q4: Aggregation - count by service
    group.bench_function("aggregate_count_by_service", |b| {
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

    // Q5: Aggregation - p95 duration
    group.bench_function("aggregate_p95", |b| {
        b.iter_custom(|iters| {
            let mut total = std::time::Duration::ZERO;
            for _ in 0..iters {
                let start = Instant::now();
                rt.block_on(async {
                    executor
                        .execute("from spans() | summarize p95(span.duration_ms)")
                        .await
                        .unwrap()
                });
                total += start.elapsed();
            }
            total
        });
    });

    // Q6: Sort by duration
    group.bench_function("sort_by_duration", |b| {
        b.iter_custom(|iters| {
            let mut total = std::time::Duration::ZERO;
            for _ in 0..iters {
                let start = Instant::now();
                rt.block_on(async {
                    executor
                        .execute("from spans() | sort span.duration_ms desc | limit 100")
                        .await
                        .unwrap()
                });
                total += start.elapsed();
            }
            total
        });
    });

    // Q7: Project specific fields
    group.bench_function("project_fields", |b| {
        b.iter_custom(|iters| {
            let mut total = std::time::Duration::ZERO;
            for _ in 0..iters {
                let start = Instant::now();
                rt.block_on(async {
                    executor
                        .execute("from spans() | select span.name, span.duration_ms, span.resource.service_name | limit 1000")
                        .await
                        .unwrap()
                });
                total += start.elapsed();
            }
            total
        });
    });

    // Q8: Full-text search (match operator)
    group.bench_function("fulltext_match_single_word", |b| {
        b.iter_custom(|iters| {
            let mut total = std::time::Duration::ZERO;
            for _ in 0..iters {
                let start = Instant::now();
                rt.block_on(async {
                    executor
                        .execute(r#"from spans() | where span.attributes.message match "timeout" | limit 100"#)
                        .await
                        .unwrap()
                });
                total += start.elapsed();
            }
            total
        });
    });

    // Q9: Full-text search with multiple words
    group.bench_function("fulltext_match_multi_word", |b| {
        b.iter_custom(|iters| {
            let mut total = std::time::Duration::ZERO;
            for _ in 0..iters {
                let start = Instant::now();
                rt.block_on(async {
                    executor
                        .execute(r#"from spans() | where span.attributes.message match "database query" | limit 100"#)
                        .await
                        .unwrap()
                });
                total += start.elapsed();
            }
            total
        });
    });

    // Q10: Regex matching (for comparison)
    group.bench_function("regex_matches", |b| {
        b.iter_custom(|iters| {
            let mut total = std::time::Duration::ZERO;
            for _ in 0..iters {
                let start = Instant::now();
                rt.block_on(async {
                    executor
                        .execute(r#"from spans() | where span.attributes.message matches ".*timeout.*" | limit 100"#)
                        .await
                        .unwrap()
                });
                total += start.elapsed();
            }
            total
        });
    });

    // Q11: Full-text search with additional filter
    group.bench_function("fulltext_with_filter", |b| {
        b.iter_custom(|iters| {
            let mut total = std::time::Duration::ZERO;
            for _ in 0..iters {
                let start = Instant::now();
                rt.block_on(async {
                    executor
                        .execute(r#"from spans() | where span.attributes.message match "error" and span.duration_ms > 100 | limit 100"#)
                        .await
                        .unwrap()
                });
                total += start.elapsed();
            }
            total
        });
    });

    // Q12: Full-text search on error_message field
    group.bench_function("fulltext_error_message", |b| {
        b.iter_custom(|iters| {
            let mut total = std::time::Duration::ZERO;
            for _ in 0..iters {
                let start = Instant::now();
                rt.block_on(async {
                    executor
                        .execute(r#"from spans() | where span.attributes.error_message match "connection timeout" | limit 100"#)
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

fn query_with_s3_benchmark(c: &mut Criterion) {
    let rt = tokio::runtime::Runtime::new().unwrap();

    // Check if MinIO is available
    let minio_available = rt.block_on(async {
        let config = lmql_bench::MinioConfig::from_env();
        config.is_available().await
    });

    if !minio_available {
        return;
    }

    // Setup: create harness with S3 and pre-populated data
    let executor = rt.block_on(async {
        let config = lmql_bench::MinioConfig::from_env();
        let harness = BenchmarkHarness::with_s3(config).await.unwrap();
        let mut pipeline = harness.create_pipeline().await.unwrap();

        // Ingest test data
        let gen_config = GeneratorConfig {
            span_count: 10_000,
            seed: Some(42),
            ..Default::default()
        };
        harness.ingest_test_data(&mut pipeline, gen_config).await.unwrap();

        harness.create_executor().await.unwrap()
    });

    let mut group = c.benchmark_group("query_s3");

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

    group.bench_function("aggregate_count_by_service", |b| {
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

criterion_group!(benches, query_benchmark, query_with_s3_benchmark);
criterion_main!(benches);
