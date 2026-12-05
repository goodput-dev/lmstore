//! Storage benchmarks
//!
//! - Segment formats: rkyv v1 vs Vortex v2, with Parquet (arrow-rs, zstd) as
//!   a reference: encoded size, encode, full decode, and a filtered,
//!   projected scan. Sizes and the bytes a ranged v2 scan fetches are
//!   printed once to stderr (`segment_format_sizes`).
//! - Backends: memory vs S3 (MinIO, when `LMQL_MINIO_*` is reachable) for raw
//!   put/get/list.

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
                    rt.block_on(async { backend.get("bench/object").await.unwrap() });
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
                if backend
                    .put(&format!("bench/object_{}", size), data)
                    .await
                    .is_err()
                {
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
                            rt.block_on(async { backend.get(&key).await.unwrap() });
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
                rt.block_on(async { backend.list("bench/objects/").await.unwrap() });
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
                        rt.block_on(async { backend.list("bench/list_objects/").await.unwrap() });
                        total += start.elapsed();
                    }
                    total
                });
            });
        }
    }

    group.finish();
}

// ============================================================================
// Segment format comparison
// ============================================================================

mod formats {
    use super::*;
    use lmql_core::{AttributeValue, Span};
    use lmql_storage::columnar;
    use lmql_storage::segment_reader::{ScanFilter, SegmentReader, SegmentSource, CORE_COLUMNS};
    use lmql_storage::Segment;
    use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
    use parquet::arrow::{ArrowWriter, ProjectionMask};
    use parquet::basic::{Compression, ZstdLevel};
    use parquet::file::properties::WriterProperties;

    pub const SPANS: usize = 10_000;

    /// Datagen spans plus typical GenAI attributes.
    pub fn dataset() -> Vec<Span> {
        let mut generator = lmql_bench::SpanGenerator::new(lmql_bench::GeneratorConfig {
            span_count: SPANS,
            ..Default::default()
        });
        let mut spans = generator.generate_batch(SPANS);
        let models = ["gpt-4o", "claude-sonnet", "llama-3-70b"];
        for (i, span) in spans.iter_mut().enumerate() {
            if i % 2 == 0 {
                span.attributes.insert(
                    "gen_ai.request.model".into(),
                    AttributeValue::String(models[i % 3].into()),
                );
                span.attributes.insert(
                    "gen_ai.usage.input_tokens".into(),
                    AttributeValue::Int((i as i64 * 37) % 4000),
                );
                span.attributes.insert(
                    "gen_ai.usage.output_tokens".into(),
                    AttributeValue::Int((i as i64 * 11) % 1000),
                );
            }
        }
        spans
    }

    /// `name = <frequent name> AND start_time >= median` on the core columns.
    pub fn filter(segment: &Segment) -> ScanFilter {
        let mut starts: Vec<i64> = segment
            .spans
            .iter()
            .map(|s| s.start_time.timestamp_nanos_opt().unwrap())
            .collect();
        starts.sort();
        ScanFilter {
            names: Some(vec![segment.spans[0].name.clone()]),
            start_time: lmql_storage::segment_reader::I64Range {
                min: Some(starts[starts.len() / 2]),
                max: None,
            },
            ..Default::default()
        }
    }

    pub fn parquet_encode(spans: &[Span]) -> Vec<u8> {
        let batch = columnar::spans_to_record_batch(spans).unwrap();
        let props = WriterProperties::builder()
            .set_compression(Compression::ZSTD(ZstdLevel::default()))
            .build();
        let mut out = Vec::new();
        let mut writer = ArrowWriter::try_new(&mut out, batch.schema(), Some(props)).unwrap();
        writer.write(&batch).unwrap();
        writer.close().unwrap();
        out
    }

    pub fn parquet_decode(data: &Bytes) -> Vec<Span> {
        let reader = ParquetRecordBatchReaderBuilder::try_new(data.clone())
            .unwrap()
            .build()
            .unwrap();
        let mut spans = Vec::new();
        for batch in reader {
            spans.extend(columnar::record_batch_to_spans(&batch.unwrap()).unwrap());
        }
        spans
    }

    /// Parquet reference scan: column projection, then row filtering on the
    /// decoded rows (no row-group pruning or late materialization).
    pub fn parquet_scan(data: &Bytes, filter: &ScanFilter) -> usize {
        let builder = ParquetRecordBatchReaderBuilder::try_new(data.clone()).unwrap();
        let schema = builder.schema().clone();
        let indices: Vec<usize> = CORE_COLUMNS
            .iter()
            .map(|c| schema.index_of(c).unwrap())
            .collect();
        let mask = ProjectionMask::roots(builder.parquet_schema(), indices);
        let reader = builder.with_projection(mask).build().unwrap();
        let mut n = 0;
        for batch in reader {
            n += columnar::record_batch_to_spans(&batch.unwrap())
                .unwrap()
                .iter()
                .filter(|s| filter.matches(s))
                .count();
        }
        n
    }

    /// Memory backend that counts ranged/whole reads.
    #[derive(Default)]
    pub struct CountingStorage {
        inner: MemoryBackend,
        requests: std::sync::atomic::AtomicU64,
        bytes: std::sync::atomic::AtomicU64,
    }

    impl CountingStorage {
        pub fn reset(&self) {
            self.requests.store(0, std::sync::atomic::Ordering::Relaxed);
            self.bytes.store(0, std::sync::atomic::Ordering::Relaxed);
        }

        pub fn counts(&self) -> (u64, u64) {
            (
                self.requests.load(std::sync::atomic::Ordering::Relaxed),
                self.bytes.load(std::sync::atomic::Ordering::Relaxed),
            )
        }

        fn record(&self, n: usize) {
            self.requests
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.bytes
                .fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }

    #[async_trait::async_trait]
    impl ObjectStorage for CountingStorage {
        async fn put(&self, key: &str, data: Bytes) -> lmql_core::Result<()> {
            self.inner.put(key, data).await
        }
        async fn put_if_absent(&self, key: &str, data: Bytes) -> lmql_core::Result<bool> {
            self.inner.put_if_absent(key, data).await
        }
        async fn get(&self, key: &str) -> lmql_core::Result<Bytes> {
            let data = self.inner.get(key).await?;
            self.record(data.len());
            Ok(data)
        }
        async fn delete(&self, key: &str) -> lmql_core::Result<()> {
            self.inner.delete(key).await
        }
        async fn list(&self, prefix: &str) -> lmql_core::Result<Vec<String>> {
            self.inner.list(prefix).await
        }
        async fn exists(&self, key: &str) -> lmql_core::Result<bool> {
            self.inner.exists(key).await
        }
        async fn get_range(
            &self,
            key: &str,
            range: std::ops::Range<u64>,
        ) -> lmql_core::Result<Bytes> {
            let data = self.inner.get_range(key, range).await?;
            self.record(data.len());
            Ok(data)
        }
        async fn size(&self, key: &str) -> lmql_core::Result<u64> {
            self.inner.size(key).await
        }
    }

    pub async fn segment_scan(source: SegmentSource, filter: &ScanFilter) -> usize {
        SegmentReader::scan_spans(source, Some(CORE_COLUMNS), filter)
            .await
            .unwrap()
            .len()
    }
}

fn segment_format_benchmark(c: &mut Criterion) {
    use lmql_storage::Segment;

    let rt = tokio::runtime::Runtime::new().unwrap();
    let spans = formats::dataset();
    let segment = Segment::new(spans);
    let filter = formats::filter(&segment);

    let v1 = Bytes::from(segment.serialize_v1().unwrap());
    let v2 = Bytes::from(segment.serialize().unwrap());
    // The same file without range checksums (and so without a footer
    // checksum): isolates the cost of integrity checking.
    let v2_plain = Bytes::from(segment.serialize_without_checksums().unwrap());
    let pq = Bytes::from(formats::parquet_encode(&segment.spans));

    // Results must agree before timing anything.
    let expected = segment.spans.iter().filter(|s| filter.matches(s)).count();
    let v1_hits = rt.block_on(formats::segment_scan(
        lmql_storage::segment_reader::SegmentSource::Bytes(v1.clone()),
        &filter,
    ));
    let v2_hits = rt.block_on(formats::segment_scan(
        lmql_storage::segment_reader::SegmentSource::Bytes(v2.clone()),
        &filter,
    ));
    let pq_hits = formats::parquet_scan(&pq, &filter);
    assert!(expected > 0);
    // v1 holds millisecond timestamps, so the time bound can differ slightly.
    assert_eq!(v2_hits, expected);
    assert_eq!(pq_hits, expected);
    assert!(
        v1_hits.abs_diff(expected) <= 2,
        "{} vs {}",
        v1_hits,
        expected
    );

    // Ranged v2 scan from object storage: bytes actually fetched.
    let counting = Arc::new(formats::CountingStorage::default());
    rt.block_on(counting.put("bench/seg.vortex", v2.clone()))
        .unwrap();
    let store: Arc<dyn ObjectStorage> = counting.clone();
    counting.reset();
    let ranged_hits = rt.block_on(formats::segment_scan(
        lmql_storage::segment_reader::SegmentSource::object(store.clone(), "bench/seg.vortex"),
        &filter,
    ));
    assert_eq!(ranged_hits, expected);
    let (requests, fetched) = counting.counts();

    // As queries open files: size and footer checksum from the manifest.
    use lmql_storage::segment_reader::SegmentSource;
    use lmql_storage::SegmentEntry;
    rt.block_on(counting.put("bench/plain.vortex", v2_plain.clone()))
        .unwrap();
    let entry = SegmentEntry::for_segment(&segment, "bench/seg.vortex", &v2);
    let plain_entry = SegmentEntry::for_segment(&segment, "bench/plain.vortex", &v2_plain);
    assert!(entry.footer_checksum.is_some() && plain_entry.footer_checksum.is_none());
    counting.reset();
    assert_eq!(
        rt.block_on(formats::segment_scan(
            SegmentSource::for_entry(store.clone(), &entry),
            &filter
        )),
        expected
    );
    let (manifest_requests, manifest_fetched) = counting.counts();
    counting.reset();
    assert_eq!(
        rt.block_on(formats::segment_scan(
            SegmentSource::for_entry(store.clone(), &plain_entry),
            &filter
        )),
        expected
    );
    let (plain_requests, plain_fetched) = counting.counts();

    // The same scans against MinIO, when reachable.
    let minio: Option<Arc<dyn ObjectStorage>> = lmql_bench::MinioConfig::from_env()
        .create_backend()
        .ok()
        .map(|b| Arc::new(b) as Arc<dyn ObjectStorage>)
        .filter(|b| {
            rt.block_on(async {
                b.put("bench/seg.vortex", v2.clone()).await.is_ok()
                    && b.put("bench/plain.vortex", v2_plain.clone()).await.is_ok()
            })
        });

    eprintln!(
        "\nsegment_format_sizes ({} spans): v1_rkyv={} B, v2_vortex={} B, parquet_zstd={} B; \
         filtered scan matches {} rows; v2 ranged scan fetched {} B in {} requests ({:.1}% of file)",
        formats::SPANS,
        v1.len(),
        v2.len(),
        pq.len(),
        expected,
        fetched,
        requests,
        100.0 * fetched as f64 / v2.len() as f64
    );
    eprintln!(
        "v2 without checksums: {} B ({} B of checksum table and footer \
         difference); manifest-driven ranged scan fetched {} B in {} requests \
         ({} B in {} requests without checksums); MinIO: {}",
        v2_plain.len(),
        v2.len() as i64 - v2_plain.len() as i64,
        manifest_fetched,
        manifest_requests,
        plain_fetched,
        plain_requests,
        if minio.is_some() {
            "available"
        } else {
            "not reachable"
        }
    );

    let mut group = c.benchmark_group("segment_encode");
    group.throughput(Throughput::Elements(formats::SPANS as u64));
    group.bench_function("v1_rkyv", |b| b.iter(|| segment.serialize_v1().unwrap()));
    group.bench_function("v2_vortex", |b| b.iter(|| segment.serialize().unwrap()));
    group.bench_function("v2_vortex_no_checksums", |b| {
        b.iter(|| segment.serialize_without_checksums().unwrap())
    });
    group.bench_function("parquet_zstd", |b| {
        b.iter(|| formats::parquet_encode(&segment.spans))
    });
    group.finish();

    let mut group = c.benchmark_group("segment_decode");
    group.throughput(Throughput::Elements(formats::SPANS as u64));
    group.bench_function("v1_rkyv", |b| b.iter(|| Segment::deserialize(&v1).unwrap()));
    group.bench_function("v2_vortex", |b| {
        b.iter(|| Segment::deserialize(&v2).unwrap())
    });
    group.bench_function("v2_vortex_no_checksums", |b| {
        b.iter(|| Segment::deserialize(&v2_plain).unwrap())
    });
    group.bench_function("parquet_zstd", |b| b.iter(|| formats::parquet_decode(&pq)));
    group.finish();

    let mut group = c.benchmark_group("segment_filtered_scan");
    group.throughput(Throughput::Elements(formats::SPANS as u64));
    group.bench_function("v1_rkyv", |b| {
        b.iter(|| {
            rt.block_on(formats::segment_scan(
                lmql_storage::segment_reader::SegmentSource::Bytes(v1.clone()),
                &filter,
            ))
        })
    });
    group.bench_function("v2_vortex", |b| {
        b.iter(|| {
            rt.block_on(formats::segment_scan(
                lmql_storage::segment_reader::SegmentSource::Bytes(v2.clone()),
                &filter,
            ))
        })
    });
    group.bench_function("v2_vortex_ranged_reads", |b| {
        b.iter(|| {
            rt.block_on(formats::segment_scan(
                lmql_storage::segment_reader::SegmentSource::object(
                    store.clone(),
                    "bench/seg.vortex",
                ),
                &filter,
            ))
        })
    });
    group.bench_function("v2_vortex_no_checksums", |b| {
        b.iter(|| {
            rt.block_on(formats::segment_scan(
                SegmentSource::Bytes(v2_plain.clone()),
                &filter,
            ))
        })
    });
    group.bench_function("v2_vortex_ranged_manifest", |b| {
        b.iter(|| {
            rt.block_on(formats::segment_scan(
                SegmentSource::for_entry(store.clone(), &entry),
                &filter,
            ))
        })
    });
    group.bench_function("v2_vortex_ranged_manifest_no_checksums", |b| {
        b.iter(|| {
            rt.block_on(formats::segment_scan(
                SegmentSource::for_entry(store.clone(), &plain_entry),
                &filter,
            ))
        })
    });
    if let Some(minio) = &minio {
        group.bench_function("v2_vortex_ranged_minio", |b| {
            b.iter(|| {
                rt.block_on(formats::segment_scan(
                    SegmentSource::for_entry(minio.clone(), &entry),
                    &filter,
                ))
            })
        });
        group.bench_function("v2_vortex_ranged_minio_no_checksums", |b| {
            b.iter(|| {
                rt.block_on(formats::segment_scan(
                    SegmentSource::for_entry(minio.clone(), &plain_entry),
                    &filter,
                ))
            })
        });
    }
    group.bench_function("parquet_zstd", |b| {
        b.iter(|| formats::parquet_scan(&pq, &filter))
    });
    group.finish();
}

criterion_group!(
    benches,
    segment_format_benchmark,
    storage_put_benchmark,
    storage_get_benchmark,
    storage_list_benchmark
);
criterion_main!(benches);
