# LMStore Architecture Specification

## 1. Topology

1. Collector ingest tier
2. Write path (WAL + segment builder)
3. Object storage (immutable segments)
4. Hot metadata/index tier
5. Query planner/executor tier

## 1.1 Required component mapping

1. `bf-tree` powers hot mutable indexes for trace and attribute candidate retrieval.
2. `sled` stores node-local durable operational metadata, WAL buffers, and recovery pointers.
3. `rkyv` encodes internal records for low-overhead read paths (WAL entries, manifests, index payloads, cache entries). It no longer encodes span segments.
4. `vortex` (pinned `=0.96.0`) is the columnar file format of span segments (format v2, `.vortex`); see [segment-format-v2.md](segment-format-v2.md).
5. `async-nng` carries distributed control and data-plane messages between coordinator and workers.

## 2. Ingestion model

### 2.1 Inputs

- OTLP/gRPC (`:4317`) and OTLP/HTTP (`:4318`, protobuf or JSON) for traces, logs and metrics.
- The Langfuse ingestion API and the LangSmith runs API, served on the OTLP/HTTP listener and converted to OTLP spans (`lmql-server/src/api/compat`). Records that arrive in two halves (start, then end) are held in memory until both halves are in, for at most 10 minutes.
- Every request is authenticated with an ingest key, a project API key or an admin key; a project key fixes the project (`lmql-server/src/middleware/ingest_auth.rs`).

Traces become spans. Logs become **events** and metric data points become **metric points**; both are stored as record segments of their own under `records/events/` and `records/metrics/`, with the span segment layout and retention (`lmql-storage/src/records.rs`), and are read with `from events()` / `from metrics()`.

### 2.2 Contract

- Ingest API returns success, partial success, or failure with explicit rejection counts.
- Accepted data is acknowledged only after durable staging in object-storage-backed ingest state (or an explicitly configured equivalent durability policy).

### 2.3 Normalization

- Validate and normalize trace IDs/span IDs.
- Preserve OpenTelemetry span fields and attribute scopes.
- Attach tenant/project routing keys.

## 3. Storage model

### 3.1 Segment format

Segments are immutable Vortex files (format v2, `segments/{project_hash}/YYYY/MM/DD/{id}.vortex`).
The full schema and rationale are in [segment-format-v2.md](segment-format-v2.md). Each segment contains:
- one row per span with columnar trace/span/resource fields (typed GenAI columns, attribute lists, events, links),
- media references only (`modality`, `media` columns); media bytes live in content-addressed blobs under `blobs/{project_hash}/{sha256}`,
- per-column statistics (zone maps) maintained by Vortex and used for pruning,
- a metadata segment (`lmql.segment`) with the segment id, time bounds, projects, column stats, a semantic checksum and a content checksum over every field.

Each segment holds exactly one project, so retention, archival and tenant deletion are object moves and deletes.
Readers open only the file tail and then fetch the byte ranges of the columns and chunks a scan needs (projection and filter pushdown).
Legacy format v1 segments (`.seg`, one rkyv blob) remain readable; compaction and `lmstore storage migrate` rewrite them as v2.

### 3.1.1 Tiers and retention

Manifest v2 records a tier per segment (`hot` or `archive`). Retention policies (`hot_days`, `archive_days`, `delete_after_days`, per project with a default) move expired hot segments under `archive/` (optionally to a colder storage class) and delete expired segments together with blobs no remaining segment references. Scans skip archived segments unless the query context sets `include_archive`.

### 3.2 Partitioning

Required partition keys:
- tenant
- time bucket

Recommended additional clustering:
- service name
- trace root operation

### 3.3 Object storage

- Object storage is the source of truth for persisted telemetry.
- Node-local `sled` state is non-authoritative and reconstructable from object-storage-backed durable state.
- Architecture should keep a small always-on footprint and scale compute tiers elastically.

### 3.4 Snapshot and manifest protocol

1. Segment files are immutable.
2. Metadata commits are snapshot-based (new manifest pointer per commit).
3. Readers consume a stable snapshot for the full query lifetime.
4. Garbage collection only removes files unreachable from retained snapshots.

## 4. Indexing model

### 4.1 Required indexes

1. `trace_id -> segment locations`
2. time-range partition index
3. inverted index for selected high-value attributes
4. numeric range index for latency/cost/score fields

All hot mutable index families MUST be implemented using `bf-tree`.

### 4.2 Dedicated columns

Frequently queried attributes SHOULD be promoted to dedicated columns to reduce scan cost and improve pruning.

## 5. Query execution

### 5.1 Pipeline

1. Parse
2. Bind and type-check
3. Produce logical plan
4. Optimize (rule + cost-guided)
5. Build physical plan
6. Execute distributed operators
7. Stream/paginate results

Distributed control and batch transport in step 6 MUST use `async-nng`.

### 5.2 Required optimizer behavior

1. Predicate pushdown into segment readers.
2. Column pruning based on projection and filters.
3. Index-first candidate generation for selective predicates.
4. Late materialization of large payload columns.
5. Shape-aware rewrites (`SpanStream -> TraceStream -> TableStream`).

### 5.3 Consistency model

- Query snapshots are read-consistent at segment-manifest granularity.
- Streaming queries process bounded lateness via watermark policy.

## 6. Reliability

### 6.1 WAL and commit

- Ingested spans are first written to WAL.
- Segment publication is atomic via manifest commit.
- Recovery replays uncommitted WAL chunks idempotently.
- WAL buffers and recovery metadata are persisted via `sled`, then mirrored into object-storage-backed durable state before acknowledgement.

### 6.2 Backpressure and admission

- Ingest and query tiers expose queue-depth-based backpressure.
- Admission policies are explicit and observable.

### 6.3 Compaction and maintenance

1. Compaction rewrites small segments into larger immutable segments.
2. Compaction MUST preserve logical equivalence and tracing identifiers.
3. Compaction jobs publish via the same snapshot protocol as ingest writes.

## 7. Security and tenancy

1. Every query executes in an authenticated tenant context.
2. Tenant/project filters are enforced before planning fanout.
3. Encryption at rest and in transit is mandatory.

As built: the identity store (`lmql-auth`, a sled database in `<data_dir>/auth`) holds users, organizations with roles, projects, project-scoped ingest and API keys, browser sessions and daily quotas. A request's principal (config key, stored key or signed-in user) decides which projects a query may read; scoped callers cannot name other projects or read files. The web UI (`ui/`, embedded with `--features ui`) is a client of the same `/api/*` and `/query` endpoints. User-facing reference: `documentation/docs/api/accounts.md`.

## 8. Dual query surface (BTQL-inspired)

LMQL MUST support:
1. SQL query mode.
2. LMQL pipeline mode.
3. Parser mode auto-detection at API boundary with explicit override.

LMQL pipelines MAY compile selected stages to SQL + table functions internally, while preserving LMQL-only structural semantics in custom operators.

## 9. Reference execution flow

1. Collector sends OTLP batches.
2. Ingest gateway validates, routes by tenant/project, appends WAL state in `sled`, and stages accepted data durably in object-storage-backed ingest state.
3. Segment builder groups spans by project, encodes them as Vortex segment files (format v2), and flushes them to object storage; inline media above a size threshold is moved to the blob store first.
4. Indexer updates `bf-tree` hot indexes and publishes a new snapshot manifest.
5. Query planner resolves snapshot and generates optimized physical plan with index-first candidate generation.
6. Executor uses `async-nng` for distributed operator execution, targeted reads, and streaming results.

## 10. Cost and scaling model

1. Keep control plane and minimal ingest/query capacity always on.
2. Scale query workers and ingest workers horizontally based on queue depth, ingest rate, and query concurrency.
3. Prefer scale-to-zero for optional/background workers where operationally acceptable.
4. Use object storage as the durability anchor to avoid requiring large persistent server fleets.

See section 11 for detailed sharding, progressive scale-out stages, and operational procedures.

## 11. Sharding and scale-out model

LMQL supports progressive scale-out from single-machine deployment to fully distributed architecture without architectural changes.

### 11.1 Time-based partitioning

Partition key: `(tenant_id, time_bucket)`

Time buckets use 6-hour granularity:

```
floor(span.timestamp / 6h)

Example buckets for tenant "acme":
  acme:2024-01-15T00  (00:00-06:00)
  acme:2024-01-15T06  (06:00-12:00)
  acme:2024-01-15T12  (12:00-18:00)
  acme:2024-01-15T18  (18:00-24:00)
```

### 11.2 Index key structure

All bf-tree indexes use tenant-prefixed keys for multi-tenant isolation:

```
trace_id index:    <tenant>:<time_bucket>:<trace_id> → segment_locs
attribute index:   <tenant>:<time_bucket>:<attr_key>:<attr_value> → span_ids
numeric index:     <tenant>:<time_bucket>:<field>:<value> → span_ids
```

Benefits:
1. Single bf-tree instance serves all tenants (memory efficient).
2. Prefix scan isolates tenant data with no cross-tenant leakage.
3. Time bucket prefix enables efficient temporal pruning.

### 11.3 Storage tiers

```
┌─────────────────────────────────────────────────────────────┐
│  HOT TIER (current + previous bucket = 12h)                 │
│  ├─ bf-tree indexes in RAM                                  │
│  ├─ Full index coverage                                     │
│  └─ Target: p95 < 1s for indexed lookups                    │
├─────────────────────────────────────────────────────────────┤
│  WARM TIER (buckets 2-27 = 12h-7d)                          │
│  ├─ bf-tree indexes on SSD (larger-than-memory mode)        │
│  ├─ Selective index (trace_id + high-value attrs only)      │
│  └─ Target: p95 < 5s                                        │
├─────────────────────────────────────────────────────────────┤
│  COLD TIER (>7d)                                            │
│  ├─ No bf-tree index                                        │
│  ├─ Segment metadata + bloom filters only                   │
│  └─ Target: p95 < 15s (scan-based)                          │
└─────────────────────────────────────────────────────────────┘
```

### 11.4 Progressive scale-out stages

Object storage is required from Stage 0. This minimizes local disk requirements and ensures durability from day one.

#### Stage 0: Single machine + object storage

All compute colocated on a single node. Segments stored in object storage. Local disk used only for sled (WAL + metadata) and bf-tree index cache.

```
┌──────────────────────────────────────────┐
│              SINGLE NODE                 │
│  ┌──────────────────────────────────┐    │
│  │ Ingest + Index + Query            │   │
│  │ bf-tree (hot/warm index)          │   │
│  │ sled (WAL + metadata only)        │   │
│  └──────────────────────────────────┘    │
└──────────────────────┬───────────────────┘
                       │
                       ▼
          ┌────────────────────────┐
          │    Object Storage      │
          │    (S3/GCS/MinIO)      │
          └────────────────────────┘

Local disk requirements:
  - sled WAL + metadata: ~10-50 GB
  - bf-tree hot index: ~24 GB (memory-mapped)
  - bf-tree warm index: ~32 GB (SSD-backed)
  - Total: ~70-110 GB local SSD (no segment storage)
```

Triggers to Stage 1: memory > 70% OR ingest queue depth > threshold.

#### Stage 1: Separate ingest workers

Stateless ingest workers scale independently; single index node.

```
┌─────────────────┐    ┌─────────────────┐
│  Ingest Worker  │    │  Ingest Worker  │
│  (stateless)    │    │  (stateless)    │
└────────┬────────┘    └────────┬────────┘
         │      async-nng       │
         └──────────┬───────────┘
                    ▼
┌──────────────────────────────────────────┐
│           INDEX + QUERY NODE             │
│  bf-tree (hot/warm) + sled + query exec  │
└──────────────────────────────────────────┘
                    │
                    ▼
             Object Storage
```

Triggers to Stage 2: query p95 > SLO OR query queue depth > threshold.

#### Stage 2: Separate query workers

Stateless query workers scale independently; single index node serves lookups.

```
┌─────────────────┐    ┌─────────────────┐
│  Ingest Worker  │    │  Ingest Worker  │
└────────┬────────┘    └────────┬────────┘
         └──────────┬───────────┘
                    ▼
┌──────────────────────────────────────────┐
│              INDEX NODE                  │
│  bf-tree (hot/warm) + sled               │
│  Serves index lookups via async-nng      │
└──────────────────────────────────────────┘
         ┌──────────┴───────────┐
         ▼                      ▼
┌─────────────────┐    ┌─────────────────┐
│  Query Worker   │    │  Query Worker   │
│  (stateless)    │    │  (stateless)    │
└─────────────────┘    └─────────────────┘
         └──────────┬───────────┘
                    ▼
             Object Storage
```

Triggers to Stage 3: index node memory > 80% OR high availability requirements.

#### Stage 3: Sharded index nodes (full scale-out)

Multiple index nodes with time-bucket-based shard assignment.

```
┌─────────────────┐         ┌─────────────────┐
│  Ingest Workers │ ──────▶ │   Coordinator   │
└─────────────────┘         └────────┬────────┘
                                     │
                    ┌────────────────┼────────────────┐
                    ▼                ▼                ▼
          ┌──────────────┐  ┌──────────────┐  ┌──────────────┐
          │ Index Node 0 │  │ Index Node 1 │  │ Index Node 2 │
          │ buckets 0,3,6│  │ buckets 1,4,7│  │ buckets 2,5,8│
          │ (all tenants)│  │ (all tenants)│  │ (all tenants)│
          └──────────────┘  └──────────────┘  └──────────────┘
                    │                │                │
                    └────────────────┼────────────────┘
                                     ▼
                    ┌────────────────────────────────┐
                    │         Query Workers          │
                    │  scatter-gather across shards  │
                    └────────────────────────────────┘
                                     │
                                     ▼
                             Object Storage
```

### 11.5 Shard assignment and rebalancing

Shard assignment formula:

```
shard_id = hash(time_bucket) % num_index_nodes
```

Rebalancing on scale-out:
1. New node joins cluster with empty state.
2. Coordinator updates shard map: `shard_id = hash(bucket) % (N+1)`.
3. New writes route to new assignment immediately.
4. Background migration copies affected warm buckets to new owner.
5. Old node drops migrated buckets after confirmation.

Key property: the current hot bucket may move on scale-out, but the next bucket will naturally land on the new node, balancing load over time.

### 11.6 Scale triggers and elastic scaling

LMQL supports bidirectional scaling: scale-up during high load and scale-down during low load.

#### Scale-out triggers

```yaml
scale_out:
  ingest_workers:    # Stage 1+
    - ingest_queue_depth > 1000
    - wal_flush_latency_p95_ms > 500
    - ingest_reject_rate > 0

  query_workers:     # Stage 2+
    - query_queue_depth > 100
    - query_p95_ms > slo_target * 0.8
    - query_timeout_rate > 1%

  index_shards:      # Stage 3
    - memory_percent > 80
    - index_lookup_p95_ms > 1000
    - query_p95_ms > 5000
```

#### Scale-in triggers

```yaml
scale_in:
  cooldown: 10m      # Wait after last scale event
  evaluation: 5m     # Metrics must be stable for this duration

  ingest_workers:
    - ingest_queue_depth < 200 for 5m
    - worker_cpu_percent < 30 for 5m
    - min_workers: 1  # Never scale below

  query_workers:
    - query_queue_depth < 20 for 5m
    - worker_cpu_percent < 30 for 5m
    - min_workers: 1

  index_shards:
    - memory_percent < 50 for 10m
    - can_fit_buckets_on_fewer_nodes: true
    - min_shards: 1  # Can return to single-node
```

#### Worker scaling procedures (Stage 1-2)

**Scale-up (add workers):**
```
1. Deploy new worker node:
   config set role = "ingest-worker"  # or "query-worker"
   config set coordinator.address = "<coordinator>:9100"
   lmstore start

2. Worker auto-registers with coordinator

3. Load balancer adds to rotation (health check passes)

4. Traffic automatically distributed to new worker

Time to effect: ~30 seconds
```

**Scale-down (remove workers):**
```
1. Mark worker for drain:
   lmstore admin drain-worker --address <worker>:9100 --timeout 60s
   # Stops accepting new work, completes in-flight

2. Wait for drain completion:
   # "worker drained" logged when complete

3. Remove from cluster:
   lmstore admin remove-worker --address <worker>:9100

4. Stop worker:
   lmstore stop

Safety: Never scale below min_workers; drain ensures no dropped requests
Time to effect: ~60-90 seconds
```

#### Shard scaling procedures (Stage 3)

**Scale-up (add shard):**
```
1. Deploy new shard node:
   config set role = "index-shard"
   config set coordinator.address = "<coordinator>:9100"
   lmstore start

2. Register with coordinator:
   lmstore admin add-shard --address <new-node>:9100
   # Coordinator assigns shard_id and bucket range

3. Enable dual-write for affected buckets:
   # Automatic: new writes go to both old and new owner

4. Migrate existing bucket data:
   lmstore admin migrate-buckets --to-shard <N> --background
   # Progress visible via: lmstore admin migration-status

5. Switch to new shard map:
   # Automatic when migration completes
   # "shard <N> active" logged

Time to effect: 5-30 minutes (depending on bucket data volume)
```

**Scale-down (remove shard):**
```
1. Check feasibility:
   lmstore admin check-shard-removal --shard <N>
   # Verifies remaining nodes can absorb buckets

2. Initiate shard drain:
   lmstore admin drain-shard --shard <N>
   # Migrates buckets to other shards
   # New writes route to new owners immediately

3. Wait for migration:
   lmstore admin migration-status --shard <N>
   # "shard <N> drained" when complete

4. Remove from cluster:
   lmstore admin remove-shard --shard <N>

5. Stop shard node:
   lmstore stop

Safety: Fails if remaining shards cannot absorb load
Time to effect: 10-60 minutes
```

#### Stage transitions (up and down)

```
                    Scale Up                     Scale Down
                    ────────                     ──────────
                         │                            │
  ┌──────────────────────┼────────────────────────────┼──────────────────────┐
  │                      │                            │                      │
  │    ┌─────────────────▼─────────────────┐          │                      │
  │    │          STAGE 3                  │          │                      │
  │    │     Sharded Index Nodes           │◀─────────┤                      │
  │    └─────────────────▲─────────────────┘          │                      │
  │                      │                            │                      │
  │    Trigger: index    │              Trigger: load fits in single node    │
  │    memory > 80%      │              AND want to reduce complexity        │
  │                      │                            │                      │
  │    ┌─────────────────┴─────────────────┐          │                      │
  │    │          STAGE 2                  │◀─────────┤                      │
  │    │     + Query Workers               │──────────┘                      │
  │    └─────────────────▲─────────────────┘                                 │
  │                      │                            │                      │
  │    Trigger: query    │              Trigger: query load fits on          │
  │    p95 > SLO         │              index node AND min latency not needed│
  │                      │                            │                      │
  │    ┌─────────────────┴─────────────────┐          │                      │
  │    │          STAGE 1                  │◀─────────┘                      │
  │    │     + Ingest Workers              │                                 │
  │    └─────────────────▲─────────────────┘                                 │
  │                      │                            │                      │
  │    Trigger: ingest   │              Trigger: ingest load fits on         │
  │    queue > threshold │              single node AND cost savings needed  │
  │                      │                            │                      │
  │    ┌─────────────────┴─────────────────┐          │                      │
  │    │          STAGE 0                  │──────────┘                      │
  │    │  Single Machine + Object Storage  │                                 │
  │    └───────────────────────────────────┘                                 │
  │                                                                          │
  └──────────────────────────────────────────────────────────────────────────┘

Stage transitions are operational decisions, not just failure recovery.
Scale down when load decreases to reduce cost.
```

#### Automated scaling policy (optional)

```yaml
autoscaling:
  enabled: true

  policy:
    # Worker autoscaling (within stage)
    workers:
      evaluation_interval: 30s
      scale_up_cooldown: 2m
      scale_down_cooldown: 10m

    # Stage transitions (manual approval recommended)
    stage_transitions:
      auto_scale_up: true    # Automatically move to higher stage
      auto_scale_down: false # Require manual approval to reduce stage

  notifications:
    - on: scale_event
      channel: ops-alerts
    - on: stage_transition_recommended
      channel: ops-alerts
```

### 11.7 Capacity planning

Memory allocation for a single 64GB index node:

```
Hot bf-tree (2 buckets = 12h):     24 GB (in-memory)
Warm bf-tree (26 buckets = 6.5d):  32 GB (SSD-backed)
sled + buffers:                     4 GB
Query working memory:               4 GB
────────────────────────────────────────
Total:                             64 GB
```

Capacity per index node (at 100 bytes/span average):
- Hot tier: ~200M spans indexed
- Warm tier: ~500M spans indexed (SSD-backed)

Scale-out threshold: ~150M hot spans OR p95 latency exceeds SLO.

### 11.8 Cross-shard query execution

For queries spanning multiple time buckets:

1. Coordinator receives query and extracts time range.
2. Coordinator computes affected buckets: `[b0, b1, b2, ...]`.
3. Coordinator computes shard set: `{hash(b) % N for b in buckets}`.
4. Coordinator fans out sub-queries to shard owners via `async-nng`.
5. Each shard executes locally and streams results.
6. Coordinator merges and aggregates results.
7. Results returned to client.

Optimization: queries touching a single bucket route to a single shard with no scatter-gather overhead.

### 11.9 Multi-tenant isolation

Index operations always include tenant prefix:

```
INSERT: key = "{tenant}:{bucket}:{trace_id}"
LOOKUP: prefix_scan("{tenant}:{bucket}:")
DELETE: prefix_delete("{tenant}:")  // tenant offboarding
```

Isolation guarantees:
1. No cross-tenant data leakage (prefix isolation).
2. Per-tenant query accounting (track scans per tenant).
3. Per-tenant rate limits enforced at coordinator.

Resource fairness:
1. Query admission control prevents large tenants from starving small tenants.
2. Per-tenant memory accounting enables priority-based eviction (future).

### 11.10 Stage transition procedures

Each transition MUST be reversible and support partial failure recovery.

#### Stage 0 initial setup

Prerequisites:
- Object storage bucket created and accessible (S3/GCS/MinIO)
- Credentials configured
- Local SSD with ~100GB for sled + bf-tree cache

Procedure:
```
1. Configure object storage:
   config set storage.mode = "object"
   config set storage.object.bucket = "<bucket>"
   config set storage.object.region = "<region>"

2. Initialize local state:
   lmstore init --data-dir /data/lmql
   # Creates sled database and bf-tree directories

3. Verify object storage connectivity:
   lmstore admin check object-storage
   # Tests read/write/delete permissions

4. Start service:
   lmstore start
   # Service is ready when "initialization complete" logged

5. Verify end-to-end:
   lmstore admin ingest-test --spans 100
   lmstore admin query-test
   # Confirms ingest → storage → query path works
```

Health check: `lmstore admin status` shows storage.mode = "object" and all checks passing.

#### Transition 0→1: Add ingest workers

Prerequisites:
- Stage 0 running and healthy
- Ingest worker nodes provisioned
- Network connectivity to index node via async-nng port 9100
- Object storage accessible from workers

Procedure:
```
1. Start index node in coordinator mode:
   config set role = "index-coordinator"
   lmstore restart

2. Deploy ingest workers:
   # On each ingest worker:
   config set role = "ingest-worker"
   config set coordinator.address = "<index-node>:9100"
   lmstore start

3. Verify worker registration:
   lmstore admin list-workers
   # Should show all ingest workers as "connected"

4. Shift traffic gradually:
   # Update load balancer weights
   # 10% → 50% → 100% to new ingest workers

5. Disable ingest on coordinator:
   config set coordinator.accept_ingest = false
   # All ingest now via workers
```

Rollback: Re-enable `coordinator.accept_ingest = true`, drain workers.

#### Transition 1→2: Add query workers

Prerequisites:
- Stage 1 running and healthy
- Query worker nodes provisioned
- Network connectivity to index node

Procedure:
```
1. Deploy query workers:
   # On each query worker:
   config set role = "query-worker"
   config set index.address = "<index-node>:9100"
   lmstore start

2. Verify worker registration:
   lmstore admin list-workers --type query
   # Should show all query workers as "ready"

3. Enable query routing:
   config set coordinator.route_queries = true
   # Coordinator fans out to query workers

4. Shift traffic gradually:
   # Monitor p95 latency during transition
   # Route 10% → 50% → 100% to workers

5. Disable local query execution:
   config set coordinator.local_query = false
```

Rollback: Re-enable `coordinator.local_query = true`, drain workers.

#### Transition 2→3: Shard index nodes

Prerequisites:
- Stage 2 running and healthy
- Additional index nodes provisioned
- Sufficient aggregate memory for all shards

Procedure:
```
1. Start new index nodes in shard mode:
   # On each new index node:
   config set role = "index-shard"
   config set coordinator.address = "<coordinator>:9100"
   config set shard.id = <N>  # assigned by coordinator
   lmstore start

2. Register shards with coordinator:
   lmstore admin add-shard --address <new-node>:9100
   # Coordinator assigns bucket ranges

3. Enable shard routing (dual-write):
   config set sharding.mode = "dual"
   # Writes go to old single node AND new shard

4. Migrate warm buckets:
   lmstore admin migrate-buckets --to-shard <N>
   # Background copy of bucket data
   # Progress: shows bucket IDs and transfer status

5. Verify shard data:
   lmstore admin verify-shard --shard <N>
   # Confirms all assigned buckets are complete

6. Switch to shard-only:
   config set sharding.mode = "sharded"
   # Coordinator routes by bucket hash

7. Decommission single-node index:
   lmstore admin drain-node --address <old-index>
   # Waits for in-flight queries to complete
   # Then removes from cluster
```

Rollback: `config set sharding.mode = "single"`, re-enable old index node.

### 11.11 Recovery procedures

#### Stage 0: Single machine + object storage recovery

All stages use object storage from the start. Local disk contains only sled (WAL + metadata) and bf-tree index cache.

```
┌─────────────────────────────────────────────────────────────────────────────┐
│ FAILURE: Process crash                                                      │
├─────────────────────────────────────────────────────────────────────────────┤
│ Recovery:                                                                   │
│   1. lmstore start                                                             │
│   2. WAL replay happens automatically from sled                             │
│   3. bf-tree rebuilds hot index from WAL + object storage segments          │
│   4. Service ready when "recovery complete" logged                          │
│                                                                             │
│ Data integrity: No data loss if WAL was persisted                           │
│ Time estimate: ~1-5 minutes depending on WAL size                           │
└─────────────────────────────────────────────────────────────────────────────┘

┌─────────────────────────────────────────────────────────────────────────────┐
│ FAILURE: Object storage unreachable                                         │
├─────────────────────────────────────────────────────────────────────────────┤
│ Behavior: System enters degraded mode                                       │
│                                                                             │
│ Automatic:                                                                  │
│   - Queries served from local bf-tree cache (hot/warm data only)            │
│   - Writes buffer locally in WAL (sled)                                     │
│   - Reconnection attempted every 30s                                        │
│   - Alert: "object storage unreachable" emitted                             │
│                                                                             │
│ On reconnection:                                                            │
│   - Buffered segments flushed to object storage                             │
│   - "object storage reconnected" logged                                     │
│                                                                             │
│ Manual intervention if prolonged (>1h):                                     │
│   1. lmstore admin status --storage                                            │
│   2. Check object storage health externally                                 │
│   3. If credentials expired: config reload                                  │
│   4. If WAL fills local disk: enable emergency gc                           │
│                                                                             │
│ Data integrity: No loss if reconnected before WAL exhausts disk             │
└─────────────────────────────────────────────────────────────────────────────┘

┌─────────────────────────────────────────────────────────────────────────────┐
│ FAILURE: sled corruption                                                    │
├─────────────────────────────────────────────────────────────────────────────┤
│ Symptoms: Startup fails with "sled integrity error"                         │
│                                                                             │
│ Recovery:                                                                   │
│   1. Stop lmql                                                              │
│   2. mv data/sled data/sled.corrupt                                         │
│   3. lmstore recover --from-object-storage                                     │
│      # Reconstructs sled state from object storage manifests                │
│   4. lmstore start                                                             │
│                                                                             │
│ Data loss: Uncommitted WAL entries (last few seconds)                       │
│ Time estimate: ~5-15 minutes depending on segment count                     │
└─────────────────────────────────────────────────────────────────────────────┘

┌─────────────────────────────────────────────────────────────────────────────┐
│ FAILURE: bf-tree corruption                                                 │
├─────────────────────────────────────────────────────────────────────────────┤
│ Symptoms: Query errors with "index integrity error"                         │
│                                                                             │
│ Recovery:                                                                   │
│   1. lmstore admin rebuild-index --from-object-storage --type all              │
│      # Rebuilds bf-tree from object storage segments (online, degraded)     │
│   2. Or for faster recovery:                                                │
│      lmstore admin rebuild-index --type trace_id --buckets hot                 │
│      # Rebuild only hot buckets first, then warm in background              │
│                                                                             │
│ Data loss: None (indexes derived from object storage segments)              │
│ Time estimate: ~10-30 minutes for hot, hours for full rebuild               │
└─────────────────────────────────────────────────────────────────────────────┘

┌─────────────────────────────────────────────────────────────────────────────┐
│ FAILURE: Local disk full                                                    │
├─────────────────────────────────────────────────────────────────────────────┤
│ Impact: WAL writes fail, ingest stops                                       │
│                                                                             │
│ Recovery:                                                                   │
│   1. lmstore admin gc-index-cache --aggressive                                 │
│      # Remove warm index cache (can rebuild from object storage)            │
│   2. lmstore admin wal-flush --force                                           │
│      # Force flush pending WAL to object storage                            │
│   3. lmstore admin wal-truncate                                                │
│      # Truncate flushed WAL entries                                         │
│                                                                             │
│ Prevention: Set storage.local_disk_alert_percent = 70                       │
│ Note: Segments are in object storage, so no segment gc needed locally       │
└─────────────────────────────────────────────────────────────────────────────┘

┌─────────────────────────────────────────────────────────────────────────────┐
│ FAILURE: Segment missing from object storage                                │
├─────────────────────────────────────────────────────────────────────────────┤
│ Symptoms: Query returns "segment not found" error                           │
│                                                                             │
│ Recovery:                                                                   │
│   1. lmstore admin verify-segments --check-object-storage                      │
│      # Identifies missing segments                                          │
│   2. lmstore admin rebuild-metadata --exclude-missing                          │
│      # Updates manifest to exclude lost segments                            │
│                                                                             │
│ Data loss: Data in lost segments is unrecoverable                           │
│ Prevention: Enable object storage versioning/replication                    │
└─────────────────────────────────────────────────────────────────────────────┘

┌─────────────────────────────────────────────────────────────────────────────┐
│ FAILURE: Complete local state loss (disk failure)                           │
├─────────────────────────────────────────────────────────────────────────────┤
│ Recovery:                                                                   │
│   1. Provision new disk                                                     │
│   2. lmstore init --data-dir /data/lmql                                        │
│   3. lmstore recover --from-object-storage                                     │
│      # Downloads manifests, rebuilds sled, rebuilds hot indexes             │
│   4. lmstore start                                                             │
│                                                                             │
│ Data loss: Uncommitted WAL entries only                                     │
│ Time estimate: 15-60 minutes depending on hot data volume                   │
│                                                                             │
│ Key insight: Object storage is source of truth; local state is rebuildable  │
└─────────────────────────────────────────────────────────────────────────────┘
```

#### Stage 1-2: Worker recovery

```
┌─────────────────────────────────────────────────────────────────────────────┐
│ FAILURE: Ingest worker crash                                                │
├─────────────────────────────────────────────────────────────────────────────┤
│ Behavior:                                                                   │
│   - Load balancer detects health check failure                              │
│   - Traffic routes to remaining workers                                     │
│   - Coordinator logs "worker disconnected"                                  │
│                                                                             │
│ Recovery:                                                                   │
│   1. lmstore start  # on crashed worker                                        │
│   2. Worker re-registers with coordinator automatically                     │
│   3. Load balancer adds back to rotation                                    │
│                                                                             │
│ Data loss: In-flight batches on crashed worker (retry from collector)       │
└─────────────────────────────────────────────────────────────────────────────┘

┌─────────────────────────────────────────────────────────────────────────────┐
│ FAILURE: Query worker crash                                                 │
├─────────────────────────────────────────────────────────────────────────────┤
│ Behavior:                                                                   │
│   - In-flight queries fail with "worker unavailable"                        │
│   - Coordinator removes from worker pool                                    │
│   - Subsequent queries route to healthy workers                             │
│                                                                             │
│ Recovery:                                                                   │
│   1. lmstore start  # on crashed worker                                        │
│   2. Automatic re-registration                                              │
│   3. No data loss (queries are stateless)                                   │
└─────────────────────────────────────────────────────────────────────────────┘

┌─────────────────────────────────────────────────────────────────────────────┐
│ FAILURE: Coordinator/Index node crash                                       │
├─────────────────────────────────────────────────────────────────────────────┤
│ Impact: All ingest and queries stop                                         │
│                                                                             │
│ Recovery:                                                                   │
│   1. lmstore start  # on coordinator                                           │
│   2. WAL replay from sled                                                   │
│   3. bf-tree hot index rebuild                                              │
│   4. Workers reconnect automatically                                        │
│   5. Service resumes                                                        │
│                                                                             │
│ Time estimate: 1-5 minutes                                                  │
│                                                                             │
│ For HA: Deploy Stage 3 (multiple index nodes provide redundancy)            │
└─────────────────────────────────────────────────────────────────────────────┘
```

#### Stage 3: Sharded recovery

```
┌─────────────────────────────────────────────────────────────────────────────┐
│ FAILURE: Single shard node crash                                            │
├─────────────────────────────────────────────────────────────────────────────┤
│ Behavior:                                                                   │
│   - Queries touching affected buckets fail                                  │
│   - Other buckets continue serving                                          │
│   - Coordinator marks shard as "unavailable"                                │
│                                                                             │
│ Recovery:                                                                   │
│   1. lmstore start  # on crashed shard                                         │
│   2. Shard rebuilds hot index from object storage                           │
│   3. Re-registers with coordinator                                          │
│   4. Full service restored                                                  │
│                                                                             │
│ Time estimate: 5-15 minutes depending on bucket count                       │
└─────────────────────────────────────────────────────────────────────────────┘

┌─────────────────────────────────────────────────────────────────────────────┐
│ FAILURE: Coordinator crash (Stage 3)                                        │
├─────────────────────────────────────────────────────────────────────────────┤
│ Impact: Query routing stops, shards continue buffering writes               │
│                                                                             │
│ Recovery:                                                                   │
│   1. lmstore start  # on coordinator                                           │
│   2. Shards reconnect and report status                                     │
│   3. Coordinator rebuilds shard map                                         │
│   4. Query routing resumes                                                  │
│                                                                             │
│ For HA: Run multiple coordinators with leader election (future)             │
└─────────────────────────────────────────────────────────────────────────────┘

┌─────────────────────────────────────────────────────────────────────────────┐
│ FAILURE: Shard data corruption                                              │
├─────────────────────────────────────────────────────────────────────────────┤
│ Recovery:                                                                   │
│   1. lmstore admin drain-shard --shard <N>                                     │
│      # Stops routing to this shard                                          │
│   2. rm -rf data/sled data/bf-tree  # on affected shard                     │
│   3. lmstore recover --from-object-storage                                     │
│      # Rebuilds all state from segments                                     │
│   4. lmstore admin enable-shard --shard <N>                                    │
│                                                                             │
│ Data loss: None (object storage is source of truth)                         │
│ Time estimate: 15-60 minutes depending on data volume                       │
└─────────────────────────────────────────────────────────────────────────────┘
```

### 11.12 Rollback procedures

All stage transitions support rollback within a rollback window.

#### Rollback 1→0: Remove ingest workers

```
1. config set coordinator.accept_ingest = true
   # Coordinator handles ingest again

2. Drain workers:
   lmstore admin drain-workers --type ingest --timeout 60s
   # Waits for in-flight batches

3. Stop workers:
   # On each worker: lmstore stop

4. config set role = "standalone"
   lmstore restart
```

#### Rollback 2→1: Remove query workers

```
1. config set coordinator.local_query = true
   # Coordinator executes queries locally

2. Drain workers:
   lmstore admin drain-workers --type query --timeout 30s

3. Stop workers:
   # On each worker: lmstore stop

4. Update load balancer to point to coordinator
```

#### Rollback 3→2: Unshard index

```
Precondition: Single node has sufficient memory for all buckets

1. Provision single large index node

2. config set sharding.mode = "dual"
   # Writes to both sharded and single

3. lmstore admin migrate-buckets --to-single --all
   # Copy all buckets to single node

4. config set sharding.mode = "single"
   # Route all traffic to single node

5. Drain shards:
   lmstore admin drain-shard --all

6. Stop shard nodes

Rollback window: Must complete before data volume exceeds single-node capacity
```

### 11.13 Health checks and monitoring

Each stage requires specific health checks:

```yaml
stage_0:  # Single machine + object storage
  health_checks:
    - sled_writable: "lmstore admin check sled"
    - bf_tree_healthy: "lmstore admin check index"
    - object_storage_reachable: "lmstore admin check object-storage"
    - local_disk_space: "df -h data/"
  alerts:
    - object_storage_unreachable
    - local_disk_usage > 80%
    - wal_replay_time > 5m
    - segment_flush_lag > 5m

stage_1:  # + Ingest workers
  health_checks:
    - worker_count: "lmstore admin list-workers --type ingest | wc -l"
    - worker_health: "lmstore admin check workers --type ingest"
    - ingest_throughput: "lmstore admin metrics ingest_rate"
  alerts:
    - connected_ingest_workers < min_workers
    - ingest_queue_depth > 1000
    - worker_error_rate > 1%

stage_2:  # + Query workers
  health_checks:
    - query_worker_count: "lmstore admin list-workers --type query | wc -l"
    - query_latency: "lmstore admin metrics query_p95"
    - query_throughput: "lmstore admin metrics query_qps"
  alerts:
    - connected_query_workers < min_workers
    - query_p95 > slo_target
    - query_error_rate > 1%

stage_3:  # Sharded index
  health_checks:
    - shard_health: "lmstore admin check shards"
    - bucket_coverage: "lmstore admin verify-bucket-coverage"
    - shard_balance: "lmstore admin metrics shard_distribution"
  alerts:
    - shard_unavailable
    - bucket_coverage < 100%
    - cross_shard_latency > 100ms
    - shard_imbalance > 20%
```
