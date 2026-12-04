//! Segment format for storing spans

use chrono::{DateTime, Utc};
use lmql_core::{Error, Result, Span};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fmt;
use uuid::Uuid;

/// Segment file format version
pub const SEGMENT_FORMAT_VERSION: u32 = 1;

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

    /// Get the object storage key for this segment
    pub fn storage_key(&self) -> String {
        format!(
            "segments/{}/{}.seg",
            self.created_at.format("%Y/%m/%d"),
            self.id
        )
    }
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
    /// Create a new segment from spans
    pub fn new(spans: Vec<Span>) -> Self {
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

    /// Compute SHA-256 checksum of span data
    ///
    /// Uses millisecond timestamps for consistency with rkyv wire format.
    fn compute_checksum(spans: &[Span]) -> String {
        let mut hasher = Sha256::new();

        // Hash span data deterministically
        // Note: Using milliseconds for consistency with wire format
        for span in spans {
            hasher.update(span.trace_id().as_bytes());
            hasher.update(span.span_id().as_bytes());
            hasher.update(span.name.as_bytes());
            hasher.update(span.project.as_bytes());
            hasher.update(span.start_time.timestamp_millis().to_le_bytes());
            hasher.update(span.end_time.timestamp_millis().to_le_bytes());
        }

        let result = hasher.finalize();
        hex::encode(result)
    }

    /// Serialize segment to bytes using rkyv (zero-copy format)
    pub fn serialize(&self) -> Result<Vec<u8>> {
        use crate::wire::{WireNameCount, WireSegmentFile, WireSpan};

        let wire_spans: Vec<WireSpan> = self.spans.iter().map(WireSpan::from).collect();

        let wire_file = WireSegmentFile {
            version: SEGMENT_FORMAT_VERSION,
            segment_id: self.metadata.id.to_string(),
            created_at_ms: self.metadata.created_at.timestamp_millis(),
            span_count: self.metadata.span_count as u32,
            min_timestamp_ms: self.metadata.min_timestamp.timestamp_millis(),
            max_timestamp_ms: self.metadata.max_timestamp.timestamp_millis(),
            projects: self.metadata.projects.clone(),
            checksum: self.metadata.checksum.clone(),
            spans: wire_spans,
            service_names: self.stats.service_names.iter().cloned().collect(),
            span_name_counts: self
                .stats
                .span_name_counts
                .iter()
                .map(|(k, v)| WireNameCount {
                    name: k.clone(),
                    count: *v as u32,
                })
                .collect(),
            error_count: self.stats.error_count as u32,
        };

        wire_file.to_bytes().map_err(|e| Error::Serialization(e))
    }

    /// Deserialize segment from rkyv bytes and verify checksum
    pub fn deserialize(data: &[u8]) -> Result<Self> {
        use crate::wire::WireSegmentFile;
        use chrono::{TimeZone, Utc};

        let wire_file = WireSegmentFile::from_bytes(data).map_err(|e| Error::Serialization(e))?;

        if wire_file.version != SEGMENT_FORMAT_VERSION {
            return Err(Error::SegmentCorrupted {
                segment_id: wire_file.segment_id.clone(),
                reason: format!(
                    "version mismatch: expected {}, got {}",
                    SEGMENT_FORMAT_VERSION, wire_file.version
                ),
            });
        }

        // Parse segment ID
        let segment_id = wire_file
            .segment_id
            .parse::<uuid::Uuid>()
            .map(SegmentId::from_uuid)
            .map_err(|e| Error::Serialization(format!("invalid segment id: {}", e)))?;

        // Convert wire spans to spans
        let spans: Vec<Span> = wire_file
            .spans
            .into_iter()
            .map(|ws| ws.into_span())
            .collect();

        // Reconstruct stats (recompute duration from spans)
        let (duration_min_ns, duration_max_ns) = if spans.is_empty() {
            (None, None)
        } else {
            let mut min = i64::MAX;
            let mut max = i64::MIN;
            for span in &spans {
                let duration_ns = (span.end_time - span.start_time)
                    .num_nanoseconds()
                    .unwrap_or(0);
                min = min.min(duration_ns);
                max = max.max(duration_ns);
            }
            (Some(min), Some(max))
        };

        let stats = ColumnStats {
            min_timestamp: Utc
                .timestamp_millis_opt(wire_file.min_timestamp_ms)
                .single()
                .unwrap_or_else(Utc::now),
            max_timestamp: Utc
                .timestamp_millis_opt(wire_file.max_timestamp_ms)
                .single()
                .unwrap_or_else(Utc::now),
            span_name_counts: wire_file
                .span_name_counts
                .into_iter()
                .map(|nc| (nc.name, nc.count as usize))
                .collect(),
            service_names: wire_file.service_names.into_iter().collect(),
            error_count: wire_file.error_count as usize,
            duration_min_ns,
            duration_max_ns,
        };

        // Reconstruct metadata
        let metadata = SegmentMetadata {
            id: segment_id,
            created_at: Utc
                .timestamp_millis_opt(wire_file.created_at_ms)
                .single()
                .unwrap_or_else(Utc::now),
            span_count: wire_file.span_count as usize,
            min_timestamp: stats.min_timestamp,
            max_timestamp: stats.max_timestamp,
            size_bytes: data.len(),
            projects: wire_file.projects,
            checksum: wire_file.checksum,
        };

        let segment = Self {
            metadata,
            stats,
            spans,
        };

        // Verify checksum
        segment.verify()?;

        Ok(segment)
    }

    /// Verify segment integrity by checking checksum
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

/// Hex encoding helper for checksum display
mod hex {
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
        assert!(key.starts_with("segments/"));
        assert!(key.ends_with(".seg"));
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
}
