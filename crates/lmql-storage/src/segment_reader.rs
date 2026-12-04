//! Streaming, projected and filtered segment scans.
//!
//! [`SegmentReader::scan`] returns a stream of Arrow `RecordBatch`es in the
//! logical span schema ([`crate::columnar::span_schema`]) restricted to the
//! requested columns.
//!
//! - **v2 (Vortex)**: the projection and the [`ScanFilter`] are pushed into the
//!   Vortex scan. Vortex prunes chunks with its zone maps and evaluates the
//!   predicate on the encoded data; only the needed column chunks are fetched
//!   (ranged reads through [`ObjectStorageReadAt`]).
//! - **v1 (legacy rkyv)**: the whole object is read and decoded, then the same
//!   filter and projection are applied in memory. Results are identical.

use crate::backend::ObjectStorage;
use crate::columnar::{self, col};
use crate::segment::{Segment, SegmentFormat};
use crate::vortex_io::{self, ObjectStorageReadAt};
use arrow::record_batch::RecordBatch;
use bytes::Bytes;
use futures::stream::{self, BoxStream};
use futures::{StreamExt, TryStreamExt};
use lmql_core::{Error, Result, Span, SpanStatus};
use std::sync::Arc;
use vortex::expr::{and_collect, col as vcol, eq, gt_eq, lit, lt_eq, root, select, Expression};
use vortex::scalar::Scalar;

/// Row filter pushed into segment scans.
///
/// Every condition is optional; set conditions are AND-ed. Time bounds are
/// inclusive nanoseconds since the epoch.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScanFilter {
    pub start_time_min_ns: Option<i64>,
    pub start_time_max_ns: Option<i64>,
    pub end_time_min_ns: Option<i64>,
    pub end_time_max_ns: Option<i64>,
    pub project: Option<String>,
    pub service_name: Option<String>,
    /// OTLP status code (0 unset, 1 ok, 2 error).
    pub status_code: Option<u8>,
    pub name: Option<String>,
    /// [`crate::media::Modality`] as `u8`.
    pub modality: Option<u8>,
}

impl ScanFilter {
    /// A filter that keeps every row.
    pub fn all() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Restrict to one project.
    pub fn with_project(mut self, project: impl Into<String>) -> Self {
        self.project = Some(project.into());
        self
    }

    /// Evaluate the filter on a decoded span (reference semantics).
    pub fn matches(&self, span: &Span) -> bool {
        let start = span.start_time.timestamp_nanos_opt().unwrap_or(i64::MIN);
        let end = span.end_time.timestamp_nanos_opt().unwrap_or(i64::MAX);
        if self.start_time_min_ns.is_some_and(|t| start < t)
            || self.start_time_max_ns.is_some_and(|t| start > t)
            || self.end_time_min_ns.is_some_and(|t| end < t)
            || self.end_time_max_ns.is_some_and(|t| end > t)
        {
            return false;
        }
        if self.project.as_ref().is_some_and(|p| &span.project != p) {
            return false;
        }
        if let Some(svc) = &self.service_name {
            if span.resource.service_name() != Some(svc.as_str()) {
                return false;
            }
        }
        if self
            .status_code
            .is_some_and(|c| columnar::status_code(&span.status) != c)
        {
            return false;
        }
        if self.name.as_ref().is_some_and(|n| &span.name != n) {
            return false;
        }
        if let Some(m) = self.modality {
            let media = crate::media::span_media(span);
            if crate::media::modality_of(&media).as_u8() != m {
                return false;
            }
        }
        true
    }

    /// Whether a segment's time bounds can contain matching rows.
    pub fn may_overlap(&self, min_start: i64, max_end: i64) -> bool {
        !(self.start_time_max_ns.is_some_and(|t| min_start > t)
            || self.end_time_min_ns.is_some_and(|t| max_end < t)
            || self.start_time_min_ns.is_some_and(|t| max_end < t))
    }

    /// The equivalent Vortex filter expression (None when empty).
    pub fn to_vortex_expr(&self) -> Option<Expression> {
        let ts = |ns: i64| {
            lit(Scalar::extension::<vortex::extension::datetime::Timestamp>(
                vortex::extension::datetime::TimestampOptions {
                    unit: vortex::extension::datetime::TimeUnit::Nanoseconds,
                    tz: Some(Arc::from("UTC")),
                },
                Scalar::from(ns),
            ))
        };
        let mut parts: Vec<Expression> = Vec::new();
        if let Some(t) = self.start_time_min_ns {
            parts.push(gt_eq(vcol(col::START_TIME_NS), ts(t)));
        }
        if let Some(t) = self.start_time_max_ns {
            parts.push(lt_eq(vcol(col::START_TIME_NS), ts(t)));
        }
        if let Some(t) = self.end_time_min_ns {
            parts.push(gt_eq(vcol(col::END_TIME_NS), ts(t)));
        }
        if let Some(t) = self.end_time_max_ns {
            parts.push(lt_eq(vcol(col::END_TIME_NS), ts(t)));
        }
        if let Some(p) = &self.project {
            parts.push(eq(vcol(col::PROJECT), lit(p.as_str())));
        }
        if let Some(s) = &self.service_name {
            parts.push(eq(vcol(col::SERVICE_NAME), lit(s.as_str())));
        }
        if let Some(c) = self.status_code {
            parts.push(eq(vcol(col::STATUS_CODE), lit(c)));
        }
        if let Some(n) = &self.name {
            parts.push(eq(vcol(col::NAME), lit(n.as_str())));
        }
        if let Some(m) = self.modality {
            parts.push(eq(vcol(col::MODALITY), lit(m)));
        }
        and_collect(parts)
    }
}

/// Where a segment's bytes come from.
#[derive(Clone)]
pub enum SegmentSource {
    /// Bytes already in memory.
    Bytes(Bytes),
    /// An object in storage, read with ranged requests (v2) or whole (v1).
    Object {
        storage: Arc<dyn ObjectStorage>,
        key: String,
        /// Object size if known (e.g. from the manifest); saves a `HEAD`.
        size: Option<u64>,
    },
}

impl SegmentSource {
    pub fn object(storage: Arc<dyn ObjectStorage>, key: impl Into<String>) -> Self {
        SegmentSource::Object {
            storage,
            key: key.into(),
            size: None,
        }
    }
}

/// Column projection: `None` means every column.
pub type Projection<'a> = Option<&'a [&'a str]>;

/// Projected, filtered segment scans.
pub struct SegmentReader;

impl SegmentReader {
    /// Scan a segment, returning record batches in the logical span schema
    /// restricted to `projection` (all columns when `None`).
    pub async fn scan(
        source: SegmentSource,
        projection: Projection<'_>,
        filter: &ScanFilter,
    ) -> Result<BoxStream<'static, Result<RecordBatch>>> {
        let columns: Vec<String> = match projection {
            Some(cols) => cols.iter().map(|c| c.to_string()).collect(),
            None => columnar::span_schema()
                .fields()
                .iter()
                .map(|f| f.name().clone())
                .collect(),
        };

        let format = match &source {
            SegmentSource::Bytes(b) => SegmentFormat::detect(b),
            SegmentSource::Object { key, .. } => {
                SegmentFormat::from_key(key).unwrap_or(SegmentFormat::V2Vortex)
            }
        };

        match format {
            SegmentFormat::V1Rkyv => {
                let bytes = match source {
                    SegmentSource::Bytes(b) => b,
                    SegmentSource::Object { storage, key, .. } => storage.get(&key).await?,
                };
                let segment = Segment::deserialize(&bytes)?;
                let spans: Vec<Span> = segment
                    .spans
                    .into_iter()
                    .filter(|s| filter.matches(s))
                    .collect();
                let batch = columnar::spans_to_record_batch(&spans)?;
                let schema = batch.schema();
                let idx = columns
                    .iter()
                    .map(|c| {
                        schema.index_of(c).map_err(|_| Error::Query {
                            reason: format!("unknown span column {}", c),
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                let batch = batch
                    .project(&idx)
                    .map_err(|e| Error::Serialization(e.to_string()))?;
                Ok(stream::once(async move { Ok(batch) }).boxed())
            }
            SegmentFormat::V2Vortex => Self::scan_v2(source, columns, filter).await,
        }
    }

    async fn scan_v2(
        source: SegmentSource,
        columns: Vec<String>,
        filter: &ScanFilter,
    ) -> Result<BoxStream<'static, Result<RecordBatch>>> {
        use vortex::file::OpenOptionsSessionExt;

        let session = vortex_io::tokio_session();
        let open = |e| Error::SegmentCorrupted {
            segment_id: "unknown".into(),
            reason: format!("invalid vortex file: {}", e),
        };
        let file = match source {
            SegmentSource::Bytes(b) => session
                .open_options()
                .open_buffer(vortex::buffer::ByteBuffer::copy_from(b.as_ref()))
                .map_err(open)?,
            SegmentSource::Object { storage, key, size } => {
                let mut read_at = ObjectStorageReadAt::new(storage, key);
                if let Some(size) = size {
                    read_at = read_at.with_size(size);
                }
                session
                    .open_options()
                    .open(Arc::new(read_at))
                    .await
                    .map_err(open)?
            }
        };

        let col_refs: Vec<&str> = columns.iter().map(|s| s.as_str()).collect();
        let schema = columnar::storage_schema_for(&col_refs)?;
        let dtype = file.dtype().clone();
        let bind = |e: Expression| {
            e.bind(&dtype)
                .and_then(|e| e.optimize_recursive())
                .map_err(|e| vortex_io::from_vortex_err("binding scan expression", e))
        };

        let projection = bind(select(
            columns.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
            root(),
        ))?;
        let mut scan = file
            .scan()
            .map_err(|e| vortex_io::from_vortex_err("scan", e))?
            .with_projection(projection);
        if let Some(expr) = filter.to_vortex_expr() {
            scan = scan.with_filter(bind(expr)?);
        }
        let stream = scan
            .into_record_batch_stream(schema)
            .map_err(|e| vortex_io::from_vortex_err("scan", e))?;

        Ok(stream
            .map_err(|e| Error::SegmentCorrupted {
                segment_id: "unknown".into(),
                reason: format!("decode: {}", e),
            })
            .and_then(|batch| async move { columnar::from_storage_batch(&batch) })
            .boxed())
    }

    /// Scan and decode into spans (partial spans when projected).
    pub async fn scan_spans(
        source: SegmentSource,
        projection: Projection<'_>,
        filter: &ScanFilter,
    ) -> Result<Vec<Span>> {
        let mut stream = Self::scan(source, projection, filter).await?;
        let mut spans = Vec::new();
        while let Some(batch) = stream.next().await {
            spans.extend(columnar::record_batch_to_spans(&batch?)?);
        }
        Ok(spans)
    }
}

/// Columns needed to rebuild a span for query evaluation without its
/// attribute lists, events, links or media (the "core" projection).
pub const CORE_COLUMNS: &[&str] = &[
    col::TRACE_ID,
    col::SPAN_ID,
    col::PARENT_SPAN_ID,
    col::TRACE_FLAGS,
    col::TRACE_STATE,
    col::PROJECT,
    col::SERVICE_NAME,
    col::NAME,
    col::KIND,
    col::STATUS_CODE,
    col::STATUS_MESSAGE,
    col::START_TIME_NS,
    col::END_TIME_NS,
    col::DURATION_NS,
];

/// Map a status filter value to its OTLP code.
pub fn status_code_of(status: &SpanStatus) -> u8 {
    columnar::status_code(status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{LocalFsBackend, MemoryBackend};
    use chrono::{Duration, TimeZone, Utc};
    use lmql_core::Resource;

    fn spans() -> Vec<Span> {
        let base = Utc.timestamp_nanos(1_700_000_000_000_000_000);
        (0..3000i64)
            .map(|i| {
                let mut s = Span::new(format!("op.{}", i % 5), format!("p{}", i % 2))
                    .with_start_time(base + Duration::milliseconds(i))
                    .with_end_time(base + Duration::milliseconds(i) + Duration::microseconds(i))
                    .with_resource(
                        Resource::new().with_attribute("service.name", format!("svc{}", i % 3)),
                    )
                    .with_attribute("i", i)
                    .with_attribute("payload", "x".repeat(200));
                if i % 7 == 0 {
                    s = s.with_error("e");
                }
                s
            })
            .collect()
    }

    fn filters() -> Vec<ScanFilter> {
        let base = 1_700_000_000_000_000_000i64;
        vec![
            ScanFilter::default(),
            ScanFilter::default().with_project("p1"),
            ScanFilter {
                start_time_min_ns: Some(base + 1_000 * 1_000_000),
                start_time_max_ns: Some(base + 1_500 * 1_000_000),
                ..Default::default()
            },
            ScanFilter {
                end_time_min_ns: Some(base + 2_990 * 1_000_000),
                ..Default::default()
            },
            ScanFilter {
                service_name: Some("svc2".into()),
                status_code: Some(2),
                ..Default::default()
            },
            ScanFilter {
                name: Some("op.3".into()),
                project: Some("p1".into()),
                ..Default::default()
            },
            ScanFilter {
                name: Some("missing".into()),
                ..Default::default()
            },
            ScanFilter {
                modality: Some(0),
                ..Default::default()
            },
        ]
    }

    #[tokio::test]
    async fn test_pushdown_matches_full_decode() {
        let segment = Segment::new(spans());
        let v2 = Bytes::from(segment.serialize().unwrap());
        let v1 = Bytes::from(segment.serialize_v1().unwrap());
        for filter in filters() {
            let expected: Vec<Span> = segment
                .spans
                .iter()
                .filter(|s| filter.matches(s))
                .cloned()
                .collect();
            let got = SegmentReader::scan_spans(SegmentSource::Bytes(v2.clone()), None, &filter)
                .await
                .unwrap();
            assert_eq!(got, expected, "v2 filter {:?}", filter);
            let got_v1 = SegmentReader::scan_spans(SegmentSource::Bytes(v1.clone()), None, &filter)
                .await
                .unwrap();
            assert_eq!(got_v1.len(), expected.len(), "v1 filter {:?}", filter);
        }
    }

    #[tokio::test]
    async fn test_projection() {
        let segment = Segment::new(spans());
        let v2 = Bytes::from(segment.serialize().unwrap());
        let mut stream = SegmentReader::scan(
            SegmentSource::Bytes(v2),
            Some(&[col::NAME, col::START_TIME_NS]),
            &ScanFilter::default(),
        )
        .await
        .unwrap();
        let mut rows = 0;
        while let Some(batch) = stream.next().await {
            let batch = batch.unwrap();
            assert_eq!(batch.num_columns(), 2);
            assert_eq!(batch.schema().field(0).name(), col::NAME);
            rows += batch.num_rows();
        }
        assert_eq!(rows, 3000);
    }

    /// Spans with incompressible payloads so the file is much larger than
    /// Vortex's 64 KiB initial tail read.
    fn big_spans() -> Vec<Span> {
        let mut x: u64 = 0x9E3779B97F4A7C15;
        spans()
            .into_iter()
            .map(|s| {
                let payload: String = (0..8)
                    .map(|_| {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        format!("{:016x}", x)
                    })
                    .collect();
                s.with_attribute("payload", payload)
            })
            .collect()
    }

    async fn check_ranged(storage: Arc<dyn ObjectStorage>) {
        let segment = Segment::new(big_spans());
        let bytes = segment.serialize().unwrap();
        let total = bytes.len() as u64;
        let key = segment.metadata.storage_key();
        storage.put(&key, Bytes::from(bytes)).await.unwrap();

        // Projected scan through the adapter: fetches far less than the file.
        let read_at = ObjectStorageReadAt::new(storage.clone(), key.clone())
            .with_coalesce_config(vortex::io::CoalesceConfig::new(0, 64 * 1024));
        let stats = read_at.stats();
        assert!(total > 256 * 1024, "test file too small: {}", total);
        let session = vortex_io::tokio_session();
        use vortex::file::OpenOptionsSessionExt;
        // Small initial (tail) read so the test file is much larger than it.
        let file = session
            .open_options()
            .with_initial_read_size(4 * 1024)
            .open(Arc::new(read_at))
            .await
            .unwrap();
        let projection = select(vec![col::NAME], root())
            .bind(file.dtype())
            .unwrap()
            .optimize_recursive()
            .unwrap();
        let schema = columnar::storage_schema_for(&[col::NAME]).unwrap();
        let batches: Vec<_> = file
            .scan()
            .unwrap()
            .with_projection(projection)
            .into_record_batch_stream(schema)
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(batches.iter().map(|b| b.num_rows()).sum::<usize>(), 3000);
        assert!(stats.requests() >= 1);
        assert!(
            stats.bytes() < total / 2,
            "projected scan read {} of {} bytes",
            stats.bytes(),
            total
        );

        // Full scan through SegmentReader returns everything.
        let got = SegmentReader::scan_spans(
            SegmentSource::object(storage.clone(), key),
            None,
            &ScanFilter::default(),
        )
        .await
        .unwrap();
        assert_eq!(got, segment.spans);
    }

    #[tokio::test]
    async fn test_ranged_reads_memory_backend() {
        check_ranged(Arc::new(MemoryBackend::new())).await;
    }

    #[tokio::test]
    async fn test_ranged_reads_local_backend() {
        let dir = tempfile::TempDir::new().unwrap();
        check_ranged(Arc::new(LocalFsBackend::new(dir.path()).await.unwrap())).await;
    }

    #[tokio::test]
    async fn test_ranged_reads_s3_backend_in_memory_store() {
        let s3 = crate::s3::S3Backend::from_store(Arc::new(object_store::memory::InMemory::new()));
        check_ranged(Arc::new(s3)).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_scan_v1_object() {
        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let segment = Segment::new(spans());
        let key = segment.metadata.legacy_storage_key();
        storage
            .put(&key, Bytes::from(segment.serialize_v1().unwrap()))
            .await
            .unwrap();
        let got = SegmentReader::scan_spans(
            SegmentSource::object(storage, key),
            Some(CORE_COLUMNS),
            &ScanFilter::default().with_project("p0"),
        )
        .await
        .unwrap();
        assert_eq!(got.len(), 1500);
        assert!(got
            .iter()
            .all(|s| s.project == "p0" && s.attributes.is_empty()));
    }
}
