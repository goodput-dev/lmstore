//! Scan pushdown must not change query results.
//!
//! Every query runs twice over the same store: once with scan pushdown
//! (Vortex filter + projection) and once with full segment decodes. The
//! result rows must be identical. The store mixes v2 (Vortex) segments with
//! integer id columns, a v2 segment with the legacy binary id columns (format
//! minor 0), a legacy v1 (rkyv) segment and an archived segment.

use bytes::Bytes;
use chrono::{Duration, Utc};
use lmql_core::{AttributeValue, Resource, Span, SpanEvent, SpanKind};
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
                .with_resource(if i % 23 == 0 {
                    // No service.name at all.
                    Resource::new().with_attribute("host", "h1")
                } else {
                    Resource::new().with_attribute("service.name", format!("svc-{}", i % 3))
                })
                .with_attribute("http.status_code", 200 + (i % 3) * 100)
                .with_attribute("tier", format!("t{}", i % 4))
                .with_attribute("cached", i % 3 == 0)
                .with_attribute("temperature", (i % 5) as f64 / 10.0)
                .with_attribute(
                    "gen_ai.request.model",
                    if i % 2 == 0 { "gpt-4o" } else { "claude" },
                )
                .with_attribute(
                    "gen_ai.response.model",
                    if i % 3 == 0 {
                        "gpt-4o-2024-08-06"
                    } else {
                        "claude-3-5"
                    },
                )
                .with_attribute(
                    "label",
                    if i % 2 == 0 {
                        format!("Alpha-{}", i % 3)
                    } else {
                        format!("alpha-{}", i % 3)
                    },
                )
                // Arrays: the engine reads them rendered (`[t1, b]`); some
                // spans hold that rendering as a plain string.
                .with_attribute(
                    "tags",
                    if i % 3 == 0 {
                        AttributeValue::StringArray(vec![format!("t{}", i % 4), "b".into()])
                    } else {
                        AttributeValue::String(format!("[t{}, b]", i % 4))
                    },
                )
                .with_event(SpanEvent::new("chunk").with_attribute("n", i));
            // Token counts: integers, a float (kept in the attribute list),
            // and spans without any.
            span = match i % 17 {
                3 => span.with_attribute("gen_ai.usage.input_tokens", 512.5),
                5 => span,
                _ => span
                    .with_attribute("gen_ai.usage.input_tokens", i * 11)
                    .with_attribute("gen_ai.usage.output_tokens", i % 40),
            };
            match i % 5 {
                0 => span = span.with_error(format!("failure {}", i)),
                1 => span = span.with_ok(),
                _ => {}
            }
            span
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Format {
    V2,
    V2LegacyBinaryIds,
    V1,
}

async fn put_segment(
    storage: &Arc<dyn ObjectStorage>,
    manifest: &ManifestManager,
    segment: Segment,
    format: Format,
    tier: StorageTier,
) -> Segment {
    let (key, data) = match format {
        Format::V1 => (
            segment.metadata.legacy_storage_key(),
            segment.serialize_v1().unwrap(),
        ),
        Format::V2 => (segment.metadata.storage_key(), segment.serialize().unwrap()),
        Format::V2LegacyBinaryIds => (
            segment.metadata.storage_key(),
            segment.serialize_legacy_binary_ids().unwrap(),
        ),
    };
    storage.put(&key, Bytes::from(data.clone())).await.unwrap();
    let mut entry = SegmentEntry::for_segment(&segment, key, &data);
    entry.tier = tier;
    manifest.commit_segment(entry).await.unwrap();
    segment
}

struct Store {
    storage: Arc<dyn ObjectStorage>,
    /// Segments in commit order: v2, v2, v1, archived v2, legacy-binary v2.
    segments: Vec<Segment>,
}

async fn store() -> Store {
    let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
    let manifest = ManifestManager::new(storage.clone()).await.unwrap();
    let mut segments = Vec::new();
    for (spans, format, tier) in [
        (make_spans("checkout", 120, 0), Format::V2, StorageTier::Hot),
        (make_spans("support", 80, 30), Format::V2, StorageTier::Hot),
        // Legacy v1 segment (millisecond precision, read-only path).
        (
            make_spans("checkout", 40, 200),
            Format::V1,
            StorageTier::Hot,
        ),
        // Archived segment: invisible unless include_archive.
        (
            make_spans("checkout", 10, 5000),
            Format::V2,
            StorageTier::Archive,
        ),
        // v2 file written before integer ids (binary id columns).
        (
            make_spans("support", 30, 400),
            Format::V2LegacyBinaryIds,
            StorageTier::Hot,
        ),
    ] {
        segments.push(put_segment(&storage, &manifest, Segment::new(spans), format, tier).await);
    }
    Store { storage, segments }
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

/// Queries whose WHERE pushes a predicate into the scan (checked in EXPLAIN).
/// `{t1}`, `{t2}` are trace ids from a v2 and the legacy-binary segment,
/// `{t3}` one from the archived segment.
const PUSHED_QUERIES: &[&str] = &[
    // Time: lower and upper bounds, inclusive and exclusive, both columns.
    "from spans() | where span.start_time < ago(30m) | select span.span_id, span.start_time",
    "from spans() | where span.start_time <= ago(45m) and span.start_time >= ago(3h) | select span.span_id",
    "from spans() | where span.end_time < ago(1h) | select span.span_id, span.end_time",
    "from spans() | where span.end_time > ago(100m) and span.end_time <= now() | select span.span_id",
    "from spans() | where span.start_time between ago(4h) and ago(1h) | select span.span_id",
    "from spans() | where ago(1h) > span.start_time | select span.span_id",
    // Duration.
    "from spans() | where span.duration_ms >= 200 and span.duration_ms < 400 | select span.span_id, span.duration_ms",
    "from spans() | where span.duration_ns > 300ms | select span.span_id",
    "from spans() | where span.duration_ms = 47 | select span.span_id",
    "from spans() | where span.duration_ms between 100 and 250 | select span.span_id",
    "from spans() | where span.duration_ns <= 47ms",
    // Status: every value, negation.
    "from spans() | where span.status = \"ok\" | select span.span_id",
    "from spans() | where span.status = \"unset\" | select span.span_id",
    "from spans() | where span.status = \"error: failure 5\" | select span.span_id",
    "from spans() | where span.status != \"ok\" | select span.span_id, span.status",
    "from spans() | where span.status != \"unset\" | select span.span_id, span.status",
    "from spans() | where span.status in (\"ok\", \"unset\") | select span.span_id",
    "from spans() | where span.status not in (\"ok\") | select span.span_id",
    "from spans() | where starts_with(span.status, \"error\") | select span.span_id, span.status",
    "from spans() | where not (span.status = \"ok\") | select span.span_id",
    // Service: every spelling.
    "from spans() | where span.resource.service.name = \"svc-1\" | select span.name, span.project",
    "from spans() | where span.resource.service_name = \"svc-2\" | select span.span_id",
    "from spans() | where span.service = \"svc-0\" | select span.span_id, span.service",
    "from spans() | where span.service_name in (\"svc-0\", \"svc-2\") | select span.span_id",
    // Name, models, tokens.
    "from spans() | where span.name in (\"op.1\", \"op.3\") | select span.span_id",
    "from spans() | where span.attributes.gen_ai.request.model = \"gpt-4o\" | select span.span_id",
    "from spans() | where span.attributes.gen_ai.response.model in (\"claude-3-5\") | select span.span_id",
    "from spans() | where span.attributes.gen_ai.usage.input_tokens > 500 | select span.span_id",
    "from spans() | where span.attributes.gen_ai.usage.input_tokens < 100 | select span.span_id",
    "from spans() | where span.attributes.gen_ai.usage.input_tokens between 100 and 300",
    "from spans() | where span.attributes.gen_ai.usage.output_tokens <= 20 and span.name = \"op.2\"",
    // Trace ids.
    "from spans() | where span.trace_id = \"{t1}\"",
    "from spans() | where span.trace_id in (\"{t1}\", \"{t2}\", \"{t3}\") | select span.span_id",
    // Combined.
    "from spans(project = \"checkout\") | where span.status = \"ok\" and span.duration_ms < 300 and span.start_time < ago(10m) | summarize count(*) by span.name",
    // Span kind.
    "from spans() | where span.kind = \"server\" | select span.span_id, span.kind",
    "from spans() | where span.kind != \"client\" | select span.span_id",
    "from spans() | where span.kind in (\"client\", \"producer\") | select span.span_id",
    "from spans() | where span.kind not in (\"server\") | select span.span_id",
    "from spans() | where not (span.kind = \"server\") | select span.span_id",
    // Disjunctions.
    "from spans() | where span.name = \"op.1\" or span.name = \"op.3\" | select span.span_id",
    "from spans() | where span.status = \"ok\" or span.duration_ms > 300 | select span.span_id",
    "from spans() | where (span.service = \"svc-1\" and span.kind = \"server\") or span.attributes.gen_ai.request.model = \"claude\" | select span.span_id",
    "from spans() | where span.start_time > ago(20m) or span.start_time < ago(300m) | select span.span_id",
    "from spans() | where span.project = \"support\" and (span.name = \"op.0\" or span.attributes.tier = \"t1\" or span.kind = \"client\") | select span.span_id",
    "from spans() | where span.trace_id = \"{t1}\" or span.trace_id = \"{t2}\" | select span.span_id",
    "from spans() | where (span.name = \"op.1\" or span.name = \"op.2\") and (span.status = \"ok\" or span.kind = \"server\") | select span.span_id",
    // String functions and regexes.
    "from spans() | where contains(span.name, \"p.2\") | select span.span_id",
    "from spans() | where starts_with(span.service, \"svc-\") | select span.span_id",
    "from spans() | where ends_with(span.project, \"port\") | select span.span_id",
    "from spans() | where span.name matches \"^op.[13]$\" | select span.span_id",
    "from spans() | where span.name matches \"2\" | select span.span_id",
    "from spans() | where regex_match(span.attributes.gen_ai.response.model, \"2024\") | select span.span_id",
    "from spans() | where contains(span.attributes.gen_ai.request.model, \"gpt\") | select span.span_id",
    "from spans() | where starts_with(span.resource.service.name, \"svc-2\") | select span.span_id",
    // Attributes.
    "from spans() | where span.attributes.http.status_code = 300 | select span.span_id",
    "from spans() | where span.attributes.http.status_code = 300.0 | select span.span_id",
    "from spans() | where span.attributes.http.status_code in (200, 400) | select span.span_id",
    "from spans() | where span.attributes.tier = \"t2\" | select span.span_id",
    "from spans() | where span.attributes.tier in (\"t0\", \"t3\") | select span.span_id",
    "from spans() | where starts_with(span.attributes.tier, \"t1\") | select span.span_id",
    "from spans() | where span.attributes.tier matches \"^t[12]\" | select span.span_id",
    "from spans() | where span.attributes.cached = true | select span.span_id",
    "from spans() | where span.attributes.temperature = 0.3 | select span.span_id",
    "from spans() | where span.attributes.temperature = 0 | select span.span_id",
    "from spans() | where span.attributes.gen_ai.usage.input_tokens = 512.5 | select span.span_id",
    // Negations on every pushed column (null and missing values are kept).
    "from spans() | where span.name != \"op.1\" | select span.span_id",
    "from spans() | where span.service != \"svc-1\" | select span.span_id, span.service",
    "from spans() | where span.resource.service.name != \"svc-2\" | select span.span_id",
    "from spans() | where span.project != \"checkout\" | select span.span_id",
    "from spans() | where span.trace_id != \"{t1}\" | select span.span_id",
    "from spans() | where span.duration_ms != 47 | select span.span_id",
    "from spans() | where span.duration_ns != 47ms | select span.span_id",
    "from spans() | where span.attributes.tier != \"t2\" | select span.span_id",
    "from spans() | where span.attributes.gen_ai.request.model != \"claude\" | select span.span_id",
    "from spans() | where span.attributes.gen_ai.usage.input_tokens != 55 | select span.span_id",
    "from spans() | where span.attributes.gen_ai.usage.output_tokens != 3 | select span.span_id",
    "from spans() | where span.attributes.temperature != 0.3 | select span.span_id",
    "from spans() | where span.attributes.cached != true | select span.span_id",
    "from spans() | where span.attributes.missing != 1 | select span.span_id",
    "from spans() | where span.name not in (\"op.1\", \"op.2\") | select span.span_id",
    "from spans() | where span.service not in (\"svc-0\") | select span.span_id",
    "from spans() | where span.attributes.tier not in (\"t0\", \"t1\") | select span.span_id",
    "from spans() | where span.attributes.http.status_code not in (200, 300) | select span.span_id",
    "from spans() | where span.trace_id not in (\"{t1}\", \"{t2}\") | select span.span_id",
    "from spans() | where span.attributes.gen_ai.response.model not in (\"claude-3-5\") | select span.span_id",
    "from spans() | where not (span.name = \"op.1\" or span.attributes.tier = \"t2\") | select span.span_id",
    "from spans() | where not (span.name = \"op.1\" and span.kind = \"server\") | select span.span_id",
    "from spans() | where not contains(span.name, \"2\") | select span.span_id",
    "from spans() | where not starts_with(span.service, \"svc-1\") | select span.span_id",
    "from spans() | where not (span.name matches \"^op.[12]$\") | select span.span_id",
    "from spans() | where not (span.attributes.gen_ai.usage.input_tokens between 100 and 300) | select span.span_id",
    "from spans() | where span.attributes.http.status_code not between 250 and 350 | select span.span_id",
    "from spans() | where span.start_time not between ago(4h) and ago(1h) | select span.span_id",
    "from spans() | where not (span.start_time > ago(1h)) | select span.span_id",
    // Ordering comparisons on arbitrary attributes, per kind.
    "from spans() | where span.attributes.http.status_code > 250 | select span.span_id",
    "from spans() | where span.attributes.http.status_code >= 300 | select span.span_id",
    "from spans() | where span.attributes.http.status_code < 300 | select span.span_id",
    "from spans() | where span.attributes.http.status_code <= 300.5 | select span.span_id",
    "from spans() | where span.attributes.http.status_code between 250 and 450 | select span.span_id",
    "from spans() | where span.attributes.temperature < 0.25 | select span.span_id",
    "from spans() | where span.attributes.temperature >= 0.2 | select span.span_id",
    "from spans() | where span.attributes.temperature > 0 | select span.span_id",
    "from spans() | where span.attributes.tier >= \"t2\" | select span.span_id",
    "from spans() | where span.attributes.tier < \"t1\" | select span.span_id",
    "from spans() | where span.attributes.tier > 3 | select span.span_id",
    "from spans() | where span.attributes.tier < 3 or span.name = \"op.1\" | select span.span_id",
    "from spans() | where span.attributes.missing > 1 | select span.span_id",
    "from spans() | where span.attributes.cached > 0 | select span.span_id",
    "from spans() | where span.attributes.gen_ai.usage.input_tokens > 500.0 | select span.span_id",
    "from spans() | where span.attributes.gen_ai.usage.input_tokens <= 512.5 | select span.span_id",
    "from spans() | where span.attributes.gen_ai.request.model >= \"d\" | select span.span_id",
    "from spans() | where 300 <= span.attributes.http.status_code | select span.span_id",
    // Time comparisons at their boundaries.
    "from spans() | where span.start_time <= ago(45m) | select span.span_id",
    "from spans() | where span.end_time > ago(45m) | select span.span_id",
    // Case-insensitive matching.
    "from spans() | where lower(span.attributes.label) = \"alpha-1\" | select span.span_id",
    "from spans() | where lower(span.name) = \"op.1\" | select span.span_id",
    "from spans() | where lower(span.service) = \"svc-2\" | select span.span_id",
    "from spans() | where lower(span.attributes.gen_ai.request.model) = \"gpt-4o\" | select span.span_id",
    "from spans() | where contains(lower(span.attributes.label), \"pha-2\") | select span.span_id",
    "from spans() | where starts_with(lower(span.attributes.label), \"alpha-0\") | select span.span_id",
    "from spans() | where lower(span.attributes.label) != \"alpha-0\" | select span.span_id",
    "from spans() | where lower(span.attributes.label) in (\"alpha-0\", \"alpha-2\") | select span.span_id",
    "from spans() | where lower(span.name) not in (\"op.0\") | select span.span_id",
    "from spans() | where span.attributes.label matches \"(?i)^ALPHA-1\" | select span.span_id",
    // Regexes: alternation, classes, flags.
    "from spans() | where span.name matches \"^op[.](1|3)$\" | select span.span_id",
    "from spans() | where span.name matches \"(?i)^OP[.][0-2]\" | select span.span_id",
    "from spans() | where span.service matches \"svc-[^0]\" | select span.span_id",
    "from spans() | where span.attributes.tier matches \"^t(2|3)$|^t0\" | select span.span_id",
    "from spans() | where regex_match(span.attributes.gen_ai.request.model, \"(?i)GPT-[0-9]\") | select span.span_id",
    "from spans() | where span.attributes.gen_ai.response.model matches \"claude|2024\" | select span.span_id",
    "from spans() | where span.name matches \"[0-9]$\" | select span.span_id",
    "from spans() | where span.project matches \"^(check|supp)\" | select span.span_id",
    // Arrays read as their rendering.
    "from spans() | where span.attributes.tags = \"[t1, b]\" | select span.span_id",
    "from spans() | where contains(span.attributes.tags, \"t2\") | select span.span_id",
    "from spans() | where span.attributes.tags matches \"^.t3,\" | select span.span_id",
    "from spans() | where span.attributes.tags != \"[t0, b]\" | select span.span_id",
    "from spans() | where span.attributes.tags < \"[t2\" | select span.span_id",
];

/// Queries that legitimately return no rows.
const EMPTY_OK: &[&str] = &[
    "from spans() | where span.status = \"error\"",
    "from spans() | where span.trace_id = \"NOT-A-TRACE-ID\"",
    "from spans() | where span.name = \"op.1\" and span.name = \"op.2\"",
    "from spans() | where span.kind = \"SERVER\"",
    "from spans() | where contains(span.name, \"zzz\")",
    "from spans() | where span.attributes.nope = 1",
    "from spans() | where span.attributes.tier = 2",
    "from spans() | where span.name matches \"(\"",
    "from spans() | where span.kind = \"producer\" or starts_with(span.name, \"x\")",
    "from spans() | where span.attributes.http.status_code > 1000",
    "from spans() | where span.attributes.tier = \"t9\"",
    "from spans() | where lower(span.name) = \"OP.1\"",
    "from spans() | where span.name matches \"^(x|y)[0-9]\"",
    "from spans() | where span.name != \"op.1\" and span.name = \"op.1\"",
    "from spans() | where not (span.attributes.missing != 1)",
];

fn expand(q: &str, store: &Store) -> String {
    let trace = |seg: usize, span: usize| store.segments[seg].spans[span].trace_id().to_string();
    q.replace("{t1}", &trace(0, 5))
        .replace("{t2}", &trace(4, 3))
        .replace("{t3}", &trace(3, 1))
}

async fn assert_same(with: &QueryExecutor, without: &QueryExecutor, q: &str, allow_empty: bool) {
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
    if !allow_empty {
        assert!(!na.is_empty(), "query returned no rows (weak check): {}", q);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pushdown_matches_full_decode() {
    let store = store().await;
    for include_archive in [false, true] {
        let ctx = |pushdown: bool| {
            Arc::new(
                ExecutionContext::new(store.storage.clone())
                    .with_scan_pushdown(pushdown)
                    .with_include_archive(include_archive),
            )
        };
        let with = QueryExecutor::new(ctx(true));
        let without = QueryExecutor::new(ctx(false));
        for q in QUERIES {
            assert_same(&with, &without, q, false).await;
        }
        for q in PUSHED_QUERIES {
            let q = expand(q, &store);
            assert_same(&with, &without, &q, false).await;
        }
        for q in EMPTY_OK {
            assert_same(&with, &without, q, true).await;
        }
    }
}

#[test]
fn every_pushed_query_shows_its_predicate_in_explain() {
    for q in PUSHED_QUERIES.iter().chain(EMPTY_OK) {
        let q = q
            .replace("{t1}", &"a".repeat(32))
            .replace("{t2}", &"b".repeat(32))
            .replace("{t3}", &"c".repeat(32));
        let plan = lmql_query::plan::Planner::plan(&lmql_query::parser::Parser::parse(&q).unwrap());
        let explain = plan.explain();
        let pushed = explain
            .split("pushdown=[")
            .nth(1)
            .map(|rest| rest.split(']').next().unwrap_or(""))
            .unwrap_or("");
        let rows = pushed
            .split(", ")
            .filter(|p| !p.is_empty() && *p != "columns=core" && !p.starts_with("project="))
            .count();
        assert!(rows > 0, "no row predicate pushed for {}:\n{}", q, explain);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trace_index_selects_segments() {
    let store = store().await;
    // Index only the first two (v2) segments: the others are not covered
    // and must still be read.
    let index = Arc::new(lmql_index::TraceIndex::new());
    for seg in &store.segments[..2] {
        let id = seg.metadata.id.to_string();
        let entries = seg
            .spans
            .iter()
            .map(|s| (s.trace_id(), lmql_index::TraceLocation::new(&id, 0)))
            .collect();
        index.insert_segment(&id, entries).unwrap();
    }
    let indexed = QueryExecutor::new(Arc::new(
        ExecutionContext::new(store.storage.clone()).with_trace_index(index.clone()),
    ));
    let plain = QueryExecutor::new(Arc::new(
        ExecutionContext::new(store.storage.clone()).with_scan_pushdown(false),
    ));
    let t1 = store.segments[0].spans[5].trace_id().to_string();
    let t2 = store.segments[4].spans[3].trace_id().to_string();
    for q in [
        format!("from spans() | where span.trace_id = \"{}\"", t1),
        format!(
            "from spans() | where span.trace_id in (\"{}\", \"{}\")",
            t1, t2
        ),
    ] {
        assert_same(&indexed, &plain, &q, false).await;
    }
    // A covered segment without the trace is not opened: 4 hot segments,
    // segment 1 is covered and has no t1, so 3 are scanned.
    let q = format!("from spans() | where span.trace_id = \"{}\"", t1);
    let result = indexed.execute(&q).await.unwrap();
    assert_eq!(result.stats.segments_scanned, 3, "{:?}", result.stats);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manifest_stats_prune_segments() {
    let store = store().await;
    let exec = QueryExecutor::new(Arc::new(ExecutionContext::new(store.storage.clone())));
    // No segment has this span name: every file is skipped before opening.
    let result = exec
        .execute("from spans() | where span.name = \"nope\"")
        .await
        .unwrap();
    assert!(result.rows.is_empty());
    assert_eq!(result.stats.segments_scanned, 0, "{:?}", result.stats);
    // Only the "support" segments have spans starting in the window 30-110
    // minutes ago besides the first checkout segment; the 200-240 minute v1
    // segment and the 400+ minute one are pruned by their time bounds.
    let result = exec
        .execute("from spans() | where span.start_time > ago(150m) and span.start_time < ago(20m)")
        .await
        .unwrap();
    assert!(!result.rows.is_empty());
    assert_eq!(result.stats.segments_scanned, 2, "{:?}", result.stats);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manifest_stats_prune_kind_string_attribute_and_or_predicates() {
    let store = store().await;
    let exec = QueryExecutor::new(Arc::new(ExecutionContext::new(store.storage.clone())));
    for q in [
        "from spans() | where span.kind = \"producer\"",
        "from spans() | where starts_with(span.name, \"zz\")",
        "from spans() | where span.name matches \"^x\"",
        "from spans() | where span.attributes.nope = 1",
        "from spans() | where span.kind = \"consumer\" or contains(span.service, \"nope\")",
    ] {
        let result = exec.execute(q).await.unwrap();
        assert!(result.rows.is_empty(), "{}", q);
        assert_eq!(
            result.stats.segments_scanned, 0,
            "{}: {:?}",
            q, result.stats
        );
    }
    // Only the support segments match the project pattern (1 v2 hot, 1
    // legacy-binary hot).
    let result = exec
        .execute("from spans() | where starts_with(span.project, \"supp\")")
        .await
        .unwrap();
    assert!(!result.rows.is_empty());
    assert_eq!(result.stats.segments_scanned, 2, "{:?}", result.stats);
}

/// Attribute value statistics skip segments on a value, not just on the
/// key's presence.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manifest_value_stats_prune_segments() {
    let store = store().await;
    let exec = QueryExecutor::new(Arc::new(ExecutionContext::new(store.storage.clone())));
    for q in [
        "from spans() | where span.attributes.tier = \"t9\"",
        "from spans() | where span.attributes.http.status_code = 999",
        "from spans() | where span.attributes.http.status_code > 1000",
        "from spans() | where span.attributes.temperature < -1",
        "from spans() | where starts_with(span.attributes.tier, \"x\")",
        "from spans() | where span.attributes.tier in (\"t7\", \"t8\")",
        "from spans() | where span.attributes.cached = 3",
        "from spans() | where span.attributes.label < \"A\"",
    ] {
        let result = exec.execute(q).await.unwrap();
        assert!(result.rows.is_empty(), "{}", q);
        assert_eq!(
            result.stats.segments_scanned, 0,
            "{}: {:?}",
            q, result.stats
        );
    }
    // A value present in every segment opens every hot segment.
    let result = exec
        .execute("from spans() | where span.attributes.tier = \"t1\"")
        .await
        .unwrap();
    assert!(!result.rows.is_empty());
    assert_eq!(result.stats.segments_scanned, 4, "{:?}", result.stats);
}

#[test]
fn negations_and_ranges_show_in_explain() {
    let explain = |q: &str| {
        lmql_query::plan::Planner::plan(&lmql_query::parser::Parser::parse(q).unwrap()).explain()
    };
    let e = explain("from spans() | where span.name != \"a\"");
    assert!(e.contains("not(name in (a))"), "{}", e);
    let e = explain("from spans() | where span.attributes.x not in (1, 2)");
    assert!(e.contains("not(attributes.x=1)"), "{}", e);
    let e = explain("from spans() | where span.attributes.x >= 2.5");
    assert!(e.contains("attributes.x>=2.5"), "{}", e);
    let e = explain("from spans() | where lower(span.name) = \"a\"");
    assert!(e.contains("lower"), "{}", e);
    // A predicate that may be null under `not` is not pushed.
    let e = explain("from spans() | where not span.attributes.flag");
    assert!(!e.contains("not("), "{}", e);
}

#[test]
fn or_pushdown_needs_every_alternative() {
    let explain = |q: &str| {
        lmql_query::plan::Planner::plan(&lmql_query::parser::Parser::parse(q).unwrap()).explain()
    };
    let e = explain("from spans() | where span.name = \"a\" or span.kind = \"server\"");
    assert!(e.contains("any{(name in (a)) or (kind in (2))}"), "{}", e);
    // One alternative cannot be pushed: nothing is.
    let e = explain("from spans() | where span.name = \"a\" or span.parent_id = \"x\"");
    assert!(!e.contains("any{"), "{}", e);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pushdown_is_planned_and_reduces_rows() {
    let q = "from spans() | where span.name = \"op.2\" and span.start_time > ago(1h) | select span.name";
    let query = lmql_query::parser::Parser::parse(q).unwrap();
    let plan = lmql_query::plan::Planner::plan(&query);
    let explain = plan.explain();
    assert!(explain.contains("name in (op.2)"), "{}", explain);
    assert!(explain.contains("start_time>="), "{}", explain);
    assert!(explain.contains("columns=core"), "{}", explain);

    // Queries that read attributes must not use the core projection.
    let q2 = "from spans() | select span.attributes.http.status_code";
    let plan2 = lmql_query::plan::Planner::plan(&lmql_query::parser::Parser::parse(q2).unwrap());
    assert!(!plan2.explain().contains("columns=core"));

    let storage = store().await.storage;
    let exec = QueryExecutor::new(Arc::new(ExecutionContext::new(storage)));
    let result = exec.execute(q).await.unwrap();
    assert!(!result.rows.is_empty());
    assert!(result.rows.iter().all(
        |r| matches!(r.get("span.name"), Some(lmql_query::exec::Value::String(s)) if s == "op.2")
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_segments_excluded_by_default() {
    let storage = store().await.storage;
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
    let support = "from spans(project = \"support\") | summarize count(*)";
    assert_eq!(count(&hot.execute(support).await.unwrap().rows), 110);
}

/// Trace-id lookups through the trace index stay correct after the segments
/// they point at are compacted or migrated.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trace_index_lookups_after_compaction_and_migration() {
    use lmql_index::IndexSet;
    use lmql_storage::SegmentLifecycleHook;

    let store = store().await;
    let manifest = Arc::new(ManifestManager::new(store.storage.clone()).await.unwrap());
    let index = Arc::new(lmql_index::TraceIndex::new());
    let indexes = IndexSet {
        trace: Some(index.clone()),
        ..Default::default()
    };
    for seg in &store.segments {
        indexes.segment_written(seg).unwrap();
    }

    let indexed = QueryExecutor::new(Arc::new(
        ExecutionContext::new(store.storage.clone())
            .with_trace_index(index.clone())
            .with_include_archive(true),
    ));
    let plain = QueryExecutor::new(Arc::new(
        ExecutionContext::new(store.storage.clone())
            .with_scan_pushdown(false)
            .with_include_archive(true),
    ));
    let queries: Vec<String> = store
        .segments
        .iter()
        .map(|seg| {
            format!(
                "from spans() | where span.trace_id = \"{}\" | select span.span_id, span.name",
                seg.spans[1].trace_id()
            )
        })
        .collect();
    let check = || async {
        for q in &queries {
            assert_same(&indexed, &plain, q, false).await;
        }
    };
    check().await;

    // Migrate the v1 segment, then compact the two hot v2 segments of
    // different projects plus the migrated one.
    let report = lmql_storage::lifecycle::migrate_legacy_segments(
        store.storage.clone(),
        &manifest,
        false,
        &indexes,
    )
    .await
    .unwrap();
    assert_eq!(report.migrated.len(), 1);
    check().await;

    let hot: Vec<SegmentEntry> = manifest
        .current()
        .await
        .segments()
        .iter()
        .filter(|e| e.tier == StorageTier::Hot)
        .cloned()
        .collect();
    let compactor = lmql_storage::Compactor::new(store.storage.clone(), manifest.clone())
        .with_hook(Arc::new(indexes.clone()));
    compactor
        .compact(lmql_storage::CompactionTask {
            source_segments: hot,
            time_bucket: None,
            estimated_size: 0,
        })
        .await
        .unwrap();
    check().await;

    // Every live segment is covered, so a lookup opens only the segment
    // that holds the trace.
    let live = manifest.current().await;
    for e in live.segments() {
        assert!(index.is_segment_indexed(&e.id.to_string()));
    }
    let result = indexed.execute(&queries[0]).await.unwrap();
    assert_eq!(result.stats.segments_scanned, 1, "{:?}", result.stats);
}
