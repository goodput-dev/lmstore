# LMStore Implementation Roadmap

## Overview

Implementation roadmap for LMQL: MVP-first approach with dev focus initially, ops later.

## Status (December 2026)

The phases below are the original plan; some tables in it (such as "OTLP ingest: gRPC only" in the MVP definition) describe the MVP, not today. Built since:

- OTLP/HTTP, and OTLP logs and metrics (`from events()`, `from metrics()`)
- accounts and tenancy: users, organizations, roles, projects, ingest and API keys, quotas
- the web UI (`--features ui`)
- Langfuse and LangSmith compatible ingest, and the key-in-path route
- the VS Code extension (`extensions/vscode`)
- Rhai scorers and `lmstore eval`

- harness profiles and `lmstore connect` for 12 coding agents ([design](design/coding-harness-telemetry.md)); Sessions and Spend across all of them
- examples for 15 LLM SDKs and frameworks, run in CI against simllm
- LLM usage counters on the Prometheus endpoint
- CI gate flags for `lmstore eval` and the `actions/eval` GitHub Action

Next, in no fixed order: scores, datasets and experiments in the UI and API ([#24](https://github.com/goodput-dev/lmstore/issues/24)); alerts and webhooks ([#22](https://github.com/goodput-dev/lmstore/issues/22)); exports ([#23](https://github.com/goodput-dev/lmstore/issues/23)); sign-in with a Goodput account; `sort` and `where` over aggregated rows.

## Phase Structure

```
┌─────────────────────────────────────────────────────────────────────────────┐
│                         LMQL IMPLEMENTATION PHASES                          │
├─────────────────────────────────────────────────────────────────────────────┤
│                                                                             │
│  PHASE 0          PHASE 1           PHASE 2           PHASE 3              │
│  Foundation       MVP Query         Scale & Stream    Production           │
│  ──────────       ─────────         ──────────────    ──────────           │
│  • Storage        • Parser          • Sharding        • Ops tooling        │
│  • Ingest         • Planner         • Streaming       • Monitoring         │
│  • Basic index    • Executor        • Full indexes    • Multi-tenant       │
│                   • Basic LMQL      • SQL mode        • HA/DR              │
│                                                                             │
│  ◀────── Development Focus ──────▶  ◀───── Ops Focus ─────▶               │
│                                                                             │
└─────────────────────────────────────────────────────────────────────────────┘
```

---

## Phase 0: Foundation

**Goal**: Storage layer and basic ingest pipeline working end-to-end.

### Deliverables

#### 0.1 Project Setup
- [x] Rust workspace structure
- [x] CI/CD pipeline (build, test, lint)
- [x] Development environment setup docs
- [x] Dependency integration: `bf-tree`, `sled`, `rkyv`, `async-nng`

#### 0.2 Storage Layer
- [x] Segment format implementation (columnar spans)
  - v1: rkyv-encoded records (legacy, read-only)
  - v2: Vortex columnar files, one project per segment ([segment-format-v2.md](segment-format-v2.md))
  - Per-column statistics (Vortex zone maps + segment metadata)
  - Integrity checksums (semantic + content checksum, CRC32 per byte range checked on every read)
- [x] Object storage abstraction (S3/GCS/MinIO/local)
  - Ranged reads (`get_range`, `size`), `copy`, storage class on put/copy
- [x] Manifest/snapshot protocol
  - Atomic commits (conditional puts; safe with several writers)
  - Garbage collection
  - Storage leases (one maintenance runner per deployment)
  - Manifest v2: per-segment tier (hot/archive); v1 manifests still readable
- [x] Scan pushdown (projection + time/project/name/service/status/kind/attribute filters, string patterns and regexes, `or`) with an equivalence test against full decode
- [x] Retention (hot -> archive -> delete), project deletion, content-addressed media blobs
- [x] `lmstore storage verify | migrate | retention apply | delete-project | gc-blobs | repair-indexes | backfill-trace-index | compact` (through the server's admin API when it runs)
- [x] Scheduled maintenance in the server (compaction, index repair, retention, blob GC, trace-index backfill)

#### 0.3 Ingest Pipeline
- [x] OTLP/gRPC receiver
- [x] Span normalization (trace_id, span_id validation)
- [x] WAL implementation (sled-backed)
- [x] Segment builder (WAL → columnar segment)
- [x] Segment flusher (segment → object storage)

#### 0.4 Basic Indexing
- [x] bf-tree integration for trace_id index
- [x] Time-range partition index
- [x] Index persistence and recovery

### Exit Criteria
- Can ingest OTLP spans and write segments to object storage
- Segments are readable and recoverable after restart
- trace_id lookup returns segment locations

### Demo Scripts (Phase 0)

```bash
# scripts/demo-phase0.sh - Run after Phase 0 completion

# 1. Start LMQL server in single-node mode
lmstore-server --config config/dev.toml &
sleep 2

# 2. Generate synthetic OTLP spans using otel-cli or test harness
cargo run --bin lmql-test-gen -- \
  --spans 1000 \
  --traces 100 \
  --project "demo" \
  --endpoint http://localhost:4317

# 3. Wait for segment flush (configurable, default 10s)
sleep 15

# 4. Verify segments in object storage
lmstore storage list
# Expected: segments/<project_hash>/YYYY/MM/DD/<uuid>.vortex (v2, hot)

# 5. Verify segment integrity (all segments, or --segment <path|key|id>)
lmstore storage verify
# Expected: "Checked N segments (0 v1, N v2): N ok, 0 failed"

# 5b. Rewrite legacy v1 (.seg) segments as v2
lmstore storage migrate --dry-run

# 6. Test trace_id lookup via index
lmstore index lookup --trace-id <trace_id_from_step_2>
# Expected: Returns segment location and byte offset

# 7. Test crash recovery
kill -9 $(pgrep lmstore-server)
lmstore-server --config config/dev.toml &
sleep 2
lmstore index lookup --trace-id <same_trace_id>
# Expected: Same result as step 6 (WAL recovered)

# 8. Verify metrics
curl http://localhost:9090/metrics | grep lmql_
# Expected: Shows ingest_spans_total, segment_flushes_total, etc.
```

```rust
// tests/integration/phase0_demo.rs

#[tokio::test]
async fn demo_phase0_ingest_and_retrieve() {
    // Start embedded server
    let server = TestServer::start().await;

    // Generate and ingest spans
    let spans = generate_test_spans(100, 10); // 100 spans, 10 traces
    server.ingest_otlp(spans.clone()).await.unwrap();

    // Force segment flush
    server.flush_segments().await.unwrap();

    // Verify segment exists in object storage
    let segments = server.list_segments().await.unwrap();
    assert!(!segments.is_empty());

    // Lookup by trace_id
    let trace_id = spans[0].trace_id;
    let location = server.index_lookup(trace_id).await.unwrap();
    assert!(location.is_some());

    // Read segment and verify span present
    let segment = server.read_segment(&location.unwrap().segment_id).await.unwrap();
    assert!(segment.contains_trace(trace_id));
}

#[tokio::test]
async fn demo_phase0_crash_recovery() {
    let data_dir = tempdir().unwrap();

    // Ingest spans, don't flush
    {
        let server = TestServer::start_with_dir(data_dir.path()).await;
        let spans = generate_test_spans(50, 5);
        server.ingest_otlp(spans).await.unwrap();
        // Simulate crash (drop without graceful shutdown)
    }

    // Restart and verify WAL recovery
    let server = TestServer::start_with_dir(data_dir.path()).await;
    server.wait_for_recovery().await;

    // WAL should have been replayed
    let stats = server.get_stats().await;
    assert_eq!(stats.recovered_spans, 50);
}
```

---

## Phase 1: MVP Query Engine

**Goal**: Basic LMQL queries working end-to-end with single-node deployment.

### Deliverables

#### 1.1 LMQL Parser
- [x] Lexer and tokenizer
- [x] AST definition
- [x] Parser for core grammar:
  - `from spans(...)`
  - `where` predicates
  - `to traces by trace_id`
  - `select` projection
  - `sort` and `limit`
- [x] Error messages with position info (E_PARSE_*)

#### 1.2 Type System
- [x] Stream shape types: SpanStream, TraceStream, TableStream
- [x] Shape transition validation
- [x] Field scope resolution (span.*, resource.*, trace:*)
- [x] Type errors (E_TYPE_*)

#### 1.3 Query Planner
- [x] Logical plan representation
- [x] Physical plan representation
- [x] Basic optimizations:
  - Predicate pushdown
  - Column pruning
  - Index-first candidate generation
- [x] EXPLAIN output

#### 1.4 Query Executor
- [x] Segment reader (from object storage)
- [x] Filter operator
- [x] Project operator
- [x] Sort operator
- [x] Limit operator
- [x] TraceStream grouping (by trace_id)
- [x] Result streaming/pagination

#### 1.5 Basic Structural Queries
- [x] `match { span(...) -> span(...) }` syntax
- [x] Sequence operator (`->`) with timestamp ordering
- [x] `within` duration constraint
- [x] Named bindings (`a: span(...)`)

#### 1.6 Integration
- [x] Query API endpoint (HTTP/gRPC)
- [x] End-to-end: ingest → query → results
- [x] Basic CLI for testing

### Exit Criteria
- Can execute queries like:
  ```lmql
  from spans(project = "test")
  | where span.ts >= now() - 24h
  | to traces by trace_id
  | match { span(name = "api.call") -> span(name = "db.query") within 5s }
  | select trace_id, trace:duration
  | limit 100
  ```
- EXPLAIN shows logical/physical plan
- Latency within 10x of SLO targets (acceptable for MVP)

### Demo Scripts (Phase 1)

```bash
# scripts/demo-phase1.sh - Run after Phase 1 completion

# 1. Start server and ingest demo data
lmstore-server --config config/dev.toml &
sleep 2

# Generate realistic agent trace data
cargo run --bin lmql-test-gen -- \
  --scenario agent-workflow \
  --traces 500 \
  --project "demo" \
  --endpoint http://localhost:4317

sleep 15  # Wait for flush

# 2. Basic SpanStream query
echo "=== SpanStream Query ==="
lmstore query '
from spans(project = "demo")
| where span.name = "llm.completion"
| select span.trace_id, span.name, span.duration_ms
| limit 10
'

# 3. TraceStream query with structural match
echo "=== Structural Match Query ==="
lmstore query '
from spans(project = "demo")
| where span.ts >= now() - 1h
| to traces by trace_id
| match {
    span(name = "tool.call") -> span(name = "llm.completion") within 20s
  }
| select trace_id, trace:duration
| limit 10
'

# 4. Named bindings in match
echo "=== Named Binding Query ==="
lmstore query '
from spans(project = "demo")
| to traces by trace_id
| match {
    a: span(name = "api.request")
    -> b: span(name = "db.query") within 5s
  }
| select trace_id, a.duration_ms as api_latency, b.duration_ms as db_latency
| limit 10
'

# 5. EXPLAIN output
echo "=== EXPLAIN Output ==="
lmstore query --explain '
from spans(project = "demo")
| where span.ts >= now() - 24h
| to traces by trace_id
| match { span(name = "api.request") -> span(name = "db.query") within 5s }
| select trace_id
| limit 100
'
# Expected output shows:
#   - Logical plan with operators
#   - Physical plan with index usage
#   - Estimated scan bytes
#   - Pushdown predicates

# 6. Error handling demo
echo "=== Parser Error ==="
lmstore query 'from spans(project = "demo") | where' 2>&1
# Expected: E_PARSE_001: Unexpected end of input at line 1, column 42

echo "=== Type Error ==="
lmstore query '
from spans(project = "demo")
| summarize count(*) by span.name
' 2>&1
# Expected: E_TYPE_001: summarize requires TableStream, got SpanStream
# (summarize not implemented yet, but error should be clear)

# 7. Pagination demo
echo "=== Pagination ==="
lmstore query --cursor "" --page-size 5 '
from spans(project = "demo")
| select span.trace_id, span.name
| sort span.ts desc
| limit 20
'
# Returns first 5 results + cursor for next page
```

```rust
// tests/integration/phase1_demo.rs

#[tokio::test]
async fn demo_phase1_basic_query() {
    let server = TestServer::start_with_data("agent-workflow", 100).await;

    let result = server.query(r#"
        from spans(project = "test")
        | where span.name = "llm.completion"
        | select span.trace_id, span.duration_ms
        | limit 5
    "#).await.unwrap();

    assert!(result.rows.len() <= 5);
    assert!(result.rows.iter().all(|r| r.has_field("trace_id")));
}

#[tokio::test]
async fn demo_phase1_structural_match() {
    let server = TestServer::start_with_data("agent-workflow", 100).await;

    let result = server.query(r#"
        from spans(project = "test")
        | to traces by trace_id
        | match {
            span(name = "tool.call") -> span(name = "llm.completion") within 20s
          }
        | select trace_id
    "#).await.unwrap();

    // Verify structural match found traces with this pattern
    assert!(!result.rows.is_empty());
}

#[tokio::test]
async fn demo_phase1_explain() {
    let server = TestServer::start().await;

    let plan = server.explain(r#"
        from spans(project = "test")
        | where span.ts >= now() - 24h and span.name = "api.call"
        | to traces by trace_id
        | limit 100
    "#).await.unwrap();

    // Verify plan structure
    assert!(plan.logical.contains("Filter"));
    assert!(plan.logical.contains("ToTraces"));
    assert!(plan.physical.contains("IndexScan") || plan.physical.contains("SegmentScan"));
    assert!(plan.pushdown_predicates.contains("span.ts"));
}

#[tokio::test]
async fn demo_phase1_error_messages() {
    let server = TestServer::start().await;

    // Parser error
    let err = server.query("from spans(project = 'test') | where").await.unwrap_err();
    assert!(err.code.starts_with("E_PARSE_"));
    assert!(err.position.is_some());

    // Type error - invalid shape transition
    let err = server.query(r#"
        from spans(project = "test")
        | match { span(name = "x") }
    "#).await.unwrap_err();
    assert!(err.code.starts_with("E_TYPE_"));
    assert!(err.message.contains("TraceStream"));
}

#[tokio::test]
async fn demo_phase1_end_to_end() {
    let server = TestServer::start().await;

    // Ingest
    let spans = generate_agent_workflow_spans(50);
    let trace_ids: Vec<_> = spans.iter().map(|s| s.trace_id).collect();
    server.ingest_otlp(spans).await.unwrap();
    server.flush_segments().await.unwrap();

    // Query for specific trace
    let result = server.query(&format!(r#"
        from spans(project = "test")
        | where span.trace_id = "{}"
        | select span.name, span.duration_ms
    "#, trace_ids[0])).await.unwrap();

    assert!(!result.rows.is_empty());
}
```

```yaml
# tests/golden/phase1_queries.yaml
# Golden test corpus for Phase 1

- name: basic_span_filter
  query: |
    from spans(project = "golden")
    | where span.name = "http.request"
    | select span.trace_id, span.name
    | limit 5
  expected_shape: SpanStream
  expected_columns: [trace_id, name]
  min_rows: 1
  max_rows: 5

- name: trace_grouping
  query: |
    from spans(project = "golden")
    | to traces by trace_id
    | select trace_id, trace:duration
    | limit 10
  expected_shape: TraceStream
  expected_columns: [trace_id, "trace:duration"]

- name: structural_sequence
  query: |
    from spans(project = "golden")
    | to traces by trace_id
    | match { span(name = "api.start") -> span(name = "api.end") within 30s }
    | select trace_id
  expected_shape: TraceStream
  # Traces matching this pattern in golden dataset
  expected_trace_ids: ["abc123", "def456"]

- name: named_bindings
  query: |
    from spans(project = "golden")
    | to traces by trace_id
    | match {
        a: span(name = "parent")
        -> b: span(name = "child") within 10s
      }
    | select trace_id, a.span_id, b.span_id
  expected_shape: TraceStream
  expected_columns: [trace_id, "a.span_id", "b.span_id"]
```

---

## Phase 2: Scale & Streaming

**Goal**: Sharded deployment, streaming queries, full language support.

### Deliverables

#### 2.1 Full Indexing
- [x] Inverted index for attributes (bf-tree)
- [x] Numeric range index for latency/duration
- [x] Dedicated columns for high-value attributes
- [x] Index selection in planner

#### 2.2 Aggregation Engine
- [x] `summarize` operator
- [x] Aggregation functions: count, sum, avg, min, max
- [x] Percentile functions: p50, p95, p99
- [x] Group-by execution
- [x] TableStream output

#### 2.3 Reuse & Composition
- [x] `let` bindings for predicates
- [x] Parameterized patterns
- [x] Lexical scoping

#### 2.4 Structural Operators
- [x] `parent_of`, `child_of`
- [x] `ancestor_of`, `descendant_of`
- [x] `before`, `after`
- [x] `exists` quantifier

#### 2.5 Distributed Execution (Stage 1-2)
- [x] Coordinator role implementation
- [x] async-nng transport layer
- [x] Ingest worker mode
- [x] Query worker mode
- [x] Worker registration and health checks

#### 2.6 Sharded Index (Stage 3)
- [x] Shard assignment (hash-based)
- [x] Cross-shard query routing
- [x] Scatter-gather execution
- [x] Bucket migration for rebalancing

#### 2.7 Streaming Mode
- [x] `mode streaming` parsing
- [x] Window operators: tumble, hop
- [x] Watermark handling
- [x] Incremental evaluation
- [x] Append/upsert output modes

#### 2.8 SQL Mode (Full SQL-92+ Support)
- [x] SQL parser (basic - SELECT/FROM/WHERE/GROUP BY/ORDER BY/LIMIT)
- [x] Query mode auto-detection
- [x] SQL-to-logical-plan compilation
- [x] Explicit mode override
- [x] **Phase 2.8.1: External Tables**
  - [x] Table registry system (TableSource, TableSchema types)
  - [x] CSV file reader integration
  - [x] Parquet file reader integration
  - [x] TableScan operator
- [x] **Phase 2.8.2: JOINs**
  - [x] JOIN syntax parsing (INNER, LEFT, RIGHT, FULL, CROSS)
  - [x] ON and USING join conditions
  - [x] NATURAL joins
  - [x] HashJoin operator (primary strategy for equi-joins)
  - [x] NestedLoopJoin operator (fallback for complex conditions)
- [x] **Phase 2.8.3: Subqueries**
  - [x] Scalar subqueries in SELECT/WHERE
  - [x] EXISTS subqueries
  - [x] IN subqueries (SELECT vs value list)
  - [x] ANY/ALL quantified comparisons
  - [x] Correlated subquery detection (execution deferred)
  - [x] Subquery decorrelation optimization (SEMI/ANTI JOIN support)
- [x] **Phase 2.8.4: CTEs (Common Table Expressions)**
  - [x] WITH clause parsing
  - [x] CTE materialization strategy
  - [x] CTE inlining optimization (single-use CTEs inlined)
  - [x] Recursive CTEs (WITH RECURSIVE)
- [x] **Phase 2.8.5: Set Operations**
  - [x] UNION / UNION ALL
  - [x] INTERSECT / INTERSECT ALL
  - [x] EXCEPT / EXCEPT ALL
  - [x] Type compatibility checking
- [x] **Phase 2.8.6: Extended Window Functions**
  - [x] ROW_NUMBER, RANK, DENSE_RANK, NTILE
  - [x] LAG, LEAD with offset and default
  - [x] FIRST_VALUE, LAST_VALUE, NTH_VALUE
  - [x] Window frame syntax (ROWS/RANGE BETWEEN)
  - [x] PARTITION BY and ORDER BY clauses

#### 2.9 PROFILE Support
- [x] Per-operator metrics collection
- [x] Rows/bytes in/out tracking
- [x] Index hit ratio
- [x] Wall/CPU time

### Exit Criteria
- Sharded deployment working (3+ index nodes)
- Streaming queries emit results continuously
- SQL and LMQL modes both functional
- PROFILE output available
- Latency within 2x of SLO targets

### Demo Scripts (Phase 2)

```bash
# scripts/demo-phase2.sh - Run after Phase 2 completion

# === Part A: Aggregation Demo ===

echo "=== Aggregation Query ==="
lmstore query '
from spans(project = "demo")
| where span.ts >= now() - 24h
| summarize
    count(*) as total_spans,
    p95(span.duration_ms) as p95_latency,
    avg(span.duration_ms) as avg_latency
  by span.name
| sort p95_latency desc
| limit 20
'

echo "=== Let Bindings ==="
lmstore query '
let slow_llm = span(name = "llm.completion" and duration_ms > 2000);

from spans(project = "demo")
| to traces by trace_id
| where exists slow_llm
| select trace_id, trace:duration
| limit 10
'

# === Part B: Full Structural Operators ===

echo "=== Parent/Child Query ==="
lmstore query '
from spans(project = "demo")
| to traces by trace_id
| where exists span p where p.name = "agent.step"
| where exists child c of p where c.status = "error"
| select trace_id, p.span_id, c.span_id
| limit 10
'

echo "=== Ancestor/Descendant Query ==="
lmstore query '
from spans(project = "demo")
| to traces by trace_id
| where exists span root where root.name = "api.request"
| where exists descendant d of root where d.name = "db.query" and d.duration_ms > 100
| select trace_id, root.duration_ms as total, d.duration_ms as db_time
| limit 10
'

# === Part C: Distributed Deployment Demo ===

echo "=== Starting 3-node sharded cluster ==="
# Node 1: Coordinator + Index Shard 0
lmstore-server --role coordinator --shard 0 --config config/node1.toml &
# Node 2: Index Shard 1
lmstore-server --role index --shard 1 --config config/node2.toml &
# Node 3: Index Shard 2
lmstore-server --role index --shard 2 --config config/node3.toml &
sleep 5

# Verify cluster health
lmstore admin status
# Expected: Shows 3 healthy nodes, shard distribution

# Ingest with high volume
cargo run --bin lmql-test-gen -- \
  --scenario high-volume \
  --spans 100000 \
  --traces 10000 \
  --project "demo" \
  --endpoint http://localhost:4317

sleep 30

# Query across shards
echo "=== Cross-Shard Query ==="
lmstore query '
from spans(project = "demo")
| where span.ts >= now() - 1h
| summarize count(*) as total by resource.service.name
'

# PROFILE to show distributed execution
echo "=== PROFILE Output ==="
lmstore query --profile '
from spans(project = "demo")
| to traces by trace_id
| match { span(name = "api.request") -> span(name = "db.query") within 5s }
| summarize count(*) as matching_traces
'
# Expected: Shows per-shard metrics, scatter-gather timing

# === Part D: Streaming Mode Demo ===

echo "=== Streaming Query (run in background) ==="
lmstore query --streaming '
mode streaming
from spans(project = "demo")
| where span.attributes.http.status_code >= 500
| window tumble(1m) on span.ts
| summarize count(*) as errors by resource.service.name
| where errors > 5
' &
STREAM_PID=$!

# Generate streaming data
for i in {1..10}; do
  cargo run --bin lmql-test-gen -- \
    --scenario errors \
    --spans 100 \
    --project "demo" \
    --endpoint http://localhost:4317
  sleep 10
done

# Stop streaming query
kill $STREAM_PID

# === Part E: SQL Mode Demo ===

echo "=== SQL Mode (auto-detected) ==="
lmstore query '
SELECT span.name, COUNT(*) as cnt, AVG(span.duration_ms) as avg_ms
FROM spans
WHERE project = "demo" AND span.ts >= NOW() - INTERVAL 24 HOUR
GROUP BY span.name
ORDER BY cnt DESC
LIMIT 10
'

echo "=== Explicit Mode Override ==="
lmstore query --mode lmql '
from spans(project = "demo")
| where span.ts >= now() - 24h
| summarize count(*) by span.name
| limit 10
'
```

```rust
// tests/integration/phase2_demo.rs

#[tokio::test]
async fn demo_phase2_aggregation() {
    let server = TestServer::start_with_data("high-volume", 1000).await;

    let result = server.query(r#"
        from spans(project = "test")
        | summarize
            count(*) as total,
            p95(span.duration_ms) as p95,
            avg(span.duration_ms) as avg
          by span.name
        | sort total desc
        | limit 10
    "#).await.unwrap();

    assert_eq!(result.shape, StreamShape::Table);
    assert!(result.rows[0].get::<i64>("total") > 0);
    assert!(result.rows[0].get::<f64>("p95") >= result.rows[0].get::<f64>("avg"));
}

#[tokio::test]
async fn demo_phase2_let_bindings() {
    let server = TestServer::start_with_data("agent-workflow", 100).await;

    let result = server.query(r#"
        let slow_span(threshold) = span(duration_ms > threshold);

        from spans(project = "test")
        | to traces by trace_id
        | where exists slow_span(1000)
        | select trace_id
        | limit 10
    "#).await.unwrap();

    assert!(!result.rows.is_empty());
}

#[tokio::test]
async fn demo_phase2_parent_child() {
    let server = TestServer::start_with_data("hierarchical", 100).await;

    let result = server.query(r#"
        from spans(project = "test")
        | to traces by trace_id
        | where exists span p where p.name = "parent"
        | where exists child c of p where c.status = "error"
        | select trace_id, p.span_id as parent_id, c.span_id as child_id
    "#).await.unwrap();

    // Verify parent-child relationship in results
    for row in &result.rows {
        let parent_id = row.get::<&str>("parent_id");
        let child_id = row.get::<&str>("child_id");
        assert_ne!(parent_id, child_id);
    }
}

#[tokio::test]
async fn demo_phase2_distributed_query() {
    // Start 3-node cluster
    let cluster = TestCluster::start(3).await;

    // Ingest across cluster
    let spans = generate_test_spans(10000, 1000);
    cluster.ingest_otlp(spans).await.unwrap();
    cluster.flush_all().await.unwrap();

    // Query and verify scatter-gather
    let result = cluster.query_with_profile(r#"
        from spans(project = "test")
        | summarize count(*) as total
    "#).await.unwrap();

    assert_eq!(result.rows[0].get::<i64>("total"), 10000);
    assert_eq!(result.profile.shards_queried, 3);
}

#[tokio::test]
async fn demo_phase2_streaming() {
    let server = TestServer::start().await;

    // Start streaming query
    let mut stream = server.query_streaming(r#"
        mode streaming
        from spans(project = "test")
        | window tumble(10s) on span.ts
        | summarize count(*) as cnt
    "#).await.unwrap();

    // Ingest in batches
    for _ in 0..5 {
        let spans = generate_test_spans(100, 10);
        server.ingest_otlp(spans).await.unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    // Collect streaming results
    let mut results = vec![];
    while let Some(batch) = stream.next().await {
        results.push(batch);
        if results.len() >= 3 {
            break;
        }
    }

    assert!(results.len() >= 3);
}

#[tokio::test]
async fn demo_phase2_sql_mode() {
    let server = TestServer::start_with_data("agent-workflow", 100).await;

    // Auto-detect SQL
    let result = server.query(r#"
        SELECT span.name, COUNT(*) as cnt
        FROM spans
        WHERE project = 'test'
        GROUP BY span.name
        LIMIT 5
    "#).await.unwrap();

    assert!(!result.rows.is_empty());
    assert!(result.rows[0].has_field("cnt"));
}

#[tokio::test]
async fn demo_phase2_profile() {
    let server = TestServer::start_with_data("agent-workflow", 1000).await;

    let result = server.query_with_profile(r#"
        from spans(project = "test")
        | where span.name = "llm.completion"
        | to traces by trace_id
        | summarize count(*) as cnt
    "#).await.unwrap();

    assert!(result.profile.operators.len() > 0);
    assert!(result.profile.total_rows_scanned > 0);
    assert!(result.profile.index_hit_ratio >= 0.0);
}
```

```yaml
# tests/golden/phase2_queries.yaml

- name: aggregation_percentiles
  query: |
    from spans(project = "golden")
    | summarize
        count(*) as total,
        p50(span.duration_ms) as p50,
        p95(span.duration_ms) as p95,
        p99(span.duration_ms) as p99
      by span.name
    | sort total desc
  expected_shape: TableStream
  expected_columns: [total, p50, p95, p99, name]
  verify: p50 <= p95 <= p99

- name: let_binding_reuse
  query: |
    let error_span = span(status = "error");
    let slow_span = span(duration_ms > 1000);

    from spans(project = "golden")
    | to traces by trace_id
    | where exists error_span and exists slow_span
    | select trace_id
  expected_shape: TraceStream

- name: parent_child_structural
  query: |
    from spans(project = "golden")
    | to traces by trace_id
    | where exists span p where parent_of(p, span(name = "child.op"))
    | select trace_id, p.name
  expected_shape: TraceStream
  expected_columns: [trace_id, "p.name"]

- name: sql_mode_auto
  mode: sql
  query: |
    SELECT resource.service.name, AVG(span.duration_ms) as avg_ms
    FROM spans
    WHERE project = 'golden' AND span.ts >= NOW() - INTERVAL 7 DAY
    GROUP BY resource.service.name
    HAVING AVG(span.duration_ms) > 100
  expected_shape: TableStream
```

---

## Phase 3: Production Readiness

**Goal**: Operational tooling, multi-tenancy, HA/DR.

### Deliverables

#### 3.1 Multi-Tenancy
- [ ] Tenant context in all requests
- [ ] Tenant prefix enforcement in indexes
- [ ] Per-tenant rate limiting
- [ ] Per-tenant resource accounting

#### 3.2 Operational Tooling
- [x] `lmstore admin` CLI commands:
  - `status`, `check`
  - `list-workers`, `drain-worker`
  - `add-shard`, `drain-shard`, `migrate-buckets`
  - `rebuild-index`, `verify-segments`
  - `recover --from-object-storage`
  - `ready` - check worker readiness
  - `scale-status` - show scale triggers
  - `recommend` - get scaling recommendations
- [x] Configuration management
- [x] Rolling restart support (drain-worker, readiness probes)

#### 3.3 Observability
- [x] Metrics emission (Prometheus format)
  - Query latency by class/tenant
  - Ingest throughput
  - Index hit ratios
  - Worker health
- [x] Structured logging
- [ ] Distributed tracing (dogfooding LMQL)

#### 3.4 Scale Automation
- [x] Scale trigger detection
- [x] Auto-scaling worker pools (CLI tooling)
- [x] Stage transition recommendations
- [x] Capacity planning tooling

#### 3.5 Recovery & HA
- [x] Automated WAL recovery
- [x] Index rebuild from object storage
- [x] Coordinator failover (stateless coordinators, load balancer health checks)
- [x] Shard replica support (WalCoordinatorTrait extended)

#### 3.6 Security
- [x] Authentication (API keys / OAuth)
- [ ] Authorization (tenant isolation)
- [ ] Encryption at rest (object storage)
- [ ] Encryption in transit (TLS)

#### 3.7 Documentation
- [x] Operator guide (deployment, scaling, rolling restarts)
- [x] Query language reference
- [x] API documentation
- [x] Troubleshooting guide

### Exit Criteria
- Multi-tenant deployment with isolation
- All admin commands functional
- Metrics dashboard operational
- Recovery procedures tested
- Security audit passed
- Documentation complete

### Demo Scripts (Phase 3)

```bash
# scripts/demo-phase3.sh - Run after Phase 3 completion

# === Part A: Multi-Tenancy Demo ===

echo "=== Multi-Tenant Setup ==="
# Create tenants
lmstore admin tenant create --name "acme-corp" --api-key "acme-key-xxx"
lmstore admin tenant create --name "globex-inc" --api-key "globex-key-yyy"

# Ingest for each tenant
LMQL_API_KEY=acme-key-xxx cargo run --bin lmql-test-gen -- \
  --spans 1000 --project "prod" --endpoint http://localhost:4317

LMQL_API_KEY=globex-key-yyy cargo run --bin lmql-test-gen -- \
  --spans 1000 --project "prod" --endpoint http://localhost:4317

# Verify isolation
echo "=== Tenant Isolation Test ==="
LMQL_API_KEY=acme-key-xxx lmstore query '
from spans(project = "prod") | summarize count(*) as total
'
# Expected: total = 1000 (only acme-corp spans)

LMQL_API_KEY=globex-key-yyy lmstore query '
from spans(project = "prod") | summarize count(*) as total
'
# Expected: total = 1000 (only globex-inc spans)

# === Part B: Admin CLI Demo ===

echo "=== Cluster Status ==="
lmstore admin status
# Shows: nodes, shards, health, version

echo "=== Worker Management ==="
lmstore admin list-workers
lmstore admin drain-worker --id worker-2 --graceful
lmstore admin list-workers  # worker-2 shows draining

echo "=== Shard Operations ==="
lmstore admin add-shard --node node-4
lmstore admin migrate-buckets --from-shard 0 --buckets 100-199 --to-shard 3
lmstore admin drain-shard --id 1 --target-shards 0,2,3

echo "=== Index Rebuild ==="
lmstore admin rebuild-index --shard 0 --from-segments
# Progress: [=====>    ] 50% - Rebuilding bucket 1450...

echo "=== Segment Verification ==="
lmstore admin verify-segments --bucket lmql-segments --time-range "24h"
# Output: 1234 segments verified, 0 corrupt, 0 missing

echo "=== Recovery Demo ==="
# Simulate node failure
docker stop lmql-node-2
lmstore admin status  # Shows node-2 unhealthy

# Recovery from object storage
lmstore admin recover --node node-2 --from-object-storage
docker start lmql-node-2
lmstore admin status  # Shows node-2 recovering...

# === Part C: Observability Demo ===

echo "=== Metrics Endpoint ==="
curl -s http://localhost:9090/metrics | head -50
# lmql_query_latency_seconds{tenant="acme-corp",query_class="selective"} ...
# lmql_ingest_spans_total{tenant="acme-corp"} 1000
# lmql_index_hit_ratio{shard="0"} 0.85
# lmql_worker_health{worker="worker-1"} 1

echo "=== Structured Logs ==="
docker logs lmql-coordinator --tail 20 | jq .
# {"level":"info","ts":"...","msg":"query_completed","trace_id":"...","latency_ms":45}

echo "=== Distributed Tracing (dogfood) ==="
lmstore query '
from spans(project = "__lmql_internal__")
| where span.ts >= now() - 1h
| to traces by trace_id
| where trace:duration > 1000
| select trace_id, trace:duration, trace:rootName
| limit 10
'

# === Part D: Scale Automation Demo ===

echo "=== Scale Triggers ==="
lmstore admin scale-status
# Output:
# Current stage: 2 (distributed query)
# Scale triggers:
#   - Memory: 72% (threshold: 80%) - OK
#   - Query latency p95: 2.3s (threshold: 5s) - OK
#   - Ingest rate: 45k/s (threshold: 50k/s) - WARNING
# Recommendation: Consider adding ingest worker

echo "=== Auto-Scale Test ==="
# Generate load spike
cargo run --bin lmql-load-gen -- --rate 100000 --duration 60s &

# Watch auto-scaler
watch -n 5 'lmstore admin scale-status'
# Should show: "Scaling: Adding ingest worker..."

# === Part E: Security Demo ===

echo "=== Authentication ==="
# Invalid key rejected
LMQL_API_KEY=invalid-key lmstore query 'from spans(project = "x")' 2>&1
# Error: 401 Unauthorized

# Rate limiting
for i in {1..100}; do
  LMQL_API_KEY=acme-key-xxx lmstore query 'from spans(project = "prod") | limit 1' &
done
wait
# Some requests should show: "429 Too Many Requests"

echo "=== TLS Verification ==="
openssl s_client -connect localhost:4317 -brief
# Should show valid certificate chain
```

```rust
// tests/integration/phase3_demo.rs

#[tokio::test]
async fn demo_phase3_tenant_isolation() {
    let cluster = TestCluster::start_multi_tenant().await;

    // Create tenants
    let acme = cluster.create_tenant("acme-corp").await.unwrap();
    let globex = cluster.create_tenant("globex-inc").await.unwrap();

    // Ingest as each tenant
    let acme_spans = generate_test_spans(100, 10);
    let globex_spans = generate_test_spans(100, 10);

    cluster.ingest_as(&acme, acme_spans).await.unwrap();
    cluster.ingest_as(&globex, globex_spans).await.unwrap();
    cluster.flush_all().await.unwrap();

    // Verify isolation
    let acme_result = cluster.query_as(&acme, r#"
        from spans(project = "test")
        | summarize count(*) as total
    "#).await.unwrap();

    let globex_result = cluster.query_as(&globex, r#"
        from spans(project = "test")
        | summarize count(*) as total
    "#).await.unwrap();

    assert_eq!(acme_result.rows[0].get::<i64>("total"), 100);
    assert_eq!(globex_result.rows[0].get::<i64>("total"), 100);

    // Cross-tenant query should fail
    let err = cluster.query_as(&acme, &format!(r#"
        from spans(project = "test")
        | where span.trace_id = "{}"
    "#, globex_spans[0].trace_id)).await.unwrap();
    assert!(err.rows.is_empty()); // No results, not an error
}

#[tokio::test]
async fn demo_phase3_admin_operations() {
    let cluster = TestCluster::start(3).await;

    // List workers
    let workers = cluster.admin_list_workers().await.unwrap();
    assert_eq!(workers.len(), 3);

    // Drain a worker
    cluster.admin_drain_worker(&workers[1].id, true).await.unwrap();

    // Verify draining
    let workers = cluster.admin_list_workers().await.unwrap();
    assert_eq!(workers[1].status, WorkerStatus::Draining);

    // Add shard
    let new_node = cluster.add_node().await.unwrap();
    cluster.admin_add_shard(&new_node.id).await.unwrap();

    // Verify shard added
    let shards = cluster.admin_list_shards().await.unwrap();
    assert_eq!(shards.len(), 4);
}

#[tokio::test]
async fn demo_phase3_recovery() {
    let cluster = TestCluster::start(3).await;

    // Ingest data
    let spans = generate_test_spans(1000, 100);
    cluster.ingest_otlp(spans.clone()).await.unwrap();
    cluster.flush_all().await.unwrap();

    // Simulate node failure
    cluster.kill_node(1).await;

    // Verify cluster degrades gracefully
    let status = cluster.admin_status().await.unwrap();
    assert_eq!(status.unhealthy_nodes, 1);

    // Queries still work (degraded)
    let result = cluster.query(r#"
        from spans(project = "test")
        | summarize count(*) as total
    "#).await.unwrap();
    // May have fewer results due to unavailable shard

    // Recover node from object storage
    cluster.recover_node(1).await.unwrap();
    cluster.wait_for_healthy().await;

    // Full results restored
    let result = cluster.query(r#"
        from spans(project = "test")
        | summarize count(*) as total
    "#).await.unwrap();
    assert_eq!(result.rows[0].get::<i64>("total"), 1000);
}

#[tokio::test]
async fn demo_phase3_metrics() {
    let cluster = TestCluster::start(1).await;

    // Run some queries
    for _ in 0..10 {
        cluster.query(r#"
            from spans(project = "test")
            | limit 10
        "#).await.ok();
    }

    // Fetch metrics
    let metrics = cluster.fetch_metrics().await.unwrap();

    assert!(metrics.contains("lmql_query_total"));
    assert!(metrics.contains("lmql_query_latency_seconds"));
    assert!(metrics.contains("lmql_index_hit_ratio"));
}

#[tokio::test]
async fn demo_phase3_rate_limiting() {
    let cluster = TestCluster::start_multi_tenant().await;

    let tenant = cluster.create_tenant_with_limits("limited", RateLimits {
        queries_per_second: 5,
        ingest_spans_per_second: 100,
    }).await.unwrap();

    // Exceed rate limit
    let mut rate_limited = 0;
    for _ in 0..20 {
        match cluster.query_as(&tenant, "from spans(project = 'x') | limit 1").await {
            Ok(_) => {},
            Err(e) if e.code == "RATE_LIMITED" => rate_limited += 1,
            Err(e) => panic!("Unexpected error: {:?}", e),
        }
    }

    assert!(rate_limited > 0, "Rate limiting should have kicked in");
}
```

```bash
# scripts/smoke-test-all-phases.sh
# Quick smoke test to verify all phases are working

set -e

echo "=== Phase 0: Foundation ==="
lmstore storage list --bucket lmql-segments
lmstore index lookup --trace-id "smoke-test-trace" || true

echo "=== Phase 1: MVP Query ==="
lmstore query 'from spans(project = "test") | limit 1'
lmstore query --explain 'from spans(project = "test") | limit 1'

echo "=== Phase 2: Scale & Stream ==="
lmstore query 'from spans(project = "test") | summarize count(*) by span.name | limit 5'
lmstore admin list-workers

echo "=== Phase 3: Production ==="
lmstore admin status
lmstore admin scale-status
curl -s http://localhost:9090/metrics | grep lmql_ | head -5

echo "=== All phases operational ==="
```

---

## Dependency Graph

```
Phase 0                    Phase 1                    Phase 2                    Phase 3
────────                   ────────                   ────────                   ────────

[0.1 Setup]
    │
    ▼
[0.2 Storage] ──────────▶ [1.4 Executor]
    │                          │
    ▼                          ▼
[0.3 Ingest] ──────────▶ [1.6 Integration] ──────▶ [2.5 Distributed] ──────▶ [3.2 Ops CLI]
    │                          │                          │                        │
    ▼                          │                          ▼                        ▼
[0.4 Basic Index] ────────────┘                   [2.6 Sharding] ──────────▶ [3.4 Auto-scale]
                                                       │
[1.1 Parser] ──────────▶ [1.3 Planner]                 │
    │                          │                        │
    ▼                          ▼                        ▼
[1.2 Types] ──────────▶ [1.5 Structural] ──────▶ [2.4 Full Structural]
                                                       │
                        [2.1 Full Index] ◀─────────────┘
                               │
                               ▼
                        [2.2 Aggregation] ──────▶ [2.7 Streaming]
                               │
                               ▼
                        [2.3 Reuse] ──────────▶ [2.8 SQL Mode]
                                                       │
                                                       ▼
                                                [3.1 Multi-tenant]
                                                       │
                                                       ▼
                                                [3.5 Recovery/HA]
                                                       │
                                                       ▼
                                                [3.6 Security]
```

---

## MVP Definition (End of Phase 1)

The MVP delivers:

| Capability | Included | Notes |
|------------|----------|-------|
| OTLP ingest | Yes | gRPC only |
| Object storage | Yes | S3-compatible |
| Basic LMQL queries | Yes | SpanStream, TraceStream |
| Structural matching | Yes | `->` and `within` only |
| trace_id index | Yes | bf-tree |
| Single-node deployment | Yes | Stage 0 |
| EXPLAIN | Yes | Logical + physical plan |
| **Not included** | | |
| Aggregations | No | Phase 2 |
| Streaming mode | No | Phase 2 |
| SQL mode | No | Phase 2 |
| Sharding | No | Phase 2 |
| Multi-tenancy | No | Phase 3 |
| Admin tooling | No | Phase 3 |

---

## Risk Areas

| Risk | Mitigation |
|------|------------|
| bf-tree integration complexity | Spike in Phase 0; have fallback to simpler index |
| Structural query performance | Benchmark early; may need specialized execution |
| Sharding coordination | Use async-nng patterns from spec; test with chaos |
| Streaming watermark semantics | Define defaults clearly; surface in EXPLAIN |

---

## File Structure (Proposed)

```
lmql/
├── Cargo.toml                 # Workspace root
├── crates/
│   ├── lmql-parser/           # Lexer, parser, AST
│   ├── lmql-types/            # Type system, shapes
│   ├── lmql-planner/          # Logical/physical planning
│   ├── lmql-executor/         # Query execution
│   ├── lmql-storage/          # Segments, object storage
│   ├── lmql-index/            # bf-tree integration, indexes
│   ├── lmql-ingest/           # OTLP receiver, WAL
│   ├── lmql-transport/        # async-nng, coordinator/worker
│   ├── lmql-server/           # HTTP/gRPC API server
│   ├── lmql-cli/              # CLI tools (query + admin)
│   └── lmql-test-gen/         # Test data generators
├── docs/                      # Specifications (existing)
├── scripts/
│   ├── demo-phase0.sh         # Phase 0 demo
│   ├── demo-phase1.sh         # Phase 1 demo
│   ├── demo-phase2.sh         # Phase 2 demo
│   ├── demo-phase3.sh         # Phase 3 demo
│   └── smoke-test-all.sh      # Full system smoke test
├── tests/
│   ├── integration/
│   │   ├── phase0_demo.rs     # Phase 0 integration tests
│   │   ├── phase1_demo.rs     # Phase 1 integration tests
│   │   ├── phase2_demo.rs     # Phase 2 integration tests
│   │   ├── phase3_demo.rs     # Phase 3 integration tests
│   │   └── common/            # Shared test utilities
│   ├── golden/                # Golden query corpus
│   │   ├── phase1_queries.yaml
│   │   ├── phase2_queries.yaml
│   │   └── data/              # Golden test datasets
│   └── bench/                 # Benchmark suite
├── docker/
│   ├── Dockerfile             # Production image
│   ├── Dockerfile.dev         # Development image
│   └── docker-compose.yml     # Local cluster setup
└── deploy/                    # Deployment configs (Phase 3)
    ├── kubernetes/
    └── terraform/
```

---

## Test Infrastructure

### Test Data Generators

```rust
// crates/lmql-test-gen/src/scenarios.rs

pub enum TestScenario {
    /// Simple spans with random attributes
    Basic,
    /// Agent workflow: api → tool.call → llm.completion chains
    AgentWorkflow,
    /// Deep hierarchical traces (10+ levels)
    Hierarchical,
    /// High cardinality: many unique attribute values
    HighCardinality,
    /// Error-heavy: ~20% error spans
    Errors,
    /// High volume: optimized for throughput testing
    HighVolume,
}

impl TestScenario {
    pub fn generate(&self, num_traces: usize) -> Vec<Span> { ... }
}
```

### Test Harness

```rust
// tests/integration/common/mod.rs

/// Single-node test server with in-memory object storage
pub struct TestServer { ... }

impl TestServer {
    pub async fn start() -> Self { ... }
    pub async fn start_with_data(scenario: &str, traces: usize) -> Self { ... }
    pub async fn ingest_otlp(&self, spans: Vec<Span>) -> Result<()> { ... }
    pub async fn query(&self, lmql: &str) -> Result<QueryResult> { ... }
    pub async fn explain(&self, lmql: &str) -> Result<ExplainPlan> { ... }
    pub async fn query_with_profile(&self, lmql: &str) -> Result<ProfiledResult> { ... }
}

/// Multi-node test cluster with MinIO
pub struct TestCluster { ... }

impl TestCluster {
    pub async fn start(nodes: usize) -> Self { ... }
    pub async fn start_multi_tenant() -> Self { ... }
    pub async fn add_node(&mut self) -> Result<NodeInfo> { ... }
    pub async fn kill_node(&mut self, idx: usize) { ... }
    pub async fn recover_node(&mut self, idx: usize) -> Result<()> { ... }
}
```

### Golden Test Runner

```bash
# Run golden tests
cargo test --test golden -- --test-threads=1

# Update golden expectations
GOLDEN_UPDATE=1 cargo test --test golden
```

---

## Next Steps

1. Create Rust workspace with crate structure
2. Set up test infrastructure (TestServer, TestCluster, golden test runner)
3. Integrate dependencies (bf-tree, sled, rkyv, async-nng)
4. Implement storage layer (0.2)
5. Implement ingest pipeline (0.3)
6. Write `demo-phase0.sh` and `phase0_demo.rs` tests
7. Run Phase 0 demos to verify before proceeding
8. Begin parser development (1.1) in parallel

---

## Demo Verification Checklist

Each phase must pass its demos before proceeding:

| Phase | Shell Demo | Integration Tests | Golden Tests |
|-------|------------|-------------------|--------------|
| 0 | `scripts/demo-phase0.sh` | `cargo test phase0_demo` | N/A |
| 1 | `scripts/demo-phase1.sh` | `cargo test phase1_demo` | `tests/golden/phase1_queries.yaml` |
| 2 | `scripts/demo-phase2.sh` | `cargo test phase2_demo` | `tests/golden/phase2_queries.yaml` |
| 3 | `scripts/demo-phase3.sh` | `cargo test phase3_demo` | N/A |

**All phases**: `scripts/smoke-test-all.sh`
