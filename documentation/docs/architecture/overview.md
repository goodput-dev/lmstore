# LMStore Architecture

LMStore is the storage and server engine that executes LMQL queries. It is designed as a scalable, distributed trace analytics system that can grow from a single machine to a fully sharded cluster.

## LMQL vs LMStore

| Component | Purpose |
|-----------|---------|
| **LMQL** | Query language: syntax, operators, type system, semantics |
| **LMStore** | Storage engine: ingestion, storage, query execution, distribution |

LMStore implements the LMQL query engine and provides all the infrastructure for storing and retrieving trace data.

## System Topology

```
                    ┌─────────────────────────────────────┐
                    │         OTLP Collectors             │
                    │   (OTLP gRPC :4317)                 │
                    └─────────────────┬───────────────────┘
                                      │
                    ┌─────────────────▼───────────────────┐
                    │         Ingest Tier                 │
                    │  - Validation & normalization       │
                    │  - Tenant/project routing           │
                    │  - WAL staging                      │
                    └─────────────────┬───────────────────┘
                                      │
        ┌─────────────────────────────┼─────────────────────────────┐
        │                             │                             │
        ▼                             ▼                             ▼
┌───────────────┐           ┌─────────────────┐           ┌─────────────────┐
│  bf-tree      │           │     sled        │           │ Object Storage  │
│  Hot Index    │           │  WAL + Metadata │           │   Segments      │
└───────────────┘           └─────────────────┘           └─────────────────┘
        │                             │                             │
        └─────────────────────────────┼─────────────────────────────┘
                                      │
                    ┌─────────────────▼───────────────────┐
                    │         Query Tier                  │
                    │  - Parse & type-check               │
                    │  - Optimize & plan                  │
                    │  - Execute & stream results         │
                    └─────────────────┬───────────────────┘
                                      │
                    ┌─────────────────▼───────────────────┐
                    │         REST API (:8080)            │
                    └─────────────────────────────────────┘
```

## Core Components

### 1. Collector Ingest Tier

Receives telemetry data via OTLP protocol:

- **OTLP/gRPC** (port 4317): traces, logs and metrics
- **OTLP/HTTP** (port 4318): `/v1/traces`, `/v1/logs`, `/v1/metrics` (protobuf or JSON, optionally gzip)

Logs and metrics are stored as `events` and `metrics` records, with their own
segments and manifests under `records/<kind>/`.

The ingest tier:
- Validates trace IDs and span IDs
- Normalizes OpenTelemetry span fields
- Routes data by tenant/project keys
- Stages data durably before acknowledgment

### 2. Write Path

```
Ingest → WAL (sled) → Segment Builder → Object Storage
                            │
                            └─→ Index Update (bf-tree)
```

1. Incoming spans are written to the Write-Ahead Log (WAL)
2. Segment builder batches spans into immutable columnar segments
3. Segments are flushed to object storage
4. Indexes are updated after successful commit

### 3. Hot Index Tier (bf-tree)

The bf-tree provides fast mutable indexes for:

- `trace_id → segment locations`: Point lookups by trace
- Time-range partition index: Temporal pruning
- Attribute inverted index: High-value field filtering
- Numeric range index: Latency/cost/score filtering

### 4. Metadata Store (sled)

Local embedded storage for:

- WAL buffers and recovery pointers
- Segment manifest metadata
- Operational state and configuration

### 5. Object Storage

Source of truth for persisted telemetry:

- Immutable segment files (columnar format)
- Manifest snapshots for consistent reads
- Supports S3, GCS, MinIO, and local filesystem

### 6. LMQL Query Execution Tier

LMStore executes LMQL queries through this pipeline:

1. **Parse**: Tokenize and build AST
2. **Bind & Type-check**: Resolve names, validate types
3. **Logical Plan**: Build operator tree
4. **Optimize**: Predicate pushdown, column pruning
5. **Physical Plan**: Choose execution strategy
6. **Execute**: Run operators, stream results

## Data Flow

### Ingest Flow

```
1. Collector sends OTLP batch
2. Gateway validates and routes by tenant
3. WAL entry written to sled
4. Acknowledgment returned to collector
5. Background: Segment builder creates segment
6. Segment flushed to object storage
7. Manifest updated, indexes refreshed
8. WAL entry truncated
```

### Query Flow

```
1. Client submits query via REST API
2. Parser produces AST
3. Type checker validates query
4. Planner generates optimized plan
5. Executor reads from indexes + segments
6. Results streamed back to client
```

## Storage Tiers

LMStore uses a tiered storage model for optimal performance and cost:

| Tier | Time Range | Storage | Index | Target Latency |
|------|------------|---------|-------|----------------|
| **Hot** | 0-12h | RAM | Full bf-tree | p95 < 1s |
| **Warm** | 12h-7d | SSD | Selective index | p95 < 5s |
| **Cold** | >7d | Object storage | Bloom filters | p95 < 15s |

## Multi-Tenancy

Every operation executes in an authenticated tenant context:

- Tenant filters enforced before query planning
- Index keys prefixed with tenant ID
- Per-tenant rate limits and quotas
- No cross-tenant data leakage

## Reliability

### Durability Guarantees

- No data loss after successful ingest acknowledgment
- Segment writes are atomic (manifest commit)
- Recovery replays uncommitted WAL idempotently

### Backpressure

- Queue-depth-based admission control
- Explicit rejection with partial success responses
- Observable metrics for capacity planning

## Scalability

LMStore supports progressive scale-out without architectural changes:

| Stage | Configuration | Trigger |
|-------|---------------|---------|
| 0 | Single machine + object storage | Initial deployment |
| 1 | + Ingest workers | Ingest queue depth |
| 2 | + Query workers | Query latency SLO |
| 3 | Sharded index nodes | Memory pressure |

## Distributed Architecture

For high-throughput production deployments, LMStore supports a fully distributed architecture with independent scaling of ingest and query capacity.

### Distributed Topology

```
┌─────────────────────────────────────────────────────────────────┐
│                     Load Balancer (OTLP)                        │
└──────────────────────────┬──────────────────────────────────────┘
                           │
         ┌─────────────────┼─────────────────┐
         │                 │                 │
         ▼                 ▼                 ▼
   ┌───────────┐     ┌───────────┐     ┌───────────┐
   │  Ingest   │     │  Ingest   │     │  Ingest   │
   │  Node 1   │     │  Node 2   │     │  Node N   │  ← ingest_only mode
   └─────┬─────┘     └─────┬─────┘     └─────┬─────┘
         │                 │                 │
         └─────────────────┼─────────────────┘
                           │
              ┌────────────┴────────────┐
              │                         │
       ┌──────▼──────┐          ┌───────▼───────┐
       │    Redis    │          │      S3       │
       │ (metadata)  │          │  (WAL+Segs)   │
       └──────┬──────┘          └───────┬───────┘
              │                         │
              └────────────┬────────────┘
                           │
         ┌─────────────────┼─────────────────┐
         │                 │                 │
         ▼                 ▼                 ▼
   ┌───────────┐     ┌───────────┐     ┌───────────┐
   │  Query    │     │  Query    │     │  Query    │  ← query_only mode
   │  Node 1   │     │  Node 2   │     │  Node M   │
   └───────────┘     └───────────┘     └───────────┘
         ▲                 ▲                 ▲
         │                 │                 │
         └─────────────────┴─────────────────┘
                     Load Balancer (HTTP)
```

### Node Modes

LMStore supports three node modes for flexible deployment:

| Mode | OTLP Receiver | HTTP API | Use Case |
|------|---------------|----------|----------|
| `full` | Yes | Yes | Single-node or small deployments |
| `ingest_only` | Yes | No | Dedicated ingest nodes for write scaling |
| `query_only` | No | Yes | Dedicated query nodes for read scaling |

### Hot WAL Architecture

The distributed architecture uses a Hot Write-Ahead Log (WAL) stored in S3 for sub-second query visibility:

```
┌─────────────────┐     ┌─────────────────┐
│  Ingest Node    │     │  Ingest Node    │
│  (Buffer)       │     │  (Buffer)       │
└────────┬────────┘     └────────┬────────┘
         │                       │
         │ flush (100ms)         │ flush (100ms)
         ▼                       ▼
    ┌─────────────────────────────────┐
    │            S3 Bucket            │
    │  hot-wal/                       │
    │    node-1/                      │
    │      1679000100000.wal          │
    │      1679000200000.wal          │
    │    node-2/                      │
    │      1679000150000.wal          │
    │  segments/                      │
    │    segment_00001.seg            │
    └─────────────────────────────────┘
         │
         │ Redis: WAL file registry
         ▼
    ┌─────────────────┐
    │  Query Node     │
    │  (scatter-      │
    │   gather read)  │
    └─────────────────┘
```

**Key characteristics:**

- **Sub-second visibility**: Spans are queryable within 100-200ms of ingestion
- **Hot window**: WAL files are retained for 30 seconds (configurable) before compaction
- **No coordination required**: Ingest nodes write independently; query nodes discover files via Redis

### Scatter-Gather Query Model

Query nodes use a scatter-gather pattern to query both hot WAL files and cold segments:

1. **Discover**: Query node fetches active WAL file list from Redis
2. **Scatter**: Parallel reads from all WAL files + relevant segments
3. **Merge**: Results merged and sorted by timestamp
4. **Gather**: Final result set streamed to client

This architecture enables:

- **Linear read scaling**: Add query nodes for more query throughput
- **Linear write scaling**: Add ingest nodes for more ingest throughput
- **Independent scaling**: Scale reads and writes independently
- **No cross-node coordination**: Nodes operate independently using S3 as shared state

### Compaction

Background compaction converts hot WAL files into cold segments:

1. WAL files older than `hot_window` are eligible
2. Leader election via Redis ensures single compactor
3. WAL files merged into columnar segments
4. Segments written to S3, manifest updated
5. Compacted WAL files deleted

See [Distributed Deployment Guide](../guides/distributed-deployment.md) for deployment instructions.

See [Storage](storage.md) and [Query Engine](query-engine.md) for detailed architecture.
