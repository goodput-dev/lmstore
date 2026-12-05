//! Wire format for rkyv serialization
//!
//! This module provides rkyv-serializable versions of Span and related types.
//! The wire format uses:
//! - i64 milliseconds instead of DateTime<Utc>
//! - Explicit KeyValue structs instead of HashMap
//!
//! This enables zero-copy deserialization for read-heavy workloads.

use lmql_core::{
    AttributeValue, Resource, Span, SpanContext, SpanEvent, SpanId, SpanKind, SpanLink, SpanStatus,
};
use rkyv::{Archive, Deserialize as RkyvDeserialize, Serialize as RkyvSerialize};

/// Validate and deserialize an rkyv archive.
///
/// rkyv needs the archive aligned in memory. Bytes read from object storage
/// can start at any address (an S3 response body is a slice of a larger
/// buffer), so unaligned input is first copied into an aligned buffer.
pub fn decode_rkyv<T>(data: &[u8]) -> Result<T, String>
where
    T: Archive,
    T::Archived: for<'a> rkyv::bytecheck::CheckBytes<rkyv::validation::validators::DefaultValidator<'a>>
        + RkyvDeserialize<T, rkyv::Infallible>,
{
    fn decode<T>(data: &[u8]) -> Result<T, String>
    where
        T: Archive,
        T::Archived: for<'a> rkyv::bytecheck::CheckBytes<rkyv::validation::validators::DefaultValidator<'a>>
            + RkyvDeserialize<T, rkyv::Infallible>,
    {
        let archived = rkyv::check_archived_root::<T>(data).map_err(|e| e.to_string())?;
        archived
            .deserialize(&mut rkyv::Infallible)
            .map_err(|e: std::convert::Infallible| match e {})
    }
    if (data.as_ptr() as usize).is_multiple_of(16) {
        decode(data)
    } else {
        let mut aligned = rkyv::AlignedVec::with_capacity(data.len());
        aligned.extend_from_slice(data);
        decode(&aligned)
    }
}

/// Key-value pair for attributes (rkyv-serializable)
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireKeyValue {
    pub key: String,
    pub value: AttributeValue,
}

/// Name-count pair for span statistics (rkyv-serializable)
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireNameCount {
    pub name: String,
    pub count: u32,
}

/// Wire format for SpanEvent (rkyv-serializable)
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireSpanEvent {
    pub name: String,
    pub timestamp_ms: i64,
    pub attributes: Vec<WireKeyValue>,
}

impl From<&SpanEvent> for WireSpanEvent {
    fn from(event: &SpanEvent) -> Self {
        Self {
            name: event.name.clone(),
            timestamp_ms: event.timestamp.timestamp_millis(),
            attributes: event
                .attributes
                .iter()
                .map(|(k, v)| WireKeyValue {
                    key: k.clone(),
                    value: v.clone(),
                })
                .collect(),
        }
    }
}

impl WireSpanEvent {
    pub fn into_span_event(self) -> SpanEvent {
        use chrono::{TimeZone, Utc};

        SpanEvent {
            name: self.name,
            timestamp: Utc
                .timestamp_millis_opt(self.timestamp_ms)
                .single()
                .unwrap_or_else(Utc::now),
            attributes: self
                .attributes
                .into_iter()
                .map(|kv| (kv.key, kv.value))
                .collect(),
        }
    }
}

/// Wire format for SpanLink (rkyv-serializable)
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireSpanLink {
    pub context: SpanContext,
    pub attributes: Vec<WireKeyValue>,
}

impl From<&SpanLink> for WireSpanLink {
    fn from(link: &SpanLink) -> Self {
        Self {
            context: link.context.clone(),
            attributes: link
                .attributes
                .iter()
                .map(|(k, v)| WireKeyValue {
                    key: k.clone(),
                    value: v.clone(),
                })
                .collect(),
        }
    }
}

impl WireSpanLink {
    pub fn into_span_link(self) -> SpanLink {
        SpanLink {
            context: self.context,
            attributes: self
                .attributes
                .into_iter()
                .map(|kv| (kv.key, kv.value))
                .collect(),
        }
    }
}

/// Wire format for Resource (rkyv-serializable)
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireResource {
    pub attributes: Vec<WireKeyValue>,
}

impl From<&Resource> for WireResource {
    fn from(resource: &Resource) -> Self {
        Self {
            attributes: resource
                .attributes
                .iter()
                .map(|(k, v)| WireKeyValue {
                    key: k.clone(),
                    value: v.clone(),
                })
                .collect(),
        }
    }
}

impl WireResource {
    pub fn into_resource(self) -> Resource {
        Resource {
            attributes: self
                .attributes
                .into_iter()
                .map(|kv| (kv.key, kv.value))
                .collect(),
        }
    }
}

/// Wire format for Span (rkyv-serializable)
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireSpan {
    pub context: SpanContext,
    pub parent_span_id: Option<SpanId>,
    pub name: String,
    pub kind: SpanKind,
    pub start_time_ms: i64,
    pub end_time_ms: i64,
    pub attributes: Vec<WireKeyValue>,
    pub events: Vec<WireSpanEvent>,
    pub links: Vec<WireSpanLink>,
    pub status: SpanStatus,
    pub resource: WireResource,
    pub project: String,
}

impl From<&Span> for WireSpan {
    fn from(span: &Span) -> Self {
        Self {
            context: span.context.clone(),
            parent_span_id: span.parent_span_id,
            name: span.name.clone(),
            kind: span.kind,
            start_time_ms: span.start_time.timestamp_millis(),
            end_time_ms: span.end_time.timestamp_millis(),
            attributes: span
                .attributes
                .iter()
                .map(|(k, v)| WireKeyValue {
                    key: k.clone(),
                    value: v.clone(),
                })
                .collect(),
            events: span.events.iter().map(WireSpanEvent::from).collect(),
            links: span.links.iter().map(WireSpanLink::from).collect(),
            status: span.status.clone(),
            resource: WireResource::from(&span.resource),
            project: span.project.clone(),
        }
    }
}

impl WireSpan {
    pub fn into_span(self) -> Span {
        use chrono::{TimeZone, Utc};

        Span {
            context: self.context,
            parent_span_id: self.parent_span_id,
            name: self.name,
            kind: self.kind,
            start_time: Utc
                .timestamp_millis_opt(self.start_time_ms)
                .single()
                .unwrap_or_else(Utc::now),
            end_time: Utc
                .timestamp_millis_opt(self.end_time_ms)
                .single()
                .unwrap_or_else(Utc::now),
            attributes: self
                .attributes
                .into_iter()
                .map(|kv| (kv.key, kv.value))
                .collect(),
            events: self
                .events
                .into_iter()
                .map(|e| e.into_span_event())
                .collect(),
            links: self.links.into_iter().map(|l| l.into_span_link()).collect(),
            status: self.status,
            resource: self.resource.into_resource(),
            project: self.project,
        }
    }
}

/// Wire format for segment file (rkyv-serializable)
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireSegmentFile {
    pub version: u32,
    pub segment_id: String,
    pub created_at_ms: i64,
    pub span_count: u32,
    pub min_timestamp_ms: i64,
    pub max_timestamp_ms: i64,
    pub projects: Vec<String>,
    pub checksum: String,
    pub spans: Vec<WireSpan>,
    // Column stats
    pub service_names: Vec<String>,
    pub span_name_counts: Vec<WireNameCount>,
    pub error_count: u32,
}

impl WireSegmentFile {
    /// Serialize to bytes using rkyv
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        rkyv::to_bytes::<_, 4096>(self)
            .map(|v| v.to_vec())
            .map_err(|e| e.to_string())
    }

    /// Deserialize from bytes using rkyv (with validation)
    pub fn from_bytes(data: &[u8]) -> Result<Self, String> {
        decode_rkyv::<WireSegmentFile>(data)
    }

    /// Zero-copy access to archived data
    pub fn archived(data: &[u8]) -> Result<&ArchivedWireSegmentFile, String> {
        rkyv::check_archived_root::<WireSegmentFile>(data).map_err(|e| e.to_string())
    }
}

/// Wire format for manifest segment entry (rkyv-serializable)
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireSegmentEntry {
    /// Segment ID as string
    pub id: String,
    /// Storage key for the segment data
    pub storage_key: String,
    /// Segment creation time (milliseconds since epoch)
    pub created_at_ms: i64,
    /// Number of spans in the segment
    pub span_count: u32,
    /// Minimum timestamp of spans (milliseconds since epoch)
    pub min_timestamp_ms: i64,
    /// Maximum timestamp of spans (milliseconds since epoch)
    pub max_timestamp_ms: i64,
    /// Size in bytes
    pub size_bytes: u64,
    /// Projects contained in this segment
    pub projects: Vec<String>,
    /// SHA-256 checksum of segment data
    pub checksum: String,
}

/// Wire format for a manifest segment entry, manifest format v2.
///
/// Adds the storage tier and nanosecond time bounds. v1 entries
/// ([`WireSegmentEntry`]) are still readable and default to the hot tier.
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireSegmentEntryV2 {
    pub id: String,
    pub storage_key: String,
    pub created_at_ms: i64,
    pub span_count: u32,
    pub min_timestamp_ns: i64,
    pub max_timestamp_ns: i64,
    pub size_bytes: u64,
    pub projects: Vec<String>,
    pub checksum: String,
    /// 0 = hot, 1 = archive
    pub tier: u8,
}

/// Wire format for a manifest v3 segment entry.
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireSegmentEntryV3 {
    pub id: String,
    pub storage_key: String,
    pub created_at_ms: i64,
    pub span_count: u64,
    pub min_timestamp_ns: i64,
    pub max_timestamp_ns: i64,
    pub size_bytes: u64,
    pub projects: Vec<String>,
    pub checksum: String,
    /// 0 = hot, 1 = archive
    pub tier: u8,
    /// `EntryStats` as JSON (empty when unknown). JSON keeps the statistics
    /// extensible without another wire version.
    pub stats_json: String,
}

/// Wire format for manifest format v3 (rkyv-serializable)
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireManifestV3 {
    pub format_version: u32,
    pub version: u64,
    pub created_at_ms: i64,
    pub segments: Vec<WireSegmentEntryV3>,
}

impl WireManifestV3 {
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        rkyv::to_bytes::<_, 4096>(self)
            .map(|v| v.to_vec())
            .map_err(|e| e.to_string())
    }

    pub fn from_bytes(data: &[u8]) -> Result<Self, String> {
        decode_rkyv::<WireManifestV3>(data)
    }
}

/// A distinct attribute value in manifest v4 statistics.
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub enum WireStatValue {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
}

/// Value statistics of one attribute key (manifest v4).
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireAttrStats {
    pub key: String,
    pub count: u64,
    pub kinds: u8,
    pub int_min: i64,
    pub int_max: i64,
    pub float_min: f64,
    pub float_max: f64,
    pub str_min: String,
    pub str_max: Option<String>,
    pub distinct: Option<Vec<WireStatValue>>,
    /// Bloom filter words (empty: no filter).
    pub bloom_bits: Vec<u64>,
    pub bloom_hashes: u32,
}

/// Wire format for a manifest v4 segment entry: v3 plus the footer checksum
/// and attribute value statistics.
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireSegmentEntryV4 {
    pub id: String,
    pub storage_key: String,
    pub created_at_ms: i64,
    pub span_count: u64,
    pub min_timestamp_ns: i64,
    pub max_timestamp_ns: i64,
    pub size_bytes: u64,
    pub projects: Vec<String>,
    pub checksum: String,
    /// 0 = hot, 1 = archive
    pub tier: u8,
    /// `EntryStats` as JSON (empty when unknown), without the attribute
    /// value statistics, which are in `attr_stats`.
    pub stats_json: String,
    /// Footer checksum (`FooterChecksum::encode`, 20 bytes) or empty.
    pub footer: Vec<u8>,
    pub attr_stats: Vec<WireAttrStats>,
}

/// Wire format for manifest format v4 (rkyv-serializable)
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireManifestV4 {
    pub format_version: u32,
    pub version: u64,
    pub created_at_ms: i64,
    pub segments: Vec<WireSegmentEntryV4>,
    /// Deleted projects and when (ms): spans of the project written before
    /// then (still in a WAL when it was deleted) are never committed.
    pub deleted_projects: Vec<WireProjectDeletion>,
    /// WAL files whose spans are committed (hash of the file's identity,
    /// commit time in ms), kept for a day.
    pub wal_files: Vec<WireWalFileRecord>,
}

/// A committed WAL file in manifest v4.
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireWalFileRecord {
    pub file: u64,
    pub committed_at_ms: i64,
}

/// A deleted project in manifest v4.
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireProjectDeletion {
    pub project: String,
    pub deleted_at_ms: i64,
}

impl WireManifestV4 {
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        rkyv::to_bytes::<_, 4096>(self)
            .map(|v| v.to_vec())
            .map_err(|e| e.to_string())
    }

    pub fn from_bytes(data: &[u8]) -> Result<Self, String> {
        decode_rkyv::<WireManifestV4>(data)
    }
}

/// Wire format for manifest format v2 (rkyv-serializable)
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireManifestV2 {
    pub format_version: u32,
    pub version: u64,
    pub created_at_ms: i64,
    pub segments: Vec<WireSegmentEntryV2>,
}

impl WireManifestV2 {
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        rkyv::to_bytes::<_, 4096>(self)
            .map(|v| v.to_vec())
            .map_err(|e| e.to_string())
    }

    pub fn from_bytes(data: &[u8]) -> Result<Self, String> {
        decode_rkyv::<WireManifestV2>(data)
    }
}

/// Wire format for manifest (rkyv-serializable)
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireManifest {
    /// Format version for compatibility
    pub format_version: u32,
    /// Manifest version (monotonically increasing)
    pub version: u64,
    /// Creation timestamp (milliseconds since epoch)
    pub created_at_ms: i64,
    /// All committed segments
    pub segments: Vec<WireSegmentEntry>,
}

impl WireManifest {
    /// Serialize to bytes using rkyv
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        rkyv::to_bytes::<_, 4096>(self)
            .map(|v| v.to_vec())
            .map_err(|e| e.to_string())
    }

    /// Deserialize from bytes using rkyv (with validation)
    pub fn from_bytes(data: &[u8]) -> Result<Self, String> {
        decode_rkyv::<WireManifest>(data)
    }
}

/// Wire format for trace location (rkyv-serializable)
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireTraceLocation {
    /// Segment ID containing this trace
    pub segment_id: String,
    /// Time bucket for this trace
    pub time_bucket: u64,
    /// Byte offset within segment (optional)
    pub byte_offset: Option<u64>,
}

/// Wire format for list of trace locations (rkyv-serializable)
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireTraceLocations {
    pub locations: Vec<WireTraceLocation>,
}

impl WireTraceLocations {
    /// Serialize to bytes using rkyv
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        rkyv::to_bytes::<_, 1024>(self)
            .map(|v| v.to_vec())
            .map_err(|e| e.to_string())
    }

    /// Deserialize from bytes using rkyv (with validation)
    pub fn from_bytes(data: &[u8]) -> Result<Self, String> {
        decode_rkyv::<WireTraceLocations>(data)
    }
}

/// Wire format for partition entry (rkyv-serializable)
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WirePartitionEntry {
    /// Segment ID
    pub segment_id: String,
    /// Minimum timestamp (milliseconds since epoch)
    pub min_timestamp_ms: i64,
    /// Maximum timestamp (milliseconds since epoch)
    pub max_timestamp_ms: i64,
    /// Number of spans
    pub span_count: u32,
}

/// Wire format for list of partition entries (rkyv-serializable)
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WirePartitionEntries {
    pub entries: Vec<WirePartitionEntry>,
}

impl WirePartitionEntries {
    /// Serialize to bytes using rkyv
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        rkyv::to_bytes::<_, 1024>(self)
            .map(|v| v.to_vec())
            .map_err(|e| e.to_string())
    }

    /// Deserialize from bytes using rkyv (with validation)
    pub fn from_bytes(data: &[u8]) -> Result<Self, String> {
        decode_rkyv::<WirePartitionEntries>(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_span() -> Span {
        Span::new("test.operation", "test-project")
            .with_attribute("http.method", "GET")
            .with_attribute("http.status_code", 200i64)
    }

    #[test]
    fn test_wire_span_roundtrip() {
        let span = create_test_span();
        let wire = WireSpan::from(&span);
        let restored = wire.into_span();

        assert_eq!(span.name, restored.name);
        assert_eq!(span.project, restored.project);
        assert_eq!(span.context.trace_id, restored.context.trace_id);
        assert_eq!(span.context.span_id, restored.context.span_id);
    }

    #[test]
    fn test_wire_segment_serialization() {
        let spans = vec![create_test_span(), create_test_span()];
        let wire_spans: Vec<WireSpan> = spans.iter().map(WireSpan::from).collect();

        let file = WireSegmentFile {
            version: 1,
            segment_id: "test-segment".to_string(),
            created_at_ms: chrono::Utc::now().timestamp_millis(),
            span_count: 2,
            min_timestamp_ms: chrono::Utc::now().timestamp_millis(),
            max_timestamp_ms: chrono::Utc::now().timestamp_millis(),
            projects: vec!["test-project".to_string()],
            checksum: "abc123".to_string(),
            spans: wire_spans,
            service_names: vec![],
            span_name_counts: vec![WireNameCount {
                name: "test.operation".to_string(),
                count: 2,
            }],
            error_count: 0,
        };

        let bytes = file.to_bytes().unwrap();
        let restored = WireSegmentFile::from_bytes(&bytes).unwrap();

        assert_eq!(file.version, restored.version);
        assert_eq!(file.segment_id, restored.segment_id);
        assert_eq!(file.span_count, restored.span_count);
        assert_eq!(file.spans.len(), restored.spans.len());
    }

    #[test]
    fn test_zero_copy_access() {
        let spans = vec![create_test_span()];
        let wire_spans: Vec<WireSpan> = spans.iter().map(WireSpan::from).collect();

        let file = WireSegmentFile {
            version: 1,
            segment_id: "test-segment".to_string(),
            created_at_ms: chrono::Utc::now().timestamp_millis(),
            span_count: 1,
            min_timestamp_ms: chrono::Utc::now().timestamp_millis(),
            max_timestamp_ms: chrono::Utc::now().timestamp_millis(),
            projects: vec!["test-project".to_string()],
            checksum: "test".to_string(),
            spans: wire_spans,
            service_names: vec![],
            span_name_counts: vec![],
            error_count: 0,
        };

        let bytes = file.to_bytes().unwrap();

        // Zero-copy access without full deserialization
        let archived = WireSegmentFile::archived(&bytes).unwrap();
        assert_eq!(archived.version, 1);
        assert_eq!(archived.span_count, 1);
        assert_eq!(archived.segment_id.as_str(), "test-segment");
    }
}
