//! Scan pushdown must not change query results.
//!
//! Every query runs twice over the same store: once with scan pushdown
//! (Vortex filter + projection) and once with full segment decodes. The
//! result rows must be identical. The store mixes v2 (Vortex) segments,
//! a legacy v1 (rkyv) segment and an archived segment.

use bytes::Bytes;
use chrono::{Duration, Utc};
use lmql_core::{Resource, Span, SpanEvent, SpanKind};
use lmql_query::exec::{ExecutionContext, QueryExecutor, Row};
use lmql_storage::{
    ManifestManager, MemoryBackend, ObjectStorage, Segment, SegmentEntry, StorageTier,
};
use std::sync::Arc;

fn make_spans(project: &str, n: i64, offset_min: i64) -> Vec<Span> {
    let now = Utc::now();
    (0..n)
        .map(|i| {
            let start = now - Duration::minutes(offset_min + i) + Duration::nanoseconds(i * 7919);
            let mut span = Span::new(format!("op.{}", i % 4), project)
                .with_start_time(start)
                .with_end_time(start + Duration::milliseconds(10 + (i % 13) * 37))
                .with_kind(if i % 2 == 0 {
                    SpanKind::Server
                } else {
                    SpanKind::Client
                })
                .with_resource(
                    Resource::new().with_attribute("service.name", format!("svc-{}", i % 3)),
                )
                .with_attribute("http.status_code", 200 + (i % 3) * 100)
                .with_attribute(
                    "gen_ai.request.model",
                    if i % 2 == 0 { "gpt-4o" } else { "claude" },
                )
                .with_attribute("gen_ai.usage.input_tokens", i * 11)
                .with_event(SpanEvent::new("chunk").with_attribute("n", i));
            match i % 5 {
                0 => span = span.with_error(format!("failure {}", i)),
                1 => span = span.with_ok(),
                _ => {}
            }
            span
        })
        .collect()
}

async fn put_segment(
    storage: &Arc<dyn ObjectStorage>,
    manifest: &ManifestManager,
    segment: Segment,
    legacy: bool,
    tier: StorageTier,
) {
    let (key, data) = if legacy {
        (
            segment.metadata.legacy_storage_key(),
            segment.serialize_v1().unwrap(),
        )
    } else {
        (segment.metadata.storage_key(), segment.serialize().unwrap())
    };
    storage.put(&key, Bytes::from(data.clone())).await.unwrap();
    let mut entry = SegmentEntry::for_segment(&segment, key, data.len());
    entry.tier = tier;
    manifest.commit_segment(entry).await.unwrap();
}

async fn store() -> Arc<dyn ObjectStorage> {
    let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
    let manifest = ManifestManager::new(storage.clone()).await.unwrap();
    put_segment(
        &storage,
        &manifest,
        Segment::new(make_spans("checkout", 120, 0)),
        false,
        StorageTier::Hot,
    )
    .await;
    put_segment(
        &storage,
        &manifest,
        Segment::new(make_spans("support", 80, 30)),
        false,
        StorageTier::Hot,
    )
    .await;
    // Legacy v1 segment (millisecond precision, read-only path).
    put_segment(
        &storage,
        &manifest,
        Segment::new(make_spans("checkout", 40, 200)),
        true,
        StorageTier::Hot,
    )
    .await;
    // Archived segment: invisible unless include_archive.
    put_segment(
        &storage,
        &manifest,
        Segment::new(make_spans("checkout", 10, 5000)),
        false,
        StorageTier::Archive,
    )
    .await;
    storage
}

fn normalize(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|row| {
            let mut fields: Vec<String> = row
                .iter()
                .filter(|(k, _)| !k.starts_with('_'))
                .map(|(k, v)| format!("{}={:?}", k, v))
                .collect();
            fields.sort();
            fields.join("|")
        })
        .collect()
}

const QUERIES: &[&str] = &[
    "from spans()",
    "from spans() | limit 25",
    "from spans(project = \"checkout\")",
    "from spans(project = \"support\") | where span.name = \"op.1\"",
    "from spans() | where span.name = \"op.2\" | select span.trace_id, span.name, span.duration_ms",
    "from spans() | where span.start_time > ago(1h) | select span.name, span.start_time",
    "from spans() | where span.end_time >= ago(90m) and span.kind = \"server\"",
    "from spans() | where span.status = \"ok\" | summarize count(*) by span.name",
    "from spans() | where span.status = \"unset\" | select span.span_id",
    "from spans() | where span.resource.service.name = \"svc-1\" | select span.name, span.project",
    "from spans() | where span.project = \"checkout\" and span.name = \"op.0\" | select span.span_id, span.status",
    "from spans() | where span.attributes.http.status_code = 300 | select span.name",
    "from spans() | summarize count(*) by span.attributes.gen_ai.request.model",
    "from spans() | select span.name, span.attributes.gen_ai.usage.input_tokens",
    "from spans() | where span.duration_ms > 200 | sort by span.duration_ms desc | limit 7",
    "from spans() | sort by span.start_time | limit 5 | where span.name = \"op.3\"",
    "from spans() | select *",
    "from spans() | summarize count(*) by span.project",
    "from traces(project = \"checkout\")",
    "from traces()",
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pushdown_matches_full_decode() {
    let storage = store().await;
    let with = QueryExecutor::new(Arc::new(
        ExecutionContext::new(storage.clone()).with_scan_pushdown(true),
    ));
    let without = QueryExecutor::new(Arc::new(
        ExecutionContext::new(storage.clone()).with_scan_pushdown(false),
    ));

    for q in QUERIES {
        let a = with
            .execute(q)
            .await
            .unwrap_or_else(|e| panic!("{}: {}", q, e));
        let b = without
            .execute(q)
            .await
            .unwrap_or_else(|e| panic!("{}: {}", q, e));
        let (mut na, mut nb) = (normalize(&a.rows), normalize(&b.rows));
        // Row order is preserved by pushdown; compare sorted only where the
        // engine's output order is hash-based (trace grouping, summarize).
        if q.contains("traces(") || q.contains("summarize") {
            na.sort();
            nb.sort();
        }
        assert_eq!(na, nb, "results differ for query: {}", q);
        assert!(!na.is_empty(), "query returned no rows (weak check): {}", q);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pushdown_is_planned_and_reduces_rows() {
    let q = "from spans() | where span.name = \"op.2\" and span.start_time > ago(1h) | select span.name";
    let query = lmql_query::parser::Parser::parse(q).unwrap();
    let plan = lmql_query::plan::Planner::plan(&query);
    let explain = plan.explain();
    assert!(explain.contains("name=op.2"), "{}", explain);
    assert!(explain.contains("start_time>="), "{}", explain);
    assert!(explain.contains("columns=core"), "{}", explain);

    // Queries that read attributes must not use the core projection.
    let q2 = "from spans() | select span.attributes.http.status_code";
    let plan2 = lmql_query::plan::Planner::plan(&lmql_query::parser::Parser::parse(q2).unwrap());
    assert!(!plan2.explain().contains("columns=core"));

    let storage = store().await;
    let exec = QueryExecutor::new(Arc::new(ExecutionContext::new(storage)));
    let result = exec.execute(q).await.unwrap();
    assert!(!result.rows.is_empty());
    assert!(result.rows.iter().all(
        |r| matches!(r.get("span.name"), Some(lmql_query::exec::Value::String(s)) if s == "op.2")
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_segments_excluded_by_default() {
    let storage = store().await;
    let q = "from spans(project = \"checkout\") | summarize count(*)";
    let hot = QueryExecutor::new(Arc::new(ExecutionContext::new(storage.clone())));
    let all = QueryExecutor::new(Arc::new(
        ExecutionContext::new(storage).with_include_archive(true),
    ));
    let count = |rows: &[Row]| -> i64 {
        rows[0]
            .values()
            .find_map(|v| match v {
                lmql_query::exec::Value::Int(n) => Some(*n),
                _ => None,
            })
            .unwrap()
    };
    let hot_rows = hot.execute(q).await.unwrap().rows;
    let all_rows = all.execute(q).await.unwrap().rows;
    assert_eq!(count(&hot_rows), 160);
    assert_eq!(count(&all_rows), 170);
}
