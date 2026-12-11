//! Segment format for storing spans
//!
//! - **v2 (current, written)**: a Vortex file (`.vortex`), one row per span with
//!   the columnar schema from [`crate::columnar`]. Segment metadata, the
//!   semantic checksum and [`ColumnStats`] live in a Vortex metadata segment
//!   ([`SEGMENT_METADATA_KEY`]). See `docs/segment-format-v2.md`.
//! - **v1 (legacy, read-only)**: a single rkyv blob (`.seg`), see
//!   [`crate::segment_v1`].
//!
//! [`Segment::deserialize`] detects the format from the bytes, so callers do
//! not need to know which one they hold.

use crate::columnar;
use crate::vortex_io;
use chrono::{DateTime, Utc};
use lmql_core::{AttributeValue, Error, Result, Span, SpanStatus};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fmt;
use uuid::Uuid;

/// Segment file format version written by this build.
pub const SEGMENT_FORMAT_VERSION: u32 = 2;

/// The legacy rkyv format version (read-only).
pub const LEGACY_SEGMENT_FORMAT_VERSION: u32 = crate::segment_v1::V1_FORMAT_VERSION;

/// Storage key extension of v2 segments.
pub const SEGMENT_EXTENSION: &str = "vortex";

/// Storage key extension of legacy v1 segments.
pub const LEGACY_SEGMENT_EXTENSION: &str = "seg";

/// Vortex metadata segment holding [`SegmentFileMetadata`] (JSON).
pub const SEGMENT_METADATA_KEY: &str = "lmql.segment";

/// Physical format of a serialized segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegmentFormat {
    /// Legacy rkyv blob.
    V1Rkyv,
    /// Vortex columnar file.
    V2Vortex,
}

impl SegmentFormat {
    /// Detect the format from serialized bytes (Vortex files end in `VTXF`).
    pub fn detect(data: &[u8]) -> Self {
        if data.len() >= 8 && &data[data.len() - 4..] == b"VTXF" {
            SegmentFormat::V2Vortex
        } else {
            SegmentFormat::V1Rkyv
        }
    }

    /// Infer the format from a storage key's extension.
    pub fn from_key(key: &str) -> Option<Self> {
        if key.ends_with(".vortex") {
            Some(SegmentFormat::V2Vortex)
        } else if key.ends_with(".seg") {
            Some(SegmentFormat::V1Rkyv)
        } else {
            None
        }
    }

    pub fn version(self) -> u32 {
        match self {
            SegmentFormat::V1Rkyv => LEGACY_SEGMENT_FORMAT_VERSION,
            SegmentFormat::V2Vortex => SEGMENT_FORMAT_VERSION,
        }
    }
}

/// Short stable hash of a project name, used in storage keys.
///
/// Keys never contain raw project names (which may hold arbitrary
/// characters or tenant identifiers).
pub fn project_hash(project: &str) -> String {
    let digest = Sha256::digest(project.as_bytes());
    hex::encode(&digest[..8])
}

/// Prefix holding all segments of a project: `segments/{project_hash}/`.
pub fn project_segment_prefix(project: &str) -> String {
    format!("segments/{}/", project_hash(project))
}

/// Path component used for segments that hold more than one project
/// (legacy data; v2 writers always partition by project).
pub const MIXED_PROJECT_DIR: &str = "_mixed";

/// Unique segment identifier
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SegmentId(Uuid);

impl SegmentId {
    /// Create a new random segment ID
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    /// Create from UUID
    pub fn from_uuid(uuid: Uuid) -> Self {
        Self(uuid)
    }
}

impl Default for SegmentId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for SegmentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SegmentId({})", self.0)
    }
}

impl fmt::Display for SegmentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Per-column statistics for query optimization
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ColumnStats {
    /// Minimum timestamp across all spans
    pub min_timestamp: DateTime<Utc>,
    /// Maximum timestamp across all spans
    pub max_timestamp: DateTime<Utc>,
    /// Count of spans per span name (for cardinality estimation)
    pub span_name_counts: HashMap<String, usize>,
    /// Unique service names in this segment
    pub service_names: HashSet<String>,
    /// Count of spans with errors
    pub error_count: usize,
    /// Minimum duration in nanoseconds
    pub duration_min_ns: Option<i64>,
    /// Maximum duration in nanoseconds
    pub duration_max_ns: Option<i64>,
}

impl ColumnStats {
    /// Compute statistics from spans
    pub fn from_spans(spans: &[Span]) -> Self {
        let min_timestamp = spans
            .iter()
            .map(|s| s.start_time)
            .min()
            .unwrap_or_else(Utc::now);
        let max_timestamp = spans
            .iter()
            .map(|s| s.end_time)
            .max()
            .unwrap_or_else(Utc::now);

        let mut span_name_counts: HashMap<String, usize> = HashMap::new();
        let mut service_names: HashSet<String> = HashSet::new();
        let mut error_count = 0;
        let mut duration_min_ns: Option<i64> = None;
        let mut duration_max_ns: Option<i64> = None;

        for span in spans {
            *span_name_counts.entry(span.name.clone()).or_insert(0) += 1;

            if let Some(service) = span.resource.service_name() {
                service_names.insert(service.to_string());
            }

            if matches!(span.status, lmql_core::SpanStatus::Error { .. }) {
                error_count += 1;
            }

            // Compute duration stats
            let duration_ns = (span.end_time - span.start_time)
                .num_nanoseconds()
                .unwrap_or(0);
            duration_min_ns = Some(duration_min_ns.map_or(duration_ns, |min| min.min(duration_ns)));
            duration_max_ns = Some(duration_max_ns.map_or(duration_ns, |max| max.max(duration_ns)));
        }

        Self {
            min_timestamp,
            max_timestamp,
            span_name_counts,
            service_names,
            error_count,
            duration_min_ns,
            duration_max_ns,
        }
    }
}

/// Segment metadata
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SegmentMetadata {
    /// Segment ID
    pub id: SegmentId,

    /// Creation timestamp
    pub created_at: DateTime<Utc>,

    /// Number of spans in the segment
    pub span_count: usize,

    /// Minimum timestamp of spans
    pub min_timestamp: DateTime<Utc>,

    /// Maximum timestamp of spans
    pub max_timestamp: DateTime<Utc>,

    /// Size in bytes (serialized)
    pub size_bytes: usize,

    /// Projects contained in this segment
    pub projects: Vec<String>,

    /// SHA-256 checksum of span data
    pub checksum: String,
}

impl SegmentMetadata {
    /// Create new metadata from spans
    pub fn from_spans(id: SegmentId, spans: &[Span], size_bytes: usize, checksum: String) -> Self {
        let mut projects = spans.iter().map(|s| s.project.clone()).collect::<Vec<_>>();
        projects.sort();
        projects.dedup();

        let min_timestamp = spans
            .iter()
            .map(|s| s.start_time)
            .min()
            .unwrap_or_else(Utc::now);
        let max_timestamp = spans
            .iter()
            .map(|s| s.end_time)
            .max()
            .unwrap_or_else(Utc::now);

        Self {
            id,
            created_at: Utc::now(),
            span_count: spans.len(),
            min_timestamp,
            max_timestamp,
            size_bytes,
            projects,
            checksum,
        }
    }

    /// Get the object storage key for this segment (v2):
    /// `segments/{project_hash}/%Y/%m/%d/{uuid}.vortex`.
    pub fn storage_key(&self) -> String {
        let dir = match self.projects.as_slice() {
            [project] => project_hash(project),
            _ => MIXED_PROJECT_DIR.to_string(),
        };
        format!(
            "segments/{}/{}/{}.{}",
            dir,
            self.created_at.format("%Y/%m/%d"),
            self.id,
            SEGMENT_EXTENSION
        )
    }

    /// The legacy v1 key layout (`segments/%Y/%m/%d/{uuid}.seg`).
    pub fn legacy_storage_key(&self) -> String {
        format!(
            "segments/{}/{}.{}",
            self.created_at.format("%Y/%m/%d"),
            self.id,
            LEGACY_SEGMENT_EXTENSION
        )
    }
}

/// Metadata stored inside a v2 segment file.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SegmentFileMetadata {
    pub format_version: u32,
    /// Minor version within format 2: 0 = binary id columns, 1 = integer id
    /// columns (see [`columnar::IdLayout`]). Absent (0) in older files.
    #[serde(default)]
    pub format_minor: u32,
    pub segment_id: String,
    pub created_at: DateTime<Utc>,
    pub span_count: usize,
    pub min_timestamp: DateTime<Utc>,
    pub max_timestamp: DateTime<Utc>,
    pub projects: Vec<String>,
    /// Semantic checksum (same definition as v1, see [`Segment::compute_checksum`]).
    pub checksum: String,
    /// Checksum over every span field (v2 only, see [`Segment::compute_content_checksum`]).
    pub content_checksum: String,
    pub stats: ColumnStats,
}

/// A segment containing a batch of spans
#[derive(Clone, Debug)]
pub struct Segment {
    /// Segment metadata
    pub metadata: SegmentMetadata,
    /// Column statistics
    pub stats: ColumnStats,
    /// Spans in this segment
    pub spans: Vec<Span>,
}

impl Segment {
    /// Create a new segment from spans.
    ///
    /// Spans are sorted by `(project, start_time)`, the row order of v2 files.
    pub fn new(mut spans: Vec<Span>) -> Self {
        columnar::sort_spans(&mut spans);
        let id = SegmentId::new();
        let stats = ColumnStats::from_spans(&spans);
        let checksum = Self::compute_checksum(&spans);

        // Estimate size (will be updated on serialization)
        let size_bytes = spans.len() * 500;

        let metadata = SegmentMetadata::from_spans(id, &spans, size_bytes, checksum);

        Self {
            metadata,
            stats,
            spans,
        }
    }

    /// Compute the semantic checksum of span data.
    ///
    /// Covers trace id, span id, name, project and millisecond timestamps. The
    /// definition is identical for v1 and v2 so a segment keeps its checksum
    /// across migration. Uses milliseconds because v1 stores milliseconds.
    pub fn compute_checksum(spans: &[Span]) -> String {
        let mut hasher = Sha256::new();
        for span in spans {
            hasher.update(span.trace_id().as_bytes());
            hasher.update(span.span_id().as_bytes());
            hasher.update(span.name.as_bytes());
            hasher.update(span.project.as_bytes());
            hasher.update(span.start_time.timestamp_millis().to_le_bytes());
            hasher.update(span.end_time.timestamp_millis().to_le_bytes());
        }
        hex::encode(hasher.finalize())
    }

    /// Checksum over every field of every span (nanosecond timestamps,
    /// attributes, resource, events, links, status, kind).
    ///
    /// Stored in v2 files and checked on full decode so corruption anywhere
    /// in the data, not just in the fields of the semantic checksum, is detected.
    pub fn compute_content_checksum(spans: &[Span]) -> String {
        fn attrs(h: &mut Sha256, a: &HashMap<String, AttributeValue>) {
            let mut keys: Vec<&String> = a.keys().collect();
            keys.sort();
            h.update((keys.len() as u64).to_le_bytes());
            for k in keys {
                h.update((k.len() as u64).to_le_bytes());
                h.update(k.as_bytes());
                match &a[k] {
                    AttributeValue::String(s) => {
                        h.update([0]);
                        h.update((s.len() as u64).to_le_bytes());
                        h.update(s.as_bytes());
                    }
                    AttributeValue::Int(i) => {
                        h.update([1]);
                        h.update(i.to_le_bytes());
                    }
                    AttributeValue::Float(f) => {
                        h.update([2]);
                        h.update(f.to_bits().to_le_bytes());
                    }
                    AttributeValue::Bool(b) => h.update([3, *b as u8]),
                    AttributeValue::StringArray(v) => {
                        h.update([4]);
                        h.update((v.len() as u64).to_le_bytes());
                        for s in v {
                            h.update((s.len() as u64).to_le_bytes());
                            h.update(s.as_bytes());
                        }
                    }
                    AttributeValue::IntArray(v) => {
                        h.update([5]);
                        h.update((v.len() as u64).to_le_bytes());
                        v.iter().for_each(|i| h.update(i.to_le_bytes()));
                    }
                    AttributeValue::FloatArray(v) => {
                        h.update([6]);
                        h.update((v.len() as u64).to_le_bytes());
                        v.iter().for_each(|f| h.update(f.to_bits().to_le_bytes()));
                    }
                    AttributeValue::BoolArray(v) => {
                        h.update([7]);
                        h.update((v.len() as u64).to_le_bytes());
                        v.iter().for_each(|b| h.update([*b as u8]));
                    }
                }
            }
        }
        fn text(h: &mut Sha256, s: &str) {
            h.update((s.len() as u64).to_le_bytes());
            h.update(s.as_bytes());
        }
        fn ns(t: &DateTime<Utc>) -> i64 {
            t.timestamp_nanos_opt().unwrap_or(i64::MIN)
        }

        let mut h = Sha256::new();
        h.update((spans.len() as u64).to_le_bytes());
        for span in spans {
            h.update(span.context.trace_id.as_bytes());
            h.update(span.context.span_id.as_bytes());
            h.update([span.context.trace_flags]);
            text(&mut h, &span.context.trace_state);
            match &span.parent_span_id {
                Some(p) => {
                    h.update([1]);
                    h.update(p.as_bytes());
                }
                None => h.update([0]),
            }
            text(&mut h, &span.name);
            text(&mut h, &span.project);
            h.update([columnar::kind_to_u8(span.kind)]);
            h.update([columnar::status_code(&span.status)]);
            if let SpanStatus::Error { message } = &span.status {
                text(&mut h, message);
            }
            h.update(ns(&span.start_time).to_le_bytes());
            h.update(ns(&span.end_time).to_le_bytes());
            attrs(&mut h, &span.attributes);
            attrs(&mut h, &span.resource.attributes);
            h.update((span.events.len() as u64).to_le_bytes());
            for e in &span.events {
                text(&mut h, &e.name);
                h.update(ns(&e.timestamp).to_le_bytes());
                attrs(&mut h, &e.attributes);
            }
            h.update((span.links.len() as u64).to_le_bytes());
            for l in &span.links {
                h.update(l.context.trace_id.as_bytes());
                h.update(l.context.span_id.as_bytes());
                h.update([l.context.trace_flags]);
                text(&mut h, &l.context.trace_state);
                attrs(&mut h, &l.attributes);
            }
        }
        hex::encode(h.finalize())
    }

    /// The metadata stored inside a v2 file for this segment.
    pub fn file_metadata(&self) -> SegmentFileMetadata {
        SegmentFileMetadata {
            format_version: SEGMENT_FORMAT_VERSION,
            format_minor: columnar::FORMAT_MINOR_INTEGER_IDS,
            segment_id: self.metadata.id.to_string(),
            created_at: self.metadata.created_at,
            span_count: self.spans.len(),
            min_timestamp: self.metadata.min_timestamp,
            max_timestamp: self.metadata.max_timestamp,
            projects: self.metadata.projects.clone(),
            checksum: self.metadata.checksum.clone(),
            content_checksum: Self::compute_content_checksum(&self.spans),
            stats: self.stats.clone(),
        }
    }

    /// Serialize the segment as a v2 Vortex file.
    pub fn serialize(&self) -> Result<Vec<u8>> {
        self.serialize_with_metadata(&self.file_metadata())
    }

    /// Serialize as a v2 file with the legacy binary id columns (format
    /// minor 0). Only for compatibility tests and fixtures.
    #[doc(hidden)]
    pub fn serialize_legacy_binary_ids(&self) -> Result<Vec<u8>> {
        let mut meta = self.file_metadata();
        meta.format_minor = columnar::IdLayout::LegacyBinary.format_minor();
        self.serialize_with_metadata(&meta)
    }

    /// Serialize as a v2 file without the range checksum table, as files
    /// written before it existed. Only for compatibility tests and fixtures.
    #[doc(hidden)]
    pub fn serialize_without_checksums(&self) -> Result<Vec<u8>> {
        let batch = columnar::to_storage_batch(&columnar::spans_to_record_batch(&self.spans)?)?;
        let meta = serde_json::to_vec(&self.file_metadata())
            .map_err(|e| Error::Serialization(e.to_string()))?;
        write_vortex_with(&batch, Some(meta), false)
    }

    fn serialize_with_metadata(&self, meta: &SegmentFileMetadata) -> Result<Vec<u8>> {
        let batch = columnar::spans_to_record_batch(&self.spans)?;
        let batch = match columnar::IdLayout::for_minor(meta.format_minor) {
            columnar::IdLayout::Integer => columnar::to_storage_batch(&batch)?,
            columnar::IdLayout::LegacyBinary => columnar::to_legacy_storage_batch(&batch)?,
        };
        let meta = serde_json::to_vec(meta).map_err(|e| Error::Serialization(e.to_string()))?;
        write_vortex(&batch, Some(meta))
    }

    /// Serialize in the legacy v1 format (tests, benches and fixtures only).
    #[doc(hidden)]
    pub fn serialize_v1(&self) -> Result<Vec<u8>> {
        crate::segment_v1::encode(self)
    }

    /// Deserialize a segment (v1 or v2, detected from the bytes) and verify
    /// its checksums.
    pub fn deserialize(data: &[u8]) -> Result<Self> {
        let segment = match SegmentFormat::detect(data) {
            SegmentFormat::V1Rkyv => crate::segment_v1::decode(data)?,
            SegmentFormat::V2Vortex => {
                // Vortex validates structure but has no data checksums, and
                // some corrupted inputs make its decoders panic. Treat a panic
                // as corruption instead of taking the process down.
                let (segment, content_checksum) = catch_decode_panic(|| Self::decode_v2(data))?;
                let computed = Self::compute_content_checksum(&segment.spans);
                if computed != content_checksum {
                    return Err(Error::SegmentCorrupted {
                        segment_id: segment.metadata.id.to_string(),
                        reason: format!(
                            "content checksum mismatch: expected {}, computed {}",
                            content_checksum, computed
                        ),
                    });
                }
                segment
            }
        };
        segment.verify()?;
        Ok(segment)
    }

    /// Read only the v2 file metadata (no span data is decoded).
    pub fn read_file_metadata(data: &[u8]) -> Result<SegmentFileMetadata> {
        catch_decode_panic(|| Self::read_file_metadata_inner(data))
    }

    fn read_file_metadata_inner(data: &[u8]) -> Result<SegmentFileMetadata> {
        use vortex::file::OpenOptionsSessionExt;
        let file = vortex_io::blocking_session()
            .open_options()
            .include_metadata()
            .open_buffer(vortex::buffer::ByteBuffer::copy_from(data))
            .map_err(|e| corrupted("unknown", format!("invalid vortex file: {}", e)))?;
        parse_file_metadata(file.metadata_segment(SEGMENT_METADATA_KEY))
    }

    fn decode_v2(data: &[u8]) -> Result<(Self, String)> {
        use vortex::file::OpenOptionsSessionExt;

        let session = vortex_io::blocking_session();
        let file = session
            .open_options()
            .include_metadata()
            .open_buffer(vortex::buffer::ByteBuffer::copy_from(data))
            .map_err(|e| corrupted("unknown", format!("invalid vortex file: {}", e)))?;
        let meta = parse_file_metadata(file.metadata_segment(SEGMENT_METADATA_KEY))?;
        verify_range_checksums(&file, data, &meta.segment_id)?;
        let layout = vortex_io::id_layout(file.dtype());
        let schema = match layout {
            columnar::IdLayout::Integer => columnar::storage_schema(),
            columnar::IdLayout::LegacyBinary => columnar::legacy_storage_schema(),
        };

        let reader = file
            .scan()
            .and_then(|scan| scan.into_record_batch_reader(schema, vortex_io::blocking_runtime()))
            .map_err(|e| corrupted(&meta.segment_id, format!("scan: {}", e)))?;

        let mut spans = Vec::with_capacity(meta.span_count);
        for batch in reader {
            let batch = batch.map_err(|e| corrupted(&meta.segment_id, format!("decode: {}", e)))?;
            let batch = columnar::from_storage_batch(&batch)?;
            spans.extend(columnar::record_batch_to_spans(&batch)?);
        }
        if spans.len() != meta.span_count {
            return Err(corrupted(
                &meta.segment_id,
                format!(
                    "span count mismatch: expected {}, got {}",
                    meta.span_count,
                    spans.len()
                ),
            ));
        }

        let id = meta
            .segment_id
            .parse::<Uuid>()
            .map(SegmentId::from_uuid)
            .map_err(|e| Error::Serialization(format!("invalid segment id: {}", e)))?;
        let segment = Segment {
            metadata: SegmentMetadata {
                id,
                created_at: meta.created_at,
                span_count: meta.span_count,
                min_timestamp: meta.min_timestamp,
                max_timestamp: meta.max_timestamp,
                size_bytes: data.len(),
                projects: meta.projects,
                checksum: meta.checksum,
            },
            stats: meta.stats,
            spans,
        };
        Ok((segment, meta.content_checksum))
    }

    /// Verify segment integrity by checking the semantic checksum
    pub fn verify(&self) -> Result<()> {
        let computed = Self::compute_checksum(&self.spans);
        if computed != self.metadata.checksum {
            return Err(Error::SegmentCorrupted {
                segment_id: self.metadata.id.to_string(),
                reason: format!(
                    "checksum mismatch: expected {}, computed {}",
                    self.metadata.checksum, computed
                ),
            });
        }
        Ok(())
    }

    /// Split into one segment per project.
    ///
    /// v2 segments hold exactly one project so that retention, archival and
    /// tenant deletion are object moves and deletes. A single-project segment
    /// is returned unchanged (same id); otherwise each part gets a new id.
    pub fn split_by_project(self) -> Vec<Segment> {
        if self.metadata.projects.len() <= 1 {
            return vec![self];
        }
        let mut by_project: std::collections::BTreeMap<String, Vec<Span>> =
            std::collections::BTreeMap::new();
        for span in self.spans {
            by_project
                .entry(span.project.clone())
                .or_default()
                .push(span);
        }
        by_project.into_values().map(Segment::new).collect()
    }

    /// Check if segment contains a specific trace
    pub fn contains_trace(&self, trace_id: lmql_core::TraceId) -> bool {
        self.spans.iter().any(|s| s.trace_id() == trace_id)
    }

    /// Get spans for a specific trace
    pub fn spans_for_trace(&self, trace_id: lmql_core::TraceId) -> Vec<&Span> {
        self.spans
            .iter()
            .filter(|s| s.trace_id() == trace_id)
            .collect()
    }

    /// Get unique trace IDs in this segment
    pub fn trace_ids(&self) -> HashSet<lmql_core::TraceId> {
        self.spans.iter().map(|s| s.trace_id()).collect()
    }
}

/// Run a decode closure, converting a panic into [`Error::SegmentCorrupted`].
pub(crate) fn catch_decode_panic<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(result) => result,
        Err(panic) => {
            let msg = panic
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_else(|| "unknown panic".to_string());
            Err(corrupted("unknown", format!("decoder panicked: {}", msg)))
        }
    }
}

fn corrupted(segment_id: &str, reason: String) -> Error {
    Error::SegmentCorrupted {
        segment_id: segment_id.to_string(),
        reason,
    }
}

pub(crate) fn parse_file_metadata(
    buf: Option<&vortex::buffer::ByteBuffer>,
) -> Result<SegmentFileMetadata> {
    let buf = buf.ok_or_else(|| corrupted("unknown", "missing lmql.segment metadata".into()))?;
    let meta: SegmentFileMetadata = serde_json::from_slice(buf.as_slice())
        .map_err(|e| corrupted("unknown", format!("invalid segment metadata: {}", e)))?;
    if meta.format_version != SEGMENT_FORMAT_VERSION {
        return Err(corrupted(
            &meta.segment_id,
            format!(
                "version mismatch: expected {}, got {}",
                SEGMENT_FORMAT_VERSION, meta.format_version
            ),
        ));
    }
    Ok(meta)
}

/// Hex encoding helper for checksum display
pub(crate) mod hex {
    pub fn encode(bytes: impl AsRef<[u8]>) -> String {
        const HEX_CHARS: &[u8; 16] = b"0123456789abcdef";
        let bytes = bytes.as_ref();
        let mut result = String::with_capacity(bytes.len() * 2);
        for &byte in bytes {
            result.push(HEX_CHARS[(byte >> 4) as usize] as char);
            result.push(HEX_CHARS[(byte & 0x0f) as usize] as char);
        }
        result
    }
}

/// Write any batch as a Vortex file with the segment layout and
/// compression, but no `lmql.segment` metadata or range checksums (record
/// segments; see [`crate::records`]).
pub(crate) fn write_vortex_plain(batch: &arrow::array::RecordBatch) -> Result<Vec<u8>> {
    write_vortex_with(batch, None, false)
}

/// Write a storage-schema batch as a Vortex file the way segments are
/// written, with an optional `lmql.segment` metadata segment.
fn write_vortex(batch: &arrow::array::RecordBatch, meta: Option<Vec<u8>>) -> Result<Vec<u8>> {
    write_vortex_with(batch, meta, true)
}

fn write_vortex_with(
    batch: &arrow::array::RecordBatch,
    meta: Option<Vec<u8>>,
    checksums: bool,
) -> Result<Vec<u8>> {
    use vortex::file::WriteOptionsSessionExt;

    let array = vortex::arrow::convert::from_arrow_batch(batch, false)
        .map_err(|e| vortex_io::from_vortex_err("arrow -> vortex", e))?;
    let session = vortex_io::blocking_session();
    let mut options =
        session
            .write_options()
            .with_strategy(write_strategy(&session, SEGMENT_COMPRESSION, None));
    if let Some(meta) = meta {
        options = options.with_metadata_segment(
            SEGMENT_METADATA_KEY,
            vortex::buffer::ByteBuffer::copy_from(meta),
        );
    }
    if !checksums {
        let mut out = Vec::new();
        vortex_io::block_on(options.write(&mut out, array.to_array_stream()))
            .map_err(|e| vortex_io::from_vortex_err("writing vortex segment", e))?;
        return Ok(out);
    }
    // Every buffer up to the footer is checksummed (see `integrity`).
    let mut sink = crate::integrity::ChecksummingWrite::new(options.deferred_metadata());
    vortex_io::block_on(options.write(&mut sink, array.to_array_stream()))
        .map_err(|e| vortex_io::from_vortex_err("writing vortex segment", e))?;
    Ok(sink.out)
}

/// How segment columns are compressed.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompressionProfile {
    /// BtrBlocks defaults for every column.
    Default,
    /// BtrBlocks' compact profile (zstd for strings, denser numeric
    /// encodings) for every column.
    Compact,
    /// Compact for the payload columns that queries rarely filter on
    /// ([`COMPACT_COLUMNS`]), defaults for the rest.
    CompactPayload,
}

/// Columns written with the compact profile under
/// [`CompressionProfile::CompactPayload`]: the bulk of a segment's bytes
/// (attribute lists, JSON events/links, media lists), read by full decodes
/// and attribute predicates but not by core-column scans.
pub const COMPACT_COLUMNS: &[&str] = &[
    columnar::col::ATTRIBUTES,
    columnar::col::RESOURCE_ATTRIBUTES,
    columnar::col::EVENTS,
    columnar::col::LINKS,
    columnar::col::MEDIA,
];

/// The profile segment files are written with.
///
/// On the benchmark corpus (docs/performance.md §4.7) `CompactPayload` cuts
/// files from about 1.23 MB to 0.83 MB (Parquet+zstd: 0.90 MB) and leaves
/// core-column scans as fast as before; `Compact` gets to 0.75 MB but makes
/// those scans about 40% slower, because the filtered columns then need
/// zstd decoding.
pub const SEGMENT_COMPRESSION: CompressionProfile = CompressionProfile::CompactPayload;

/// The Vortex layout/compression strategy for segment files.
fn write_strategy(
    session: &vortex::session::VortexSession,
    profile: CompressionProfile,
    row_block_size: Option<usize>,
) -> std::sync::Arc<dyn vortex::layout::LayoutStrategy> {
    let builder = |compact: bool| {
        let mut compressor = vortex::compressor::BtrBlocksCompressorBuilder::from_session(session);
        if compact {
            compressor = compressor.with_compact();
        }
        let mut strategy = vortex::file::WriteStrategyBuilder::from_session(session)
            .with_btrblocks_builder(compressor);
        if let Some(rows) = row_block_size {
            strategy = strategy.with_row_block_size(rows);
        }
        strategy
    };
    match profile {
        CompressionProfile::Default => builder(false).build(),
        CompressionProfile::Compact => builder(true).build(),
        CompressionProfile::CompactPayload => {
            let mut strategy = builder(false);
            for column in COMPACT_COLUMNS {
                strategy = strategy.with_field_writer(
                    vortex::dtype::FieldPath::from(vortex::dtype::Field::from(*column)),
                    builder(true).build(),
                );
            }
            strategy.build()
        }
    }
}

/// What a v2 file's integrity data says about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileIntegrity {
    /// A v1 (rkyv) file: whole-file checksums only.
    V1,
    /// A v2 file written before range checksums.
    NoChecksumTable,
    /// A v2 file with a checksum table; the footer region's checksum.
    Checksummed(crate::integrity::FooterChecksum),
}

/// Inspect a segment file's integrity data (opens only the footer).
pub fn file_integrity(data: &[u8]) -> Result<FileIntegrity> {
    use vortex::file::OpenOptionsSessionExt;
    if SegmentFormat::detect(data) == SegmentFormat::V1Rkyv {
        return Ok(FileIntegrity::V1);
    }
    let file = vortex_io::blocking_session()
        .open_options()
        .include_metadata()
        .open_buffer(vortex::buffer::ByteBuffer::copy_from(data))
        .map_err(|e| corrupted("unknown", format!("invalid vortex file: {}", e)))?;
    match file.metadata_segment(crate::integrity::CHECKSUMS_METADATA_KEY) {
        None => Ok(FileIntegrity::NoChecksumTable),
        Some(raw) => {
            let table = crate::integrity::ChecksumTable::decode(raw.as_slice())
                .map_err(|e| corrupted("unknown", e.to_string()))?;
            Ok(FileIntegrity::Checksummed(
                crate::integrity::FooterChecksum::of(data, table.end()),
            ))
        }
    }
}

/// The footer checksum to record for a file (`None` for v1 files and v2
/// files without a checksum table).
pub fn footer_checksum(data: &[u8]) -> Option<crate::integrity::FooterChecksum> {
    match file_integrity(data) {
        Ok(FileIntegrity::Checksummed(f)) => Some(f),
        _ => None,
    }
}

/// Verify a whole v2 file in memory against its checksum table (files
/// written before range checksums have none and pass).
pub(crate) fn verify_range_checksums(
    file: &vortex::file::VortexFile,
    data: &[u8],
    id: &str,
) -> Result<()> {
    if let Some(table) = file.metadata_segment(crate::integrity::CHECKSUMS_METADATA_KEY) {
        let table = crate::integrity::ChecksumTable::decode(table.as_slice())
            .map_err(|e| corrupted(id, e.to_string()))?;
        table.verify_file(data).map_err(|e| corrupted(id, e))?;
    }
    Ok(())
}

/// Size of a batch written as a segment-style Vortex file (profiling).
#[doc(hidden)]
pub fn vortex_size_of_batch(batch: &arrow::array::RecordBatch) -> Result<usize> {
    Ok(write_vortex(batch, None)?.len())
}

/// Size of a batch written with experimental writer settings (profiling).
#[doc(hidden)]
pub fn vortex_size_with(
    batch: &arrow::array::RecordBatch,
    profile: CompressionProfile,
    row_block_size: Option<usize>,
) -> Result<usize> {
    use vortex::file::WriteOptionsSessionExt;
    let array = vortex::arrow::convert::from_arrow_batch(batch, false)
        .map_err(|e| vortex_io::from_vortex_err("arrow -> vortex", e))?;
    let session = vortex_io::blocking_session();
    let mut out: Vec<u8> = Vec::new();
    vortex_io::block_on(
        session
            .write_options()
            .with_strategy(write_strategy(&session, profile, row_block_size))
            .write(&mut out, array.to_array_stream()),
    )
    .map_err(|e| vortex_io::from_vortex_err("writing vortex segment", e))?;
    Ok(out.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_segment_creation() {
        let spans = vec![
            Span::new("test.op1", "project-a"),
            Span::new("test.op2", "project-a"),
            Span::new("test.op3", "project-b"),
        ];

        let segment = Segment::new(spans);

        assert_eq!(segment.metadata.span_count, 3);
        assert_eq!(segment.metadata.projects.len(), 2);
        assert!(!segment.metadata.checksum.is_empty());
    }

    #[test]
    fn test_storage_key() {
        let spans = vec![Span::new("test", "proj")];
        let segment = Segment::new(spans);

        let key = segment.metadata.storage_key();
        assert!(key.starts_with(&format!("segments/{}/", project_hash("proj"))));
        assert!(key.ends_with(".vortex"));
        assert_eq!(SegmentFormat::from_key(&key), Some(SegmentFormat::V2Vortex));
        assert!(segment.metadata.legacy_storage_key().ends_with(".seg"));

        let mixed = Segment::new(vec![Span::new("a", "p1"), Span::new("b", "p2")]);
        assert!(mixed.metadata.storage_key().starts_with("segments/_mixed/"));
    }

    #[test]
    fn test_split_by_project() {
        let single = Segment::new(vec![Span::new("a", "p"), Span::new("b", "p")]);
        let id = single.metadata.id;
        let parts = single.split_by_project();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].metadata.id, id);

        let mixed = Segment::new(vec![
            Span::new("a", "p2"),
            Span::new("b", "p1"),
            Span::new("c", "p2"),
        ]);
        let parts = mixed.split_by_project();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].metadata.projects, vec!["p1".to_string()]);
        assert_eq!(parts[1].spans.len(), 2);
        assert!(parts.iter().all(|p| p.verify().is_ok()));
    }

    #[test]
    fn test_column_stats() {
        let mut span1 = Span::new("http.request", "proj");
        span1.resource = lmql_core::Resource::new().with_attribute("service.name", "api-server");

        let mut span2 = Span::new("db.query", "proj");
        span2.resource = lmql_core::Resource::new().with_attribute("service.name", "database");
        span2.status = lmql_core::SpanStatus::Error {
            message: "timeout".into(),
        };

        let spans = vec![span1, span2.clone(), Span::new("db.query", "proj")];
        let stats = ColumnStats::from_spans(&spans);

        assert_eq!(stats.span_name_counts.get("http.request"), Some(&1));
        assert_eq!(stats.span_name_counts.get("db.query"), Some(&2));
        assert_eq!(stats.service_names.len(), 2);
        assert_eq!(stats.error_count, 1);
    }

    #[test]
    fn test_segment_serialization() {
        let spans = vec![
            Span::new("test.op1", "project"),
            Span::new("test.op2", "project"),
        ];

        let segment = Segment::new(spans);
        let bytes = segment.serialize().unwrap();
        let restored = Segment::deserialize(&bytes).unwrap();

        assert_eq!(segment.metadata.span_count, restored.metadata.span_count);
        assert_eq!(segment.metadata.checksum, restored.metadata.checksum);
        assert_eq!(segment.spans.len(), restored.spans.len());
        assert_eq!(segment.spans[0].name, restored.spans[0].name);
        assert_eq!(segment.spans[1].name, restored.spans[1].name);
    }

    #[test]
    fn test_segment_with_attributes() {
        let spans = vec![
            Span::new("test.op1", "project")
                .with_attribute("http.method", "GET")
                .with_attribute("http.status_code", 200i64),
            Span::new("test.op2", "project").with_attribute("db.system", "postgres"),
        ];

        let segment = Segment::new(spans);
        let bytes = segment.serialize().unwrap();
        let restored = Segment::deserialize(&bytes).unwrap();

        assert_eq!(segment.metadata.span_count, restored.metadata.span_count);
        assert_eq!(segment.metadata.checksum, restored.metadata.checksum);
        assert!(restored.spans[0].attributes.contains_key("http.method"));
        assert!(restored.spans[1].attributes.contains_key("db.system"));
    }

    #[test]
    fn test_checksum_detects_corruption() {
        let spans = vec![Span::new("test", "proj")];
        let segment = Segment::new(spans);
        let mut bytes = segment.serialize().unwrap();

        // Corrupt a byte in the middle
        let mid = bytes.len() / 2;
        bytes[mid] ^= 0xFF;

        // Should fail to deserialize (either parse error or checksum mismatch)
        assert!(Segment::deserialize(&bytes).is_err());
    }

    #[test]
    fn test_segment_verify() {
        let spans = vec![Span::new("test", "proj")];
        let segment = Segment::new(spans);

        // Valid segment should verify
        assert!(segment.verify().is_ok());

        // Tampered segment should fail
        let mut tampered = segment.clone();
        tampered.spans[0].name = "modified".to_string();
        assert!(tampered.verify().is_err());
    }

    #[test]
    fn test_trace_ids() {
        let spans = vec![
            Span::new("op1", "proj"),
            Span::new("op2", "proj"),
            Span::new("op3", "proj"),
        ];

        let segment = Segment::new(spans);
        let trace_ids = segment.trace_ids();

        // Each span has a unique trace_id by default
        assert_eq!(trace_ids.len(), 3);
    }

    #[test]
    fn test_large_segment_serialization() {
        let spans: Vec<Span> = (0..100)
            .map(|i| {
                Span::new(format!("operation.{}", i), "test-project")
                    .with_attribute("index", i as i64)
                    .with_attribute("name", format!("span_{}", i))
            })
            .collect();

        let segment = Segment::new(spans);
        let bytes = segment.serialize().unwrap();
        let restored = Segment::deserialize(&bytes).unwrap();

        assert_eq!(segment.spans.len(), restored.spans.len());
        assert_eq!(segment.metadata.checksum, restored.metadata.checksum);
    }

    fn rich_spans() -> Vec<Span> {
        use chrono::{Duration, TimeZone};
        use lmql_core::{Resource, SpanContext, SpanEvent, SpanId, SpanKind, SpanLink, TraceId};
        let base = Utc.timestamp_nanos(1_700_000_000_000_000_001);
        let mut spans = Vec::new();
        for i in 0..50i64 {
            let mut span = Span::new(format!("llm.call.{}", i % 7), format!("proj-{}", i % 2))
                .with_start_time(base + Duration::nanoseconds(i * 1_234_567))
                .with_end_time(base + Duration::nanoseconds(i * 1_234_567 + 999))
                .with_kind(SpanKind::Client)
                .with_attribute("s", format!("值-{}", i))
                .with_attribute("i", i)
                .with_attribute("f", i as f64 / 3.0)
                .with_attribute("b", i % 2 == 0)
                .with_attribute("gen_ai.request.model", "gpt-4o")
                .with_attribute("gen_ai.usage.input_tokens", i * 10)
                .with_resource(Resource::new().with_attribute("service.name", "svc"))
                .with_event(SpanEvent::new("e").with_attribute("x", 1i64));
            span.attributes
                .insert("sa".into(), AttributeValue::StringArray(vec!["a".into()]));
            span.attributes
                .insert("ia".into(), AttributeValue::IntArray(vec![1, 2]));
            span.attributes
                .insert("fa".into(), AttributeValue::FloatArray(vec![1.5]));
            span.attributes
                .insert("ba".into(), AttributeValue::BoolArray(vec![true]));
            span.links.push(SpanLink::new(SpanContext::new(
                TraceId::new(),
                SpanId::new(),
            )));
            if i % 5 == 0 {
                span = span.with_error("bad");
            }
            if i % 3 == 0 {
                span = span.with_parent(SpanId::new());
            }
            spans.push(span);
        }
        spans
    }

    #[test]
    fn test_v2_roundtrip_lossless() {
        let segment = Segment::new(rich_spans());
        let bytes = segment.serialize().unwrap();
        assert_eq!(SegmentFormat::detect(&bytes), SegmentFormat::V2Vortex);
        let restored = Segment::deserialize(&bytes).unwrap();
        assert_eq!(restored.spans, segment.spans);
        assert_eq!(restored.metadata.id, segment.metadata.id);
        assert_eq!(restored.metadata.checksum, segment.metadata.checksum);
        assert_eq!(restored.metadata.projects, segment.metadata.projects);
        assert_eq!(restored.stats.error_count, segment.stats.error_count);
        assert_eq!(restored.stats.service_names, segment.stats.service_names);
        // Nanosecond precision survives (v1 truncated to milliseconds).
        assert_eq!(
            restored.spans[0].start_time.timestamp_subsec_nanos() % 1_000_000,
            segment.spans[0].start_time.timestamp_subsec_nanos() % 1_000_000
        );
        assert_ne!(
            segment.spans[0].start_time.timestamp_subsec_nanos() % 1_000_000,
            0
        );
        // Rows are sorted by (project, start_time).
        let mut sorted = segment.spans.clone();
        crate::columnar::sort_spans(&mut sorted);
        assert_eq!(sorted, restored.spans);
    }

    #[test]
    fn test_v2_empty_segment() {
        let segment = Segment::new(vec![]);
        let bytes = segment.serialize().unwrap();
        let restored = Segment::deserialize(&bytes).unwrap();
        assert!(restored.spans.is_empty());
        assert_eq!(restored.metadata.span_count, 0);
    }

    #[test]
    fn test_v2_file_metadata() {
        let segment = Segment::new(rich_spans());
        let bytes = segment.serialize().unwrap();
        let meta = Segment::read_file_metadata(&bytes).unwrap();
        assert_eq!(meta.format_version, SEGMENT_FORMAT_VERSION);
        assert_eq!(meta.segment_id, segment.metadata.id.to_string());
        assert_eq!(meta.span_count, 50);
        assert_eq!(meta.checksum, segment.metadata.checksum);
    }

    #[test]
    fn test_legacy_v1_still_decodes() {
        let segment = Segment::new(rich_spans());
        let v1 = segment.serialize_v1().unwrap();
        assert_eq!(SegmentFormat::detect(&v1), SegmentFormat::V1Rkyv);
        let restored = Segment::deserialize(&v1).unwrap();
        assert_eq!(restored.metadata.id, segment.metadata.id);
        assert_eq!(restored.metadata.checksum, segment.metadata.checksum);
        assert_eq!(restored.spans.len(), segment.spans.len());
        assert_eq!(restored.spans[3].attributes, segment.spans[3].attributes);

        // Migrating v1 -> v2 keeps the semantic checksum.
        let v2 = restored.serialize().unwrap();
        let migrated = Segment::deserialize(&v2).unwrap();
        assert_eq!(migrated.metadata.checksum, segment.metadata.checksum);
        assert_eq!(migrated.spans, restored.spans);
    }

    #[test]
    fn test_v2_corruption_detected() {
        let segment = Segment::new(rich_spans());
        let bytes = segment.serialize().unwrap();
        let mut detected = 0;
        let positions: Vec<usize> = (0..bytes.len() - 8).step_by(bytes.len() / 64).collect();
        for &pos in &positions {
            let mut corrupt = bytes.clone();
            corrupt[pos] ^= 0x5A;
            match Segment::deserialize(&corrupt) {
                Err(_) => detected += 1,
                Ok(seg) => {
                    // A flip in padding or unused bytes is harmless only if the
                    // decoded data is identical.
                    assert_eq!(seg.spans, segment.spans, "undetected corruption at {}", pos);
                }
            }
        }
        assert!(
            detected > positions.len() / 2,
            "{} / {}",
            detected,
            positions.len()
        );

        // Truncation is always detected.
        assert!(Segment::deserialize(&bytes[..bytes.len() / 2]).is_err());
    }

    #[test]
    fn test_v2_attribute_tampering_detected() {
        // Attributes are not covered by the semantic checksum; the v2 content
        // checksum must catch a change there.
        let segment = Segment::new(rich_spans());
        let mut tampered = segment.clone();
        tampered.spans[0]
            .attributes
            .insert("i".into(), AttributeValue::Int(12345));
        let bytes = tampered
            .serialize_with_metadata(&segment.file_metadata())
            .unwrap();
        let err = Segment::deserialize(&bytes).unwrap_err();
        assert!(err.to_string().contains("content checksum"), "{}", err);
    }
}
