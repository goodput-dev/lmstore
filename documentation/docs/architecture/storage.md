# LMStore Storage Architecture

LMStore uses a tiered storage architecture with object storage as the source of truth. This document describes how LMStore stores and retrieves trace data for LMQL queries.

## Storage Model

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

## Segment Format

Each immutable segment contains:

- **Columnar span/resource/trace fields**: Efficient compression and scanning
- **Nested payload sidecars**: Large blobs stored separately
- **Per-column statistics**: Min/max values for pruning
- **Bloom filters**: Optional per-column filters
- **Page-level indexes**: Skip scanning for selective queries
- **Integrity metadata**: Checksums and version markers

### Segment Layout

```
┌────────────────────────────────────┐
│           Segment Header           │
│  - Version, flags, row count       │
│  - Column offsets and types        │
├────────────────────────────────────┤
│         Column: span_id            │
│  - Compressed data pages           │
│  - Page index                      │
├────────────────────────────────────┤
│        Column: trace_id            │
│  - Compressed data pages           │
│  - Page index                      │
├────────────────────────────────────┤
│       Column: start_time           │
│  - Compressed data pages           │
│  - Statistics (min, max)           │
├────────────────────────────────────┤
│       Column: duration_ms          │
│  - Compressed data pages           │
│  - Statistics (min, max)           │
├────────────────────────────────────┤
│         Column: name               │
│  - Dictionary encoded              │
│  - Bloom filter                    │
├────────────────────────────────────┤
│       Column: attributes           │
│  - Nested structure                │
│  - Per-key bloom filters           │
├────────────────────────────────────┤
│           Footer                   │
│  - Column metadata                 │
│  - Checksum                        │
└────────────────────────────────────┘
```

## Partitioning

### Partition Keys

Required partition keys:
- **Tenant ID**: Multi-tenant isolation
- **Time bucket**: 6-hour granularity

```
floor(span.timestamp / 6h)

Example buckets for tenant "acme":
  acme:2024-01-15T00  (00:00-06:00)
  acme:2024-01-15T06  (06:00-12:00)
  acme:2024-01-15T12  (12:00-18:00)
  acme:2024-01-15T18  (18:00-24:00)
```

### Recommended Clustering

Additional clustering dimensions:
- Service name
- Trace root operation

## Object Storage

Object storage is the source of truth for persisted telemetry.

### Supported Backends

- Amazon S3
- Google Cloud Storage
- Azure Blob Storage
- MinIO (S3-compatible)
- Local filesystem (development)

### Object Layout

```
s3://bucket/
├── manifests/
│   ├── current                    # Pointer to latest manifest
│   ├── manifest-00001.json        # Snapshot manifests
│   └── manifest-00002.json
├── segments/
│   ├── tenant-a/
│   │   ├── 2024-01-15T00/
│   │   │   ├── seg-0001.parquet
│   │   │   └── seg-0002.parquet
│   │   └── 2024-01-15T06/
│   │       └── seg-0003.parquet
│   └── tenant-b/
│       └── ...
└── wal/
    └── pending/                   # Staged but not yet committed
```

### Manifest Protocol

1. Segment files are immutable once written
2. Metadata commits are snapshot-based (new manifest per commit)
3. Readers consume a stable snapshot for query lifetime
4. Garbage collection only removes unreachable files

## Index Structure

### bf-tree Indexes

All hot mutable indexes use bf-tree with tenant-prefixed keys:

```
trace_id index:    <tenant>:<time_bucket>:<trace_id> → segment_locs
attribute index:   <tenant>:<time_bucket>:<attr_key>:<attr_value> → span_ids
numeric index:     <tenant>:<time_bucket>:<field>:<value> → span_ids
```

Benefits:
1. Single bf-tree instance serves all tenants
2. Prefix scan isolates tenant data
3. Time bucket prefix enables temporal pruning

### Index Types

| Index | Purpose | Hot Tier | Warm Tier |
|-------|---------|----------|-----------|
| trace_id | Point lookups | Yes | Yes |
| time_range | Temporal filtering | Yes | Yes |
| attribute | Field value filtering | Yes | Selective |
| numeric | Range queries | Yes | No |

## Write Path

### WAL (Write-Ahead Log)

```
1. Ingest gateway receives OTLP batch
2. Validate and normalize spans
3. Write to sled WAL with sequence number
4. Return acknowledgment to collector
5. Background flush to segment builder
```

### Segment Building

```
1. Segment builder collects spans from WAL
2. When threshold reached (size or time):
   a. Sort by partition key
   b. Encode columns with compression
   c. Generate statistics and bloom filters
3. Write segment to object storage
4. Update manifest (atomic commit)
5. Update bf-tree indexes
6. Truncate WAL entries
```

### Durability Guarantee

Data is acknowledged only after:
- WAL entry persisted to sled
- sled state mirrored to object storage staging area

## Compaction

Background compaction maintains optimal segment sizes:

1. Identify small segments in same partition
2. Read and merge into larger segment
3. Write new segment to object storage
4. Update manifest atomically
5. Schedule old segments for garbage collection

### Compaction Triggers

- Segment count per partition exceeds threshold
- Average segment size below target
- Scheduled maintenance window

## Capacity Planning

Memory allocation for a 64GB index node:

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

## Recovery

### Process Crash Recovery

```
1. lmql start
2. WAL replay from sled (automatic)
3. bf-tree rebuilds hot index from WAL + segments
4. Service ready when "recovery complete" logged

Time estimate: ~1-5 minutes
```

### Object Storage Failure

System enters degraded mode:
- Queries served from local bf-tree cache
- Writes buffer locally in WAL
- Reconnection attempted every 30s

### Full State Loss

```
1. Provision new disk
2. lmql init --data-dir /data/lmql
3. lmql recover --from-object-storage
   # Downloads manifests, rebuilds indexes
4. lmql start

Time estimate: 15-60 minutes
```

Key insight: Object storage is source of truth; local state is rebuildable.
