//! Segment merging for compaction
//!
//! Merges multiple segments into a single segment, combining spans and stats.
//! Uses rayon for parallel processing.

use lmql_core::{Result, Span};
use rayon::prelude::*;

use crate::segment::{ColumnStats, Segment};

/// Statistics from a merge operation
#[derive(Debug, Clone, Default)]
pub struct MergeStats {
    /// Number of source segments merged
    pub source_segments: usize,
    /// Total spans from all sources
    pub total_spans: usize,
    /// Size of merged segment (bytes)
    pub merged_size_bytes: usize,
}

/// Segment merger for combining multiple segments
pub struct SegmentMerger;

impl SegmentMerger {
    /// Merge multiple segments into one
    ///
    /// The merged segment will contain all spans from source segments,
    /// sorted by start_time for efficient time-range queries.
    pub fn merge(segments: Vec<Segment>) -> Result<(Segment, MergeStats)> {
        if segments.is_empty() {
            return Ok((Segment::new(vec![]), MergeStats::default()));
        }

        if segments.len() == 1 {
            let stats = MergeStats {
                source_segments: 1,
                total_spans: segments[0].spans.len(),
                merged_size_bytes: segments[0].metadata.size_bytes,
            };
            return Ok((segments.into_iter().next().unwrap(), stats));
        }

        let source_count = segments.len();

        // Collect all spans from all segments in parallel
        let all_spans: Vec<Span> = segments.into_par_iter().flat_map(|s| s.spans).collect();

        let total_span_count = all_spans.len();

        // Sort by start_time for efficient time-range queries
        let mut sorted_spans = all_spans;
        sorted_spans.par_sort_by_key(|s| s.start_time);

        // Create new merged segment
        let merged = Segment::new(sorted_spans);

        let stats = MergeStats {
            source_segments: source_count,
            total_spans: total_span_count,
            merged_size_bytes: merged.metadata.size_bytes,
        };

        Ok((merged, stats))
    }

    /// Merge segments and split the result by project.
    ///
    /// Produces one segment per project (v2 segments hold exactly one
    /// project), each sorted by `(project, start_time)`. Sources may be v1 or
    /// v2; the outputs are always written as v2 by the caller.
    pub fn merge_by_project(segments: Vec<Segment>) -> Result<(Vec<Segment>, MergeStats)> {
        let source_count = segments.len();
        let all_spans: Vec<Span> = segments.into_par_iter().flat_map(|s| s.spans).collect();
        let total_spans = all_spans.len();

        let mut by_project: std::collections::BTreeMap<String, Vec<Span>> =
            std::collections::BTreeMap::new();
        for span in all_spans {
            by_project
                .entry(span.project.clone())
                .or_default()
                .push(span);
        }
        let merged: Vec<Segment> = by_project.into_values().map(Segment::new).collect();
        let stats = MergeStats {
            source_segments: source_count,
            total_spans,
            merged_size_bytes: merged.iter().map(|s| s.metadata.size_bytes).sum(),
        };
        Ok((merged, stats))
    }

    /// Merge column stats from multiple segments
    ///
    /// Useful when you only need combined stats without merging spans.
    pub fn merge_stats(stats_list: &[ColumnStats]) -> ColumnStats {
        if stats_list.is_empty() {
            return ColumnStats {
                min_timestamp: chrono::Utc::now(),
                max_timestamp: chrono::Utc::now(),
                span_name_counts: std::collections::HashMap::new(),
                service_names: std::collections::HashSet::new(),
                error_count: 0,
                duration_min_ns: None,
                duration_max_ns: None,
            };
        }

        let min_timestamp = stats_list.iter().map(|s| s.min_timestamp).min().unwrap();
        let max_timestamp = stats_list.iter().map(|s| s.max_timestamp).max().unwrap();

        let mut span_name_counts = std::collections::HashMap::new();
        let mut service_names = std::collections::HashSet::new();
        let mut error_count = 0;
        let mut duration_min_ns: Option<i64> = None;
        let mut duration_max_ns: Option<i64> = None;

        for stats in stats_list {
            for (name, count) in &stats.span_name_counts {
                *span_name_counts.entry(name.clone()).or_insert(0) += count;
            }
            service_names.extend(stats.service_names.iter().cloned());
            error_count += stats.error_count;

            // Merge duration stats
            if let Some(min) = stats.duration_min_ns {
                duration_min_ns = Some(duration_min_ns.map_or(min, |cur| cur.min(min)));
            }
            if let Some(max) = stats.duration_max_ns {
                duration_max_ns = Some(duration_max_ns.map_or(max, |cur| cur.max(max)));
            }
        }

        ColumnStats {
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

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, Utc};

    fn create_test_segment(span_count: usize, name_prefix: &str) -> Segment {
        let spans: Vec<Span> = (0..span_count)
            .map(|i| {
                let mut span = Span::new(format!("{}.op{}", name_prefix, i), "test-project");
                span.start_time = Utc::now() - Duration::minutes(i as i64);
                span.end_time = span.start_time + Duration::seconds(1);
                span
            })
            .collect();
        Segment::new(spans)
    }

    #[test]
    fn test_merge_empty() {
        let (merged, stats) = SegmentMerger::merge(vec![]).unwrap();
        assert!(merged.spans.is_empty());
        assert_eq!(stats.source_segments, 0);
    }

    #[test]
    fn test_merge_single() {
        let segment = create_test_segment(10, "single");
        let (merged, stats) = SegmentMerger::merge(vec![segment]).unwrap();

        assert_eq!(merged.spans.len(), 10);
        assert_eq!(stats.source_segments, 1);
        assert_eq!(stats.total_spans, 10);
    }

    #[test]
    fn test_merge_multiple() {
        let seg1 = create_test_segment(5, "seg1");
        let seg2 = create_test_segment(7, "seg2");
        let seg3 = create_test_segment(3, "seg3");

        let (merged, stats) = SegmentMerger::merge(vec![seg1, seg2, seg3]).unwrap();

        assert_eq!(merged.spans.len(), 15);
        assert_eq!(stats.source_segments, 3);
        assert_eq!(stats.total_spans, 15);
    }

    #[test]
    fn test_merge_sorted_by_time() {
        let seg1 = create_test_segment(5, "a");
        let seg2 = create_test_segment(5, "b");

        let (merged, _) = SegmentMerger::merge(vec![seg1, seg2]).unwrap();

        // Verify spans are sorted by start_time
        for window in merged.spans.windows(2) {
            assert!(window[0].start_time <= window[1].start_time);
        }
    }

    #[test]
    fn test_merge_stats() {
        let stats1 = ColumnStats {
            min_timestamp: Utc::now() - Duration::hours(2),
            max_timestamp: Utc::now() - Duration::hours(1),
            span_name_counts: [("op1".to_string(), 5)].into_iter().collect(),
            service_names: ["svc1".to_string()].into_iter().collect(),
            error_count: 2,
            duration_min_ns: Some(100_000),
            duration_max_ns: Some(500_000),
        };

        let stats2 = ColumnStats {
            min_timestamp: Utc::now() - Duration::hours(1),
            max_timestamp: Utc::now(),
            span_name_counts: [("op1".to_string(), 3), ("op2".to_string(), 4)]
                .into_iter()
                .collect(),
            service_names: ["svc2".to_string()].into_iter().collect(),
            error_count: 1,
            duration_min_ns: Some(50_000),
            duration_max_ns: Some(800_000),
        };

        let merged = SegmentMerger::merge_stats(&[stats1, stats2]);

        assert_eq!(merged.span_name_counts.get("op1"), Some(&8));
        assert_eq!(merged.span_name_counts.get("op2"), Some(&4));
        assert_eq!(merged.service_names.len(), 2);
        assert_eq!(merged.error_count, 3);
        assert_eq!(merged.duration_min_ns, Some(50_000));
        assert_eq!(merged.duration_max_ns, Some(800_000));
    }

    #[test]
    fn test_merge_by_project() {
        let seg1 = Segment::new(vec![Span::new("a", "p1"), Span::new("b", "p2")]);
        let seg2 = Segment::new(vec![Span::new("c", "p1")]);
        let (merged, stats) = SegmentMerger::merge_by_project(vec![seg1, seg2]).unwrap();
        assert_eq!(stats.source_segments, 2);
        assert_eq!(stats.total_spans, 3);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].metadata.projects, vec!["p1".to_string()]);
        assert_eq!(merged[0].spans.len(), 2);
        assert_eq!(merged[1].metadata.projects, vec!["p2".to_string()]);
    }
}
