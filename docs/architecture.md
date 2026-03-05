# LMQL Architecture Specification

## 1. Topology

1. Collector ingest tier
2. Write path (WAL + segment builder)
3. Object storage (immutable segments)
4. Hot metadata/index tier
5. Query planner/executor tier

## 1.1 Required component mapping

1. `bf-tree` powers hot mutable indexes for trace and attribute candidate retrieval.
2. `sled` stores node-local durable operational metadata, WAL buffers, and recovery pointers.
3. `rkyv` encodes internal records for low-overhead read paths (index payloads, manifests, cache entries).
4. `async-nng` carries distributed control and data-plane messages between coordinator and workers.

## 2. Ingestion model

### 2.1 Inputs

- OTLP/gRPC and OTLP/HTTP from collectors.
- Collector pipelines use receivers, processors, and exporters.

### 2.2 Contract

- Ingest API returns success, partial success, or failure with explicit rejection counts.
- Accepted data is acknowledged only after durable staging in object-storage-backed ingest state (or an explicitly configured equivalent durability policy).

### 2.3 Normalization

- Validate and normalize trace IDs/span IDs.
- Preserve OpenTelemetry span fields and attribute scopes.
- Attach tenant/project routing keys.

## 3. Storage model

### 3.1 Segment format

Each immutable segment contains:
- columnar span/resource/trace fields,
- nested payload sidecars for large blobs,
- per-column statistics,
- optional bloom filters/page-level indexes,
- integrity metadata and version markers.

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

## 8. Dual query surface (BTQL-inspired)

LMQL MUST support:
1. SQL query mode.
2. LMQL pipeline mode.
3. Parser mode auto-detection at API boundary with explicit override.

LMQL pipelines MAY compile selected stages to SQL + table functions internally, while preserving LMQL-only structural semantics in custom operators.

## 9. Reference execution flow

1. Collector sends OTLP batches.
2. Ingest gateway validates, routes by tenant/project, appends WAL state in `sled`, and stages accepted data durably in object-storage-backed ingest state.
3. Segment builder serializes internal records with `rkyv` and flushes immutable segment files to object storage.
4. Indexer updates `bf-tree` hot indexes and publishes a new snapshot manifest.
5. Query planner resolves snapshot and generates optimized physical plan with index-first candidate generation.
6. Executor uses `async-nng` for distributed operator execution, targeted reads, and streaming results.

## 10. Cost and scaling model

1. Keep control plane and minimal ingest/query capacity always on.
2. Scale query workers and ingest workers horizontally based on queue depth, ingest rate, and query concurrency.
3. Prefer scale-to-zero for optional/background workers where operationally acceptable.
4. Use object storage as the durability anchor to avoid requiring large persistent server fleets.
