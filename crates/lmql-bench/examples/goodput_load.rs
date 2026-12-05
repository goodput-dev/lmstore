//! Load test shaped like Goodput's workload (goodput.dev): two lmql servers
//! in distributed mode sharing one S3 bucket (MinIO) and one Redis, with
//!
//! - sustained ingest of LLM traces across many projects (tenants of very
//!   different sizes), alternating between the two servers;
//! - point lookups by trace id over HTTP during ingest, on either server,
//!   checked for completeness;
//! - per-tenant `delete-project` (admin API) during ingest;
//! - scheduled maintenance on both servers (compaction, retention with a
//!   30-day delete policy, blob GC, trace-index backfill), coordinated by
//!   the maintenance lease;
//! - inline media large enough to be offloaded to blobs.
//!
//! At the end every surviving project's span count is reconciled on both
//! servers, deleted and expired projects must be empty, and the blobs of
//! sampled media spans must exist.
//!
//! ```text
//! LMQL_LOAD_S3_ENDPOINT=http://127.0.0.1:9000 LMQL_LOAD_BUCKET=<empty bucket> \
//! LMQL_LOAD_S3_ACCESS_KEY=... LMQL_LOAD_S3_SECRET_KEY=... \
//! LMQL_LOAD_REDIS=redis://127.0.0.1:6379 LMQL_LOAD_SECONDS=120 \
//!   cargo run --release -p lmql-bench --example goodput_load
//! ```

use chrono::Utc;
use lmql_core::config::StorageBackend;
use lmql_core::{AttributeValue, Config, Span, SpanId, SpanKind, TraceId};
use lmql_server::state::{PipelineMode, ServerState};
use rand::{Rng, SeedableRng};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

fn env(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

fn env_num(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// A recorded trace: what a lookup must return.
#[derive(Clone)]
struct TraceRecord {
    trace_id: String,
    project: String,
    spans: usize,
    media: bool,
    ingested_at: Instant,
}

#[derive(Default)]
struct Shared {
    traces: Mutex<Vec<TraceRecord>>,
    /// Spans accepted per project.
    per_project: Mutex<HashMap<String, u64>>,
    /// Projects being or already deleted (no more ingest, no lookups).
    deleted: Mutex<Vec<String>>,
    /// Ingest calls in progress per project (a deletion waits for them: a
    /// batch accepted after the deletion legitimately recreates the project).
    in_flight: Mutex<HashMap<String, usize>>,
    ingest_latency_us: Mutex<Vec<u64>>,
    lookup_latency_us: Mutex<Vec<u64>>,
    spans_ingested: AtomicU64,
    ingest_errors: AtomicU64,
    lookups: AtomicU64,
    lookups_retried_ok: AtomicU64,
    lookup_failures: Mutex<Vec<String>>,
    lookup_errors: AtomicU64,
}

fn percentile(values: &mut [u64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_unstable();
    let idx = ((values.len() as f64 - 1.0) * p).round() as usize;
    values[idx] as f64 / 1000.0
}

/// Projects: a few large tenants and a long tail of small ones.
fn project_weights(n: usize) -> Vec<(String, f64)> {
    (0..n)
        .map(|i| (format!("tenant-{:03}", i), 1.0 / (1.0 + i as f64).powf(0.8)))
        .collect()
}

fn pick_project(rng: &mut impl Rng, weights: &[(String, f64)], total: f64) -> String {
    let mut x = rng.gen::<f64>() * total;
    for (p, w) in weights {
        if x < *w {
            return p.clone();
        }
        x -= w;
    }
    weights.last().unwrap().0.clone()
}

/// One LLM trace: an agent root span, LLM calls and tool calls.
fn llm_trace(
    rng: &mut impl Rng,
    project: &str,
    at: chrono::DateTime<Utc>,
    media: bool,
) -> (TraceId, Vec<Span>) {
    let trace_id = TraceId::new();
    let root_id = SpanId::new();
    let models = [
        "gpt-4o",
        "claude-sonnet-4",
        "gemini-2.5-pro",
        "llama-3.3-70b",
    ];
    let model = models[rng.gen_range(0..models.len())];
    let children = rng.gen_range(1..=4);
    let total_ms = rng.gen_range(200..8000);
    let mut spans = vec![Span::new("agent.run", project)
        .with_context(trace_id, root_id)
        .with_kind(SpanKind::Server)
        .with_start_time(at)
        .with_end_time(at + chrono::Duration::milliseconds(total_ms))
        .with_attribute("gen_ai.operation.name", "invoke_agent")
        .with_attribute("session.id", format!("s-{}", rng.gen_range(0..5000)))
        .with_attribute("user.id", format!("u-{}", rng.gen_range(0..20000)))];
    for c in 0..children {
        let start = at + chrono::Duration::milliseconds(c * total_ms / (children + 1));
        let is_tool = c % 2 == 1;
        let mut span = Span::new(if is_tool { "tool.call" } else { "llm.chat" }, project)
            .with_context(trace_id, SpanId::new())
            .with_parent(root_id)
            .with_kind(SpanKind::Client)
            .with_start_time(start)
            .with_end_time(start + chrono::Duration::milliseconds(rng.gen_range(50..3000)));
        if is_tool {
            span = span.with_attribute("tool.name", format!("tool-{}", rng.gen_range(0..30)));
        } else {
            span = span
                .with_attribute("gen_ai.request.model", model)
                .with_attribute("gen_ai.response.model", format!("{}-2025", model))
                .with_attribute("gen_ai.usage.input_tokens", rng.gen_range(50..20000) as i64)
                .with_attribute("gen_ai.usage.output_tokens", rng.gen_range(10..4000) as i64)
                .with_attribute(
                    "gen_ai.request.temperature",
                    rng.gen_range(0..10) as f64 / 10.0,
                )
                .with_attribute(
                    "gen_ai.prompt",
                    "You are a helpful assistant. ".repeat(rng.gen_range(1..20)),
                );
        }
        if media && c == 0 {
            // ~96 KB of image data: above the 64 KiB inline threshold.
            let bytes: Vec<u8> = (0..72_000).map(|_| rng.gen()).collect();
            let data = base64_encode(&bytes);
            span = span.with_attribute(
                "lmql.media",
                AttributeValue::String(
                    serde_json::json!([{
                        "direction": "input",
                        "modality": "image",
                        "mime": "image/png",
                        "data_base64": data,
                    }])
                    .to_string(),
                ),
            );
        }
        spans.push(span);
    }
    if rng.gen_ratio(1, 20) {
        spans[0] = spans[0]
            .clone()
            .with_attribute("error.type", "rate_limited");
        spans[0].status = lmql_core::SpanStatus::Error {
            message: "rate limited".into(),
        };
    }
    (trace_id, spans)
}

fn base64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

struct Node {
    name: String,
    url: String,
    state: Arc<RwLock<ServerState>>,
    pipeline: Arc<RwLock<lmql_ingest::DistributedIngestPipeline>>,
    _dir: tempfile::TempDir,
}

async fn start_node(name: &str, base: &Config, policy: &std::path::Path) -> Node {
    let dir = tempfile::TempDir::new().unwrap();
    let mut config = base.clone();
    config.storage.data_dir = dir.path().to_path_buf();
    config.distributed.node_id = Some(name.to_string());
    config.maintenance.retention_policy = Some(policy.to_path_buf());
    let state = ServerState::new(config.clone()).await.unwrap();
    let pipeline = match &state.pipeline {
        PipelineMode::Distributed(p) => p.clone(),
        _ => panic!("distributed mode expected"),
    };
    let maintenance = state.maintenance.clone();
    let state = Arc::new(RwLock::new(state));
    maintenance.spawn_schedule();
    let app = lmql_server::api::router_with_config(
        state.clone(),
        lmql_server::middleware::RateLimitConfig {
            enabled: false,
            ..Default::default()
        },
        config.auth.clone(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Node {
        name: name.to_string(),
        url,
        state,
        pipeline,
        _dir: dir,
    }
}

async fn query(
    client: &reqwest::Client,
    url: &str,
    q: &str,
) -> Result<Vec<serde_json::Value>, String> {
    query_within(client, url, q, 60_000).await
}

async fn query_within(
    client: &reqwest::Client,
    url: &str,
    q: &str,
    timeout_ms: u64,
) -> Result<Vec<serde_json::Value>, String> {
    let resp = client
        .post(format!("{}/query", url))
        .json(&serde_json::json!({ "query": q, "timeout_ms": timeout_ms }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    let body: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("{}: {}", status, body));
    }
    Ok(body["rows"].as_array().cloned().unwrap_or_default())
}

/// Spans per project on one server.
async fn counts(client: &reqwest::Client, url: &str) -> Result<HashMap<String, u64>, String> {
    // A full scan of every segment: allowed longer than a lookup, and still
    // shorter than the replaced-segment grace period below.
    let rows = query_within(
        client,
        url,
        "from spans() | summarize n = count(*) by span.project",
        110_000,
    )
    .await?;
    let mut out = HashMap::new();
    for row in rows {
        let project = row
            .get("span.project")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let n = row.get("n").and_then(|v| v.as_u64()).unwrap_or(0);
        out.insert(project, n);
    }
    Ok(out)
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let endpoint = env("LMQL_LOAD_S3_ENDPOINT", "http://127.0.0.1:9000");
    let bucket = env("LMQL_LOAD_BUCKET", "lmql-load");
    let access = env("LMQL_LOAD_S3_ACCESS_KEY", "minioadmin");
    let secret = env("LMQL_LOAD_S3_SECRET_KEY", "minioadmin");
    let redis = env("LMQL_LOAD_REDIS", "redis://127.0.0.1:6379");
    let seconds = env_num("LMQL_LOAD_SECONDS", 120);
    let n_projects = env_num("LMQL_LOAD_PROJECTS", 200) as usize;
    let ingest_workers = env_num("LMQL_LOAD_INGEST_WORKERS", 8) as usize;
    let traces_per_batch = env_num("LMQL_LOAD_TRACES_PER_BATCH", 100) as usize;
    let lookup_workers = env_num("LMQL_LOAD_LOOKUP_WORKERS", 4) as usize;
    let run = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();

    let storage: Arc<dyn lmql_storage::ObjectStorage> =
        Arc::new(lmql_storage::S3Backend::minio(&endpoint, &bucket, &access, &secret).unwrap());
    let existing = storage.list("").await.expect("bucket reachable");
    assert!(
        existing.is_empty(),
        "bucket {} must be empty ({} objects)",
        bucket,
        existing.len()
    );

    let mut base = Config::default();
    base.storage.backend = StorageBackend::S3 {
        bucket: bucket.clone(),
        region: "us-east-1".into(),
        endpoint: Some(endpoint.clone()),
        access_key_id: Some(access.clone()),
        secret_access_key: Some(secret.clone()),
    };
    // Authentication on, as in production: one API key, sent on every request.
    let api_key = format!("load-{}", run);
    base.auth.enabled = true;
    base.auth.api_keys = vec![api_key.clone()];
    base.distributed.enabled = true;
    base.distributed.redis_url = redis.clone();
    base.distributed.wal_prefix = format!("wal-{}", run);
    base.distributed.wal_flush_interval = Duration::from_secs(1);
    base.distributed.compaction_enabled = true;
    base.distributed.compaction_interval = Duration::from_secs(5);
    base.maintenance.enabled = true;
    base.maintenance.interval = Duration::from_secs(10);
    base.maintenance.lease_ttl = Duration::from_secs(30);
    // A requested operation (delete-project) waits for a running cycle.
    base.maintenance.lease_wait = Duration::from_secs(120);
    base.maintenance.blob_gc = true;
    base.maintenance.blob_gc_grace_hours = 1;
    base.maintenance.trace_backfill_batch = 50;
    // Merge segments once they are 20 s old (default: 1 h), so compaction
    // and its replaced-file grace period run during the test.
    base.compaction.age_threshold = Duration::from_secs(20);
    // Replaced files outlive the longest query (110 s count queries) and
    // are deleted within the run.
    base.maintenance.replaced_segment_grace = Duration::from_secs(120);
    base.compaction.enabled = true;
    base.compaction.age_threshold = Duration::from_secs(20);
    base.compaction.min_segments_to_merge = 4;

    // Retention: delete data older than 30 days. "archive-*" projects get
    // spans from 40 days ago, so their segments expire during the run.
    let policy_dir = tempfile::TempDir::new().unwrap();
    let policy = policy_dir.path().join("retention.json");
    std::fs::write(
        &policy,
        serde_json::json!({
            "default": { "delete_after_days": 30 },
            "blob_gc_grace_hours": 1
        })
        .to_string(),
    )
    .unwrap();

    let nodes = Arc::new(vec![
        start_node("node-a", &base, &policy).await,
        start_node("node-b", &base, &policy).await,
    ]);
    let client = {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("X-API-Key", api_key.parse().unwrap());
        reqwest::Client::builder()
            .default_headers(headers)
            .build()
            .unwrap()
    };
    println!(
        "goodput_load run {}: {} s, {} projects, {} ingest workers x {} traces/batch, {} lookup workers, servers {} and {}",
        run, seconds, n_projects, ingest_workers, traces_per_batch, lookup_workers, nodes[0].url, nodes[1].url
    );

    let shared = Arc::new(Shared::default());
    let stop = Arc::new(AtomicBool::new(false));
    let weights = Arc::new(project_weights(n_projects));
    let total_weight: f64 = weights.iter().map(|(_, w)| w).sum();
    let start = Instant::now();

    // Ingest workers.
    let mut handles = Vec::new();
    for w in 0..ingest_workers {
        let (shared, stop, nodes, weights) =
            (shared.clone(), stop.clone(), nodes.clone(), weights.clone());
        handles.push(tokio::spawn(async move {
            let mut rng = rand::rngs::StdRng::seed_from_u64(w as u64);
            let mut i = 0usize;
            while !stop.load(Ordering::Relaxed) {
                let node = &nodes[(w + i) % 2];
                i += 1;
                let deleted = shared.deleted.lock().unwrap().clone();
                // Expired tenants ingest only in the first 20 s.
                let old = start.elapsed() < Duration::from_secs(20) && rng.gen_ratio(1, 10);
                let mut spans = Vec::new();
                let mut records = Vec::new();
                for _ in 0..traces_per_batch {
                    let (project, at) = if old {
                        (
                            format!("archive-{}", rng.gen_range(0..5)),
                            Utc::now() - chrono::Duration::days(40),
                        )
                    } else {
                        let p = pick_project(&mut rng, &weights, total_weight);
                        if deleted.contains(&p) {
                            continue;
                        }
                        (
                            p,
                            Utc::now() - chrono::Duration::seconds(rng.gen_range(0..30)),
                        )
                    };
                    let media = rng.gen_ratio(1, 400);
                    let (trace_id, trace_spans) = llm_trace(&mut rng, &project, at, media);
                    records.push((trace_id.to_string(), project, trace_spans.len(), media));
                    spans.extend(trace_spans);
                }
                let n = spans.len() as u64;
                let batch_projects: std::collections::BTreeSet<String> =
                    records.iter().map(|r| r.1.clone()).collect();
                {
                    // Registered under the same lock the deleter checks, so
                    // a project is either skipped above or waited for.
                    let deleted = shared.deleted.lock().unwrap();
                    if batch_projects.iter().any(|p| deleted.contains(p)) {
                        continue;
                    }
                    let mut in_flight = shared.in_flight.lock().unwrap();
                    for p in &batch_projects {
                        *in_flight.entry(p.clone()).or_default() += 1;
                    }
                }
                let t = Instant::now();
                let result = node.pipeline.write().await.ingest(spans).await;
                let elapsed = t.elapsed();
                {
                    let mut in_flight = shared.in_flight.lock().unwrap();
                    for p in &batch_projects {
                        *in_flight.entry(p.clone()).or_default() -= 1;
                    }
                }
                match result {
                    Ok(r) if r.hot_span_count as u64 == n => {
                        shared.spans_ingested.fetch_add(n, Ordering::Relaxed);
                        shared
                            .ingest_latency_us
                            .lock()
                            .unwrap()
                            .push(elapsed.as_micros() as u64);
                        let now = Instant::now();
                        let mut per_project = shared.per_project.lock().unwrap();
                        let mut traces = shared.traces.lock().unwrap();
                        for (trace_id, project, spans, media) in records {
                            *per_project.entry(project.clone()).or_default() += spans as u64;
                            traces.push(TraceRecord {
                                trace_id,
                                project,
                                spans,
                                media,
                                ingested_at: now,
                            });
                        }
                    }
                    Ok(r) => {
                        eprintln!("ingest accepted {} of {} spans", r.hot_span_count, n);
                        shared.ingest_errors.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(e) => {
                        eprintln!("ingest error on {}: {}", node.name, e);
                        shared.ingest_errors.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }));
    }

    // Lookup workers: traces ingested at least 3 s ago (one WAL flush on
    // the other node plus margin), on a random server.
    for w in 0..lookup_workers {
        let (shared, stop, nodes, client) =
            (shared.clone(), stop.clone(), nodes.clone(), client.clone());
        handles.push(tokio::spawn(async move {
            let mut rng = rand::rngs::StdRng::seed_from_u64(1000 + w as u64);
            while !stop.load(Ordering::Relaxed) {
                let record = {
                    let traces = shared.traces.lock().unwrap();
                    let deleted = shared.deleted.lock().unwrap();
                    let ready = traces
                        .partition_point(|t| t.ingested_at.elapsed() >= Duration::from_secs(3));
                    if ready == 0 {
                        None
                    } else {
                        let r = traces[rng.gen_range(0..ready)].clone();
                        (!deleted.contains(&r.project) && !r.project.starts_with("archive-"))
                            .then_some(r)
                    }
                };
                let Some(record) = record else {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                };
                let node = &nodes[rng.gen_range(0..2)];
                let q = format!(
                    "from spans() | where span.trace_id = \"{}\"",
                    record.trace_id
                );
                let mut attempt = 0;
                loop {
                    let t = Instant::now();
                    let result = query(&client, &node.url, &q).await;
                    let elapsed = t.elapsed();
                    if attempt == 0 {
                        shared.lookups.fetch_add(1, Ordering::Relaxed);
                        shared
                            .lookup_latency_us
                            .lock()
                            .unwrap()
                            .push(elapsed.as_micros() as u64);
                    }
                    match result {
                        Ok(rows) if rows.len() == record.spans => {
                            if attempt > 0 {
                                shared.lookups_retried_ok.fetch_add(1, Ordering::Relaxed);
                            }
                            break;
                        }
                        Ok(rows) if attempt < 2 => {
                            let _ = rows;
                            attempt += 1;
                            tokio::time::sleep(Duration::from_secs(2)).await;
                        }
                        Ok(rows) => {
                            shared.lookup_failures.lock().unwrap().push(format!(
                                "{} on {}: {} rows, expected {}",
                                record.trace_id,
                                node.name,
                                rows.len(),
                                record.spans
                            ));
                            break;
                        }
                        Err(e) => {
                            eprintln!("lookup error on {}: {}", node.name, e);
                            shared.lookup_errors.fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                    }
                }
            }
        }));
    }

    // Tenant deletions during ingest: three mid-size tenants at 40%.
    let delete_targets: Vec<String> = [5usize, 17, 42]
        .iter()
        .filter(|i| **i < n_projects)
        .map(|i| format!("tenant-{:03}", i))
        .collect();
    let mut delete_results = Vec::new();
    tokio::time::sleep(Duration::from_secs(seconds * 2 / 5)).await;
    for (i, project) in delete_targets.iter().enumerate() {
        {
            let mut deleted = shared.deleted.lock().unwrap();
            deleted.push(project.clone());
        }
        // Spans accepted before the deletion must go with it; wait until no
        // ingest call that may contain the project is still running.
        while shared
            .in_flight
            .lock()
            .unwrap()
            .get(project)
            .is_some_and(|n| *n > 0)
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let node = &nodes[i % 2];
        // A request waits up to `lease_wait` for a running maintenance
        // cycle; on 409 (still busy) an operator retries.
        let t = Instant::now();
        let mut attempts = 0;
        let outcome = loop {
            attempts += 1;
            let resp = client
                .post(format!("{}/admin/storage/maintenance", node.url))
                .json(&serde_json::json!({ "op": "delete-project", "project": project }))
                .send()
                .await;
            match resp {
                Ok(r) if r.status() == reqwest::StatusCode::CONFLICT && attempts < 120 => {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                Ok(r) => {
                    break format!(
                        "{} {}",
                        r.status(),
                        r.text()
                            .await
                            .unwrap_or_default()
                            .chars()
                            .take(160)
                            .collect::<String>()
                    )
                }
                Err(e) => break format!("error {}", e),
            }
        };
        let elapsed = t.elapsed();
        println!(
            "delete-project {} on {}: {:.2} s ({} attempt(s) while maintenance held the lease), {}",
            project,
            node.name,
            elapsed.as_secs_f64(),
            attempts,
            outcome
        );
        delete_results.push((project.clone(), elapsed));
    }

    let remaining = Duration::from_secs(seconds).saturating_sub(start.elapsed());
    tokio::time::sleep(remaining).await;
    stop.store(true, Ordering::Relaxed);
    let ingest_elapsed = start.elapsed();
    for h in handles {
        let _ = h.await;
    }

    // Drain: flush both WALs, then wait for compaction into segments and
    // for counts to settle.
    for node in nodes.iter() {
        node.pipeline.read().await.flush().await.unwrap();
    }
    let expected: HashMap<String, u64> = shared.per_project.lock().unwrap().clone();
    let deleted = shared.deleted.lock().unwrap().clone();
    let total_spans = shared.spans_ingested.load(Ordering::Relaxed);
    println!(
        "\ningest: {} spans in {:.1} s = {:.0} spans/s ({} batch errors)",
        total_spans,
        ingest_elapsed.as_secs_f64(),
        total_spans as f64 / ingest_elapsed.as_secs_f64(),
        shared.ingest_errors.load(Ordering::Relaxed)
    );
    {
        let mut l = shared.ingest_latency_us.lock().unwrap();
        println!(
            "ingest batch latency (~{} spans/batch): p50 {:.1} ms, p99 {:.1} ms, n={}",
            total_spans / l.len().max(1) as u64,
            percentile(&mut l, 0.5),
            percentile(&mut l, 0.99),
            l.len()
        );
        let mut l = shared.lookup_latency_us.lock().unwrap();
        println!(
            "trace-id lookups during ingest: {} ({:.0}/s), p50 {:.1} ms, p99 {:.1} ms; complete after a retry: {}; errors: {}",
            shared.lookups.load(Ordering::Relaxed),
            shared.lookups.load(Ordering::Relaxed) as f64 / ingest_elapsed.as_secs_f64(),
            percentile(&mut l, 0.5),
            percentile(&mut l, 0.99),
            shared.lookups_retried_ok.load(Ordering::Relaxed),
            shared.lookup_errors.load(Ordering::Relaxed)
        );
    }

    let settle_start = Instant::now();
    let mut last = None;
    let mut settled = false;
    while settle_start.elapsed() < Duration::from_secs(240) {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let mut ok = true;
        let mut snapshot = Vec::new();
        for node in nodes.iter() {
            let t = Instant::now();
            let result = counts(&client, &node.url).await;
            println!(
                "full count by project on {}: {:.1} s",
                node.name,
                t.elapsed().as_secs_f64()
            );
            match result {
                Ok(c) => {
                    let matches = expected.iter().all(|(p, n)| {
                        let got = c.get(p).copied().unwrap_or(0);
                        if deleted.contains(p) || p.starts_with("archive-") {
                            true
                        } else {
                            got == *n
                        }
                    }) && c.keys().all(|p| expected.contains_key(p));
                    ok &= matches;
                    snapshot.push(c);
                }
                Err(e) => {
                    ok = false;
                    eprintln!("count query on {} failed: {}", node.name, e);
                }
            }
        }
        last = Some(snapshot);
        if ok {
            settled = true;
            break;
        }
    }
    println!(
        "\nreconciliation: {} after {:.0} s of draining",
        if settled {
            "every live project's count matches on both servers"
        } else {
            "MISMATCH"
        },
        settle_start.elapsed().as_secs_f64()
    );
    let mut failures = Vec::new();
    if let Some(snapshot) = &last {
        for (node, c) in nodes.iter().zip(snapshot) {
            for (p, n) in &expected {
                let got = c.get(p).copied().unwrap_or(0);
                if !deleted.contains(p) && !p.starts_with("archive-") && got != *n {
                    failures.push(format!(
                        "{}: {} has {} spans, ingested {}",
                        node.name, p, got, n
                    ));
                }
            }
            for p in &deleted {
                if let Some(n) = c.get(p) {
                    failures.push(format!(
                        "{}: deleted project {} still has {} spans",
                        node.name, p, n
                    ));
                }
            }
            let archived: u64 = c
                .iter()
                .filter(|(p, _)| p.starts_with("archive-"))
                .map(|(_, n)| *n)
                .sum();
            println!(
                "{}: {} projects, {} spans; expired (40-day-old) spans still visible: {}",
                node.name,
                c.len(),
                c.values().sum::<u64>(),
                archived
            );
        }
    }

    // Maintenance cycles and storage state.
    for node in nodes.iter() {
        let state = node.state.read().await;
        if let Some(report) = state.maintenance.last_cycle().await {
            println!(
                "{} last maintenance cycle: lease held elsewhere: {:?}, lease lost: {}, replaced files deleted after grace: {:?} (waiting: {:?}), compaction merged {:?}, retention {:?}, blob gc {:?}, errors {:?}",
                node.name,
                report.skipped_lease_held_by,
                report.lease_lost,
                report.journal.as_ref().map(|j| j.finished_after_grace.len()),
                report.journal.as_ref().map(|j| j.awaiting_grace.len()),
                report.compaction.as_ref().map(|c| c.segments_merged),
                report.retention.as_ref().map(|r| serde_json::to_string(r).unwrap_or_default().chars().take(200).collect::<String>()),
                report.blob_gc.as_ref().map(|b| serde_json::to_string(b).unwrap_or_default().chars().take(200).collect::<String>()),
                report.errors
            );
        }
    }
    let manifest = lmql_storage::ManifestManager::new(storage.clone())
        .await
        .unwrap();
    let current = manifest.current().await;
    println!(
        "manifest: {} segments, {} spans; footer checksums on {} entries",
        current.segment_count(),
        current.total_span_count(),
        current
            .segments()
            .iter()
            .filter(|e| e.footer_checksum.is_some())
            .count()
    );
    drop(current);
    let verify = lmql_storage::lifecycle::verify_segments(&*storage, &manifest, None)
        .await
        .unwrap();
    println!(
        "verify: {} segments checked, {} failed",
        verify.checked(),
        verify.failed()
    );
    for c in verify.checks.iter().filter(|c| !c.is_ok()) {
        failures.push(format!("verify {}: {:?}", c.storage_key, c.error));
    }

    // Blobs of surviving media spans exist.
    let media: Vec<TraceRecord> = shared
        .traces
        .lock()
        .unwrap()
        .iter()
        .filter(|t| t.media && !deleted.contains(&t.project) && !t.project.starts_with("archive-"))
        .take(40)
        .cloned()
        .collect();
    let mut blobs_checked = 0;
    for t in &media {
        let q = format!(
            "from spans() | where span.trace_id = \"{}\" | select span.attributes.lmql.media",
            t.trace_id
        );
        let rows = query(&client, &nodes[0].url, &q).await.unwrap_or_default();
        for row in rows {
            let values: Vec<&serde_json::Value> = match &row {
                serde_json::Value::Object(o) => o.values().collect(),
                serde_json::Value::Array(a) => a.iter().collect(),
                v => vec![v],
            };
            let Some(media) = values.into_iter().find_map(|v| v.as_str()) else {
                continue;
            };
            let entries: Vec<serde_json::Value> = serde_json::from_str(media).unwrap_or_default();
            for e in entries {
                if let Some(key) = e.get("blob_key").and_then(|k| k.as_str()) {
                    blobs_checked += 1;
                    if !storage.exists(key).await.unwrap_or(false) {
                        failures.push(format!("blob {} of trace {} is missing", key, t.trace_id));
                    }
                }
            }
        }
    }
    println!("media blobs checked: {}", blobs_checked);

    let lookup_failures = shared.lookup_failures.lock().unwrap().clone();
    println!(
        "\ncorrectness: {} lookup failures, {} reconciliation/verify/blob failures",
        lookup_failures.len(),
        failures.len()
    );
    for f in lookup_failures
        .iter()
        .take(20)
        .chain(failures.iter().take(40))
    {
        println!("  FAIL {}", f);
    }

    for node in nodes.iter() {
        let _ = node.pipeline.write().await.shutdown().await;
    }
    if !lookup_failures.is_empty() || !failures.is_empty() || !settled {
        std::process::exit(1);
    }
}
