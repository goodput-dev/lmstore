//! Indexes follow segment rewrites: compaction, migration, and crash
//! recovery from the index journal.

use bytes::Bytes;
use chrono::{Duration, Utc};
use lmql_core::{Span, TraceId};
use lmql_index::{
    IndexSet, NumericRangeIndex, PartitionIndex, TextIndex, TextIndexConfig, TimeBucket, TraceIndex,
};
use lmql_storage::lifecycle::{
    migrate_legacy_segments, recover_index_journal, JournalSegment, JournaledCommit,
    SegmentLifecycleHook, INDEX_JOURNAL_PREFIX,
};
use lmql_storage::{
    CompactionTask, Compactor, ManifestManager, MemoryBackend, ObjectStorage, Segment, SegmentEntry,
};
use std::collections::HashSet;
use std::sync::Arc;

fn spans(project: &str, n: usize, word: &str) -> Vec<Span> {
    let now = Utc::now();
    (0..n)
        .map(|i| {
            Span::new(format!("op.{}", i % 3), project)
                .with_start_time(now - Duration::minutes(i as i64))
                .with_end_time(now - Duration::minutes(i as i64) + Duration::milliseconds(5))
                .with_attribute("message", format!("{} payload {}", word, i))
        })
        .collect()
}

fn index_set() -> IndexSet {
    IndexSet {
        trace: Some(Arc::new(TraceIndex::new())),
        partition: Some(Arc::new(
            PartitionIndex::in_memory(TimeBucket::default()).unwrap(),
        )),
        duration: Some(Arc::new(NumericRangeIndex::in_memory("duration_ns"))),
        text: Some(Arc::new(
            TextIndex::new(TextIndexConfig::default()).unwrap(),
        )),
        time_bucket: TimeBucket::default(),
    }
}

struct Store {
    storage: Arc<dyn ObjectStorage>,
    manifest: Arc<ManifestManager>,
    segments: Vec<Segment>,
    entries: Vec<SegmentEntry>,
}

/// Write segments the way ingest does: index, then commit.
async fn store(indexes: &IndexSet, legacy: bool) -> Store {
    let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
    let manifest = Arc::new(ManifestManager::new(storage.clone()).await.unwrap());
    let mut segments = Vec::new();
    let mut entries = Vec::new();
    for (project, word) in [("p", "alpha"), ("p", "bravo"), ("q", "charlie")] {
        let segment = Segment::new(spans(project, 20, word));
        let (key, data) = if legacy {
            (
                segment.metadata.legacy_storage_key(),
                segment.serialize_v1().unwrap(),
            )
        } else {
            (segment.metadata.storage_key(), segment.serialize().unwrap())
        };
        storage.put(&key, Bytes::from(data.clone())).await.unwrap();
        indexes.segment_written(&segment).unwrap();
        let entry = SegmentEntry::for_segment(&segment, key, data.len());
        manifest.commit_segment(entry.clone()).await.unwrap();
        segments.push(segment);
        entries.push(entry);
    }
    indexes.flush().unwrap();
    Store {
        storage,
        manifest,
        segments,
        entries,
    }
}

/// Every index lookup must resolve to live segments that hold the data.
async fn assert_indexes_match_manifest(store: &Store, indexes: &IndexSet, all_spans: &[Span]) {
    let current = store.manifest.current().await;
    let live: HashSet<String> = current
        .segments()
        .iter()
        .map(|e| e.id.to_string())
        .collect();
    let trace = indexes.trace.as_ref().unwrap();

    // Trace index: every trace resolves to exactly the live segments that
    // contain it, and every live segment is covered.
    for span in all_spans {
        let locations = trace.lookup(span.trace_id()).unwrap().unwrap_or_default();
        let ids: HashSet<String> = locations.into_iter().map(|l| l.segment_id).collect();
        assert!(!ids.is_empty(), "trace {} lost", span.trace_id());
        assert!(
            ids.is_subset(&live),
            "stale ids {:?} (live {:?})",
            ids,
            live
        );
        for id in &ids {
            let entry = current
                .segments()
                .iter()
                .find(|e| &e.id.to_string() == id)
                .unwrap();
            let seg = Segment::deserialize(&store.storage.get(&entry.storage_key).await.unwrap())
                .unwrap();
            assert!(seg.contains_trace(span.trace_id()));
        }
    }
    for id in &live {
        assert!(trace.is_segment_indexed(id), "segment {} not covered", id);
    }
    for id in trace.indexed_segment_ids() {
        assert!(live.contains(&id), "coverage for removed segment {}", id);
    }

    // Partition and duration indexes hold exactly the live segments.
    let partition: HashSet<String> = indexes
        .partition
        .as_ref()
        .unwrap()
        .all_segment_ids()
        .unwrap()
        .into_iter()
        .collect();
    assert_eq!(partition, live);
    let duration: HashSet<String> = indexes
        .duration
        .as_ref()
        .unwrap()
        .all_segments()
        .into_iter()
        .collect();
    assert_eq!(duration, live);

    // Text index: hits point at live segments only, one per span.
    let text = indexes.text.as_ref().unwrap();
    for word in ["alpha", "bravo", "charlie"] {
        let hits = text.search(word, 1000).unwrap();
        assert_eq!(hits.len(), 20, "text hits for {}", word);
        assert!(hits.iter().all(|h| live.contains(&h.segment_id)));
    }
}

#[tokio::test]
async fn compaction_updates_every_index() {
    let indexes = index_set();
    let store = store(&indexes, false).await;
    let all: Vec<Span> = store
        .segments
        .iter()
        .flat_map(|s| s.spans.clone())
        .collect();
    assert_indexes_match_manifest(&store, &indexes, &all).await;

    let compactor = Compactor::new(store.storage.clone(), store.manifest.clone())
        .with_hook(Arc::new(indexes.clone()));
    let task = CompactionTask {
        source_segments: store.entries.clone(),
        time_bucket: None,
        estimated_size: 0,
    };
    let (new_entries, _) = compactor.compact(task).await.unwrap();
    assert_eq!(new_entries.len(), 2, "one merged segment per project");
    for old in &store.entries {
        assert!(!store.storage.exists(&old.storage_key).await.unwrap());
    }
    assert!(store
        .storage
        .list(INDEX_JOURNAL_PREFIX)
        .await
        .unwrap()
        .is_empty());
    assert_indexes_match_manifest(&store, &indexes, &all).await;
}

#[tokio::test]
async fn migration_updates_every_index() {
    let indexes = index_set();
    let store = store(&indexes, true).await;
    let all: Vec<Span> = store
        .segments
        .iter()
        .flat_map(|s| s.spans.clone())
        .collect();
    // Pre-coverage data: the trace index has the entries but does not know
    // the segments are complete.
    let trace = indexes.trace.as_ref().unwrap();
    for e in &store.entries {
        trace.insert_segment(&e.id.to_string(), Vec::new()).unwrap();
    }
    let report = migrate_legacy_segments(store.storage.clone(), &store.manifest, false, &indexes)
        .await
        .unwrap();
    assert_eq!(report.migrated.len(), 3);
    assert!(report.failed.is_empty());
    let current = store.manifest.current().await;
    assert!(current.segments().iter().all(|e| !e.is_legacy_format()));
    assert_indexes_match_manifest(&store, &indexes, &all).await;
}

fn trace_ids(segment: &Segment) -> Vec<TraceId> {
    segment.spans.iter().map(|s| s.trace_id()).collect()
}

#[tokio::test]
async fn crash_before_commit_is_rolled_back() {
    let indexes = index_set();
    let store = store(&indexes, false).await;
    let trace = indexes.trace.as_ref().unwrap();

    // A compaction that indexed and wrote its output, then crashed before
    // the manifest commit.
    let merged = Segment::new(
        store.segments[..2]
            .iter()
            .flat_map(|s| s.spans.clone())
            .collect(),
    );
    let key = merged.metadata.storage_key();
    let journal = JournaledCommit::begin(
        store.storage.as_ref(),
        &indexes,
        "compact",
        vec![JournalSegment {
            id: merged.metadata.id,
            storage_key: key.clone(),
        }],
        store.entries[..2].iter().map(|e| e.id).collect(),
        store.entries[..2]
            .iter()
            .map(|e| e.storage_key.clone())
            .collect(),
    )
    .await
    .unwrap();
    store
        .storage
        .put(&key, Bytes::from(merged.serialize().unwrap()))
        .await
        .unwrap();
    journal.index_added([&merged]).unwrap();
    drop(journal); // crash

    let new_id = merged.metadata.id.to_string();
    assert!(trace.is_segment_indexed(&new_id));
    let report = recover_index_journal(
        store.storage.as_ref(),
        &store.manifest,
        &indexes,
        Duration::zero(),
    )
    .await
    .unwrap();
    assert_eq!(report.rolled_back.len(), 1);
    assert!(!trace.is_segment_indexed(&new_id));
    assert!(!store.storage.exists(&key).await.unwrap());
    for old in &store.entries {
        assert!(store.storage.exists(&old.storage_key).await.unwrap());
    }
    let all: Vec<Span> = store
        .segments
        .iter()
        .flat_map(|s| s.spans.clone())
        .collect();
    assert_indexes_match_manifest(&store, &indexes, &all).await;
}

#[tokio::test]
async fn crash_after_commit_is_completed() {
    let indexes = index_set();
    let store = store(&indexes, false).await;
    let trace = indexes.trace.as_ref().unwrap();

    let merged = Segment::new(
        store.segments[..2]
            .iter()
            .flat_map(|s| s.spans.clone())
            .collect(),
    );
    let key = merged.metadata.storage_key();
    let data = merged.serialize().unwrap();
    let journal = JournaledCommit::begin(
        store.storage.as_ref(),
        &indexes,
        "compact",
        vec![JournalSegment {
            id: merged.metadata.id,
            storage_key: key.clone(),
        }],
        store.entries[..2].iter().map(|e| e.id).collect(),
        store.entries[..2]
            .iter()
            .map(|e| e.storage_key.clone())
            .collect(),
    )
    .await
    .unwrap();
    store
        .storage
        .put(&key, Bytes::from(data.clone()))
        .await
        .unwrap();
    journal.index_added([&merged]).unwrap();
    let old_ids: Vec<_> = store.entries[..2].iter().map(|e| e.id).collect();
    let new_entry = SegmentEntry::for_segment(&merged, key.clone(), data.len());
    store
        .manifest
        .commit_edit(move |m| {
            m.remove_segments_by_id(&old_ids);
            m.add_segments(vec![new_entry.clone()]);
        })
        .await
        .unwrap();
    drop(journal); // crash before old entries were removed

    // Old ids are still indexed (stale but harmless: not in the manifest).
    let old_id = store.entries[0].id.to_string();
    assert!(trace.is_segment_indexed(&old_id));
    // Young journals are left alone (another process may own them).
    let young = recover_index_journal(
        store.storage.as_ref(),
        &store.manifest,
        &indexes,
        Duration::hours(1),
    )
    .await
    .unwrap();
    assert_eq!(young.in_flight.len(), 1);

    let report = recover_index_journal(
        store.storage.as_ref(),
        &store.manifest,
        &indexes,
        Duration::zero(),
    )
    .await
    .unwrap();
    assert_eq!(report.completed.len(), 1);
    assert!(!trace.is_segment_indexed(&old_id));
    for old in &store.entries[..2] {
        assert!(!store.storage.exists(&old.storage_key).await.unwrap());
    }
    for id in trace_ids(&store.segments[0]) {
        let ids: Vec<String> = trace
            .lookup(id)
            .unwrap()
            .unwrap()
            .into_iter()
            .map(|l| l.segment_id)
            .collect();
        assert_eq!(ids, vec![merged.metadata.id.to_string()]);
    }
    let all: Vec<Span> = store
        .segments
        .iter()
        .flat_map(|s| s.spans.clone())
        .collect();
    assert_indexes_match_manifest(&store, &indexes, &all).await;
}
