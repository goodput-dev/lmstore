//! Legacy segment format v1: a single rkyv blob (`.seg`).
//!
//! v1 is **read-only** in production: data already in object storage stays
//! readable, and compaction / `lmstore storage migrate` rewrite it as v2.
//! [`encode`] exists only so tests, benches and migration fixtures can produce
//! v1 bytes; nothing in the write path calls it.
//!
//! v1 stores timestamps as milliseconds, so spans decoded from v1 have
//! millisecond precision.

use crate::segment::{ColumnStats, Segment, SegmentId, SegmentMetadata};
use crate::wire::{WireNameCount, WireSegmentFile, WireSpan};
use chrono::{TimeZone, Utc};
use lmql_core::{Error, Result, Span};

/// Format version stored in v1 files.
pub const V1_FORMAT_VERSION: u32 = 1;

/// Encode a segment in the legacy v1 format (tests, benches and fixtures only).
#[doc(hidden)]
pub fn encode(segment: &Segment) -> Result<Vec<u8>> {
    let wire_spans: Vec<WireSpan> = segment.spans.iter().map(WireSpan::from).collect();

    let wire_file = WireSegmentFile {
        version: V1_FORMAT_VERSION,
        segment_id: segment.metadata.id.to_string(),
        created_at_ms: segment.metadata.created_at.timestamp_millis(),
        span_count: segment.metadata.span_count as u32,
        min_timestamp_ms: segment.metadata.min_timestamp.timestamp_millis(),
        max_timestamp_ms: segment.metadata.max_timestamp.timestamp_millis(),
        projects: segment.metadata.projects.clone(),
        checksum: segment.metadata.checksum.clone(),
        spans: wire_spans,
        service_names: segment.stats.service_names.iter().cloned().collect(),
        span_name_counts: segment
            .stats
            .span_name_counts
            .iter()
            .map(|(k, v)| WireNameCount {
                name: k.clone(),
                count: *v as u32,
            })
            .collect(),
        error_count: segment.stats.error_count as u32,
    };

    wire_file.to_bytes().map_err(Error::Serialization)
}

/// Decode a v1 segment (without checksum verification).
pub fn decode(data: &[u8]) -> Result<Segment> {
    let wire_file = WireSegmentFile::from_bytes(data).map_err(Error::Serialization)?;

    if wire_file.version != V1_FORMAT_VERSION {
        return Err(Error::SegmentCorrupted {
            segment_id: wire_file.segment_id.clone(),
            reason: format!(
                "version mismatch: expected {}, got {}",
                V1_FORMAT_VERSION, wire_file.version
            ),
        });
    }

    let segment_id = wire_file
        .segment_id
        .parse::<uuid::Uuid>()
        .map(SegmentId::from_uuid)
        .map_err(|e| Error::Serialization(format!("invalid segment id: {}", e)))?;

    let spans: Vec<Span> = wire_file
        .spans
        .into_iter()
        .map(|ws| ws.into_span())
        .collect();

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

    Ok(Segment {
        metadata,
        stats,
        spans,
    })
}
