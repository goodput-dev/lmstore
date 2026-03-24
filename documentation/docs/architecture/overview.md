# Architecture Overview

LMQL is designed as a scalable, distributed trace analytics system that can grow from a single machine to a fully sharded cluster.

## System Topology

```
                    ┌─────────────────────────────────────┐
                    │         OTLP Collectors             │
                    │   (gRPC :4317 / HTTP :4318)         │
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

- **OTLP/gRPC** (port 4317): High-performance binary protocol
- **OTLP/HTTP** (port 4318): JSON-based protocol for compatibility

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

### 6. Query Execution Tier

Pipeline for query processing:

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

LMQL uses a tiered storage model for optimal performance and cost:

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

LMQL supports progressive scale-out without architectural changes:

| Stage | Configuration | Trigger |
|-------|---------------|---------|
| 0 | Single machine + object storage | Initial deployment |
| 1 | + Ingest workers | Ingest queue depth |
| 2 | + Query workers | Query latency SLO |
| 3 | Sharded index nodes | Memory pressure |

See [Storage](storage.md) and [Query Engine](query-engine.md) for detailed architecture.
