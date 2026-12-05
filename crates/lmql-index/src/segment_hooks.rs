//! Keep indexes in step with segment lifecycle operations (migration,
//! retention, project deletion) that happen outside the ingest path.

use crate::{NumericRangeIndex, PartitionIndex, TextIndex, TimeBucket, TraceIndex, TraceLocation};
use lmql_core::Result;
use lmql_storage::{Segment, SegmentId, SegmentLifecycleHook};
use std::path::Path;
use std::sync::Arc;

/// The set of indexes to update. Any index may be absent.
#[derive(Default, Clone)]
pub struct IndexSet {
    pub trace: Option<Arc<TraceIndex>>,
    pub partition: Option<Arc<PartitionIndex>>,
    pub duration: Option<Arc<NumericRangeIndex>>,
    pub text: Option<Arc<TextIndex>>,
    pub time_bucket: TimeBucket,
}

impl IndexSet {
    /// Open the persistent indexes the server keeps under
    /// `{data_dir}/indexes` (`trace_index`, `partition_index`), if present.
    ///
    /// The indexes are sled databases; opening fails while a server holds
    /// them, so lifecycle commands must run with the server stopped (or via
    /// the server itself).
    pub fn open_persistent(data_dir: &Path) -> Result<Self> {
        let dir = data_dir.join("indexes");
        let mut set = IndexSet::default();
        let trace_path = dir.join("trace_index");
        if trace_path.exists() {
            set.trace = Some(Arc::new(TraceIndex::with_persistence(&trace_path)?));
        }
        let partition_path = dir.join("partition_index");
        if partition_path.exists() {
            set.partition = Some(Arc::new(PartitionIndex::new(
                &partition_path,
                set.time_bucket.clone(),
            )?));
        }
        Ok(set)
    }

    pub fn is_empty(&self) -> bool {
        self.trace.is_none()
            && self.partition.is_none()
            && self.duration.is_none()
            && self.text.is_none()
    }

    /// Flush persistent indexes (and commit the text index).
    pub fn flush(&self) -> Result<()> {
        if let Some(trace) = &self.trace {
            trace.flush()?;
        }
        if let Some(partition) = &self.partition {
            partition.flush()?;
        }
        if let Some(duration) = &self.duration {
            duration.flush()?;
        }
        if let Some(text) = &self.text {
            text.commit()?;
        }
        Ok(())
    }
}

impl SegmentLifecycleHook for IndexSet {
    fn segment_removed(&self, id: &SegmentId) -> Result<()> {
        let id = id.to_string();
        if let Some(trace) = &self.trace {
            trace.remove_segment(&id)?;
        }
        if let Some(partition) = &self.partition {
            partition.remove_segment(&id)?;
        }
        if let Some(duration) = &self.duration {
            duration.remove(&id)?;
        }
        if let Some(text) = &self.text {
            text.delete_segment(&id)?;
        }
        Ok(())
    }

    fn segment_written(&self, segment: &Segment) -> Result<()> {
        let id = segment.metadata.id.to_string();
        if let Some(trace) = &self.trace {
            let entries = segment
                .spans
                .iter()
                .map(|span| {
                    let bucket = self.time_bucket.bucket_for(span.start_time);
                    (span.trace_id(), TraceLocation::new(&id, bucket))
                })
                .collect();
            trace.insert_segment(&id, entries)?;
        }
        if let Some(partition) = &self.partition {
            partition.add_segment(
                &id,
                segment.metadata.min_timestamp,
                segment.metadata.max_timestamp,
                segment.metadata.span_count,
            )?;
        }
        if let Some(duration) = &self.duration {
            if let (Some(min), Some(max)) =
                (segment.stats.duration_min_ns, segment.stats.duration_max_ns)
            {
                duration.insert(id.as_str(), min, max, segment.metadata.span_count)?;
            }
        }
        if let Some(text) = &self.text {
            // Replace, so re-indexing a segment does not duplicate documents.
            text.delete_segment(&id)?;
            let docs = segment
                .spans
                .iter()
                .map(|span| crate::TextDocument::from_span(span, &id))
                .collect();
            text.index_batch(docs)?;
        }
        Ok(())
    }

    fn flush(&self) -> Result<()> {
        IndexSet::flush(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lmql_core::Span;

    #[test]
    fn test_index_set_follows_segment_lifecycle() {
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(temp.path().join("indexes/trace_index")).unwrap();
        std::fs::create_dir_all(temp.path().join("indexes/partition_index")).unwrap();
        let set = IndexSet::open_persistent(temp.path()).unwrap();
        assert!(set.trace.is_some() && set.partition.is_some());

        let segment = Segment::new(vec![Span::new("a", "p"), Span::new("b", "p")]);
        let trace_id = segment.spans[0].trace_id();
        set.segment_written(&segment).unwrap();
        let trace = set.trace.as_ref().unwrap();
        let partition = set.partition.as_ref().unwrap();
        assert!(!trace.lookup(trace_id).unwrap().unwrap().is_empty());
        assert!(partition
            .all_segment_ids()
            .unwrap()
            .contains(&segment.metadata.id.to_string()));

        set.segment_removed(&segment.metadata.id).unwrap();
        assert!(trace.lookup(trace_id).unwrap().is_none());
        assert!(!partition
            .all_segment_ids()
            .unwrap()
            .contains(&segment.metadata.id.to_string()));
        set.flush().unwrap();
    }
}
