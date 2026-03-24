//! Storage backend comparison benchmarks
//!
//! Compares memory vs S3 backend performance for raw storage operations.

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use bytes::Bytes;
use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use lmql_storage::{MemoryBackend, ObjectStorage};
use std::sync::Arc;
use std::time::Instant;

fn storage_put_benchmark(c: &mut Criterion) {
    let rt = tokio::runtime::Runtime::new().unwrap();

    let mut group = c.benchmark_group("storage_put");

    // Test different object sizes
    let sizes = [1_024, 10_240, 102_400, 1_024_000]; // 1KB, 10KB, 100KB, 1MB

    for size in sizes {
        group.throughput(Throughput::Bytes(size as u64));

        // Memory backend
        group.bench_with_input(BenchmarkId::new("memory", size), &size, |b, &size| {
            let backend: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
            let data = Bytes::from(vec![0u8; size]);

            b.iter_custom(|iters| {
                let mut total = std::time::Duration::ZERO;
                for _ in 0..iters {
                    let data = data.clone();
                    let start = Instant::now();
                    rt.block_on(async {
                        backend.put("bench/object", data).await.unwrap();
                    });
                    total += start.elapsed();
                }
                total
            });
        });
    }

    // S3 backend if available
    let minio_config = lmql_bench::MinioConfig::from_env();
    if let Ok(backend) = minio_config.create_backend() {
        let backend: Arc<dyn ObjectStorage> = Arc::new(backend);

        // Verify connection
        let available = rt.block_on(async { backend.list("").await.is_ok() });

        if available {
            for size in sizes {
                group.throughput(Throughput::Bytes(size as u64));

                group.bench_with_input(BenchmarkId::new("s3", size), &size, |b, &size| {
                    let backend = backend.clone();
                    let data = Bytes::from(vec![0u8; size]);

                    b.iter_custom(|iters| {
                        let mut total = std::time::Duration::ZERO;
                        for _ in 0..iters {
                            let data = data.clone();
                            let start = Instant::now();
                            rt.block_on(async {
                                backend.put("bench/object", data).await.unwrap();
                            });
                            total += start.elapsed();
                        }
                        total
                    });
                });
            }
        }
    }

    group.finish();
}

fn storage_get_benchmark(c: &mut Criterion) {
    let rt = tokio::runtime::Runtime::new().unwrap();

    let mut group = c.benchmark_group("storage_get");

    let sizes = [1_024, 10_240, 102_400, 1_024_000];

    for size in sizes {
        group.throughput(Throughput::Bytes(size as u64));

        // Memory backend - pre-populate
        let backend: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let data = Bytes::from(vec![0u8; size]);
        rt.block_on(async {
            backend.put("bench/object", data).await.unwrap();
        });

        group.bench_with_input(BenchmarkId::new("memory", size), &size, |b, _| {
            let backend = backend.clone();
            b.iter_custom(|iters| {
                let mut total = std::time::Duration::ZERO;
                for _ in 0..iters {
                    let start = Instant::now();
                    rt.block_on(async {
                        backend.get("bench/object").await.unwrap()
                    });
                    total += start.elapsed();
                }
                total
            });
        });
    }

    // S3 backend if available
    let minio_config = lmql_bench::MinioConfig::from_env();
    if let Ok(backend) = minio_config.create_backend() {
        let backend: Arc<dyn ObjectStorage> = Arc::new(backend);

        // Pre-populate
        let populated = rt.block_on(async {
            for size in sizes {
                let data = Bytes::from(vec![0u8; size]);
                if backend.put(&format!("bench/object_{}", size), data).await.is_err() {
                    return false;
                }
            }
            true
        });

        if populated {
            for size in sizes {
                group.throughput(Throughput::Bytes(size as u64));

                group.bench_with_input(BenchmarkId::new("s3", size), &size, |b, &size| {
                    let backend = backend.clone();
                    let key = format!("bench/object_{}", size);

                    b.iter_custom(|iters| {
                        let mut total = std::time::Duration::ZERO;
                        for _ in 0..iters {
                            let key = key.clone();
                            let start = Instant::now();
                            rt.block_on(async {
                                backend.get(&key).await.unwrap()
                            });
                            total += start.elapsed();
                        }
                        total
                    });
                });
            }
        }
    }

    group.finish();
}

fn storage_list_benchmark(c: &mut Criterion) {
    let rt = tokio::runtime::Runtime::new().unwrap();

    let mut group = c.benchmark_group("storage_list");

    // Memory backend - pre-populate with multiple objects
    let backend: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
    rt.block_on(async {
        for i in 0..100 {
            backend
                .put(&format!("bench/objects/{}", i), Bytes::from("data"))
                .await
                .unwrap();
        }
    });

    group.bench_function("memory_100_objects", |b| {
        let backend = backend.clone();
        b.iter_custom(|iters| {
            let mut total = std::time::Duration::ZERO;
            for _ in 0..iters {
                let start = Instant::now();
                rt.block_on(async {
                    backend.list("bench/objects/").await.unwrap()
                });
                total += start.elapsed();
            }
            total
        });
    });

    // S3 backend if available
    let minio_config = lmql_bench::MinioConfig::from_env();
    if let Ok(backend) = minio_config.create_backend() {
        let backend: Arc<dyn ObjectStorage> = Arc::new(backend);

        // Pre-populate
        let populated = rt.block_on(async {
            for i in 0..100 {
                if backend
                    .put(&format!("bench/list_objects/{}", i), Bytes::from("data"))
                    .await
                    .is_err()
                {
                    return false;
                }
            }
            true
        });

        if populated {
            group.bench_function("s3_100_objects", |b| {
                let backend = backend.clone();
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        let start = Instant::now();
                        rt.block_on(async {
                            backend.list("bench/list_objects/").await.unwrap()
                        });
                        total += start.elapsed();
                    }
                    total
                });
            });
        }
    }

    group.finish();
}

criterion_group!(
    benches,
    storage_put_benchmark,
    storage_get_benchmark,
    storage_list_benchmark
);
criterion_main!(benches);
