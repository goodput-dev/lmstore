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

Segments are immutable [Vortex](https://vortex.dev/) files (segment format v2, extension `.vortex`). Each file holds the spans of exactly one project, one row per span. The full schema, design rationale and compatibility rules are in `docs/segment-format-v2.md` in the repository.

Each segment contains:

- **Columnar span fields**: ids (stored as unsigned 64-bit integers: the trace id as two halves, span and parent span ids as one each), name, kind, status, nanosecond timestamps, duration, service, typed GenAI columns (`gen_ai_request_model`, token counts, ...), attribute and resource-attribute lists, events and links
- **Media references, not media**: a per-span `modality` column and a `media` list column. The bytes live in content-addressed blobs (`blobs/{project_hash}/{sha256}`)
- **Per-chunk statistics**: Vortex zone maps (min/max, null counts) used to prune chunks during filtered scans
- **Adaptive encodings**: a sampling (BtrBlocks-style) compressor picks encodings per column chunk, such as dictionary, run-end, frame-of-reference with FastLanes bit-packing, FSST for strings and ALP for floats
- **Integrity metadata**: a metadata segment (`lmql.segment`) with the segment id, time bounds, project, column stats, a semantic checksum and a content checksum over every field. Corruption is reported as an error, never as wrong data

### Segment Layout

```
┌────────────────────────────────────┐
│   Data segments (column chunks)    │
│  trace_id_hi/lo | span_id | ...    │  <- ranged reads fetch only the
│  start_time_ns | duration_ns | ... │     columns/chunks a scan needs
│  attributes (list<struct>) | ...   │
├────────────────────────────────────┤
│   Zone maps (per-chunk statistics) │
├────────────────────────────────────┤
│   Metadata segment "lmql.segment"  │
│  - format_version = 2, id, project │
│  - time bounds, stats, checksums   │
├────────────────────────────────────┤
│   Footer: layout + dtype           │
│   Postscript + "VTXF" magic        │
└────────────────────────────────────┘
```

A reader fetches the file tail (postscript and footer), then only the byte ranges of the projected columns in chunks that can match the filter. Queries push down a column projection and filters on start/end time and duration ranges, project, span name, service, status (including negation), GenAI request/response model, token-count ranges and trace id; the query's own filter still runs afterwards, so pushdown never changes results. `EXPLAIN` shows the pushed filters. Before opening files, scans also skip segments using per-segment stats kept in the manifest (time range, services, names, models, status codes) and, for trace-id lookups, the trace index.

Legacy segments in format v1 (`.seg`, a single rkyv blob, millisecond timestamps) remain readable. Compaction always writes v2, and `lmstore storage migrate` rewrites any remaining v1 segments.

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
bucket/
├── manifests/
│   ├── CURRENT                       # Pointer to latest manifest version
│   └── v0000000042.manifest          # Snapshot manifests (rkyv, format v2)
├── segments/
│   └── {project_hash}/               # first 8 bytes of sha256(project), hex
│       └── YYYY/MM/DD/
│           └── {segment_uuid}.vortex
├── blobs/
│   └── {project_hash}/{sha256}       # media payloads, content addressed
├── archive/                          # retention: archived segments and blobs
│   ├── segments/{project_hash}/...
│   └── blobs/{project_hash}/...
├── _pins/{blob_key}/{trace}{span}    # blobs of spans not yet in a segment
├── _leases/maintenance/{generation}  # who runs maintenance right now
├── _gc/trash/                        # blobs being collected (restored if pinned)
├── _journal/index/{id}.json          # index journal of in-flight lifecycle commits
└── wal/                              # distributed hot WAL (if enabled)
```

Project names never appear in object keys. Because every segment and blob of a project shares one prefix, archival and tenant deletion are prefix moves and deletes.

### Tiers and Retention

The manifest records a tier per segment: `hot` (queried by default) or `archive` (moved under `archive/`, optionally to a colder storage class such as `GLACIER_IR`; queries include it only when they opt in).

A retention policy has `hot_days`, `archive_days` and `delete_after_days`, with a default and per-project overrides. `lmstore storage retention apply [--dry-run]` archives and deletes segments accordingly, and moves or deletes the media blobs those segments referenced. Blobs still referenced by a remaining segment are kept. Every action is listed in an audit report.

Each run also garbage-collects media blobs: any blob under a project's blob prefix (hot or archived) that no live segment references, that no pin protects, and that is older than a grace period (24 hours by default) is deleted. Ingest pins a blob before uploading it for a span and removes the pin once the span's segment is committed, so a blob referenced only by a span still in a WAL, on any replica and however long ago, is never collected; a pin that appears while a blob is being deleted makes GC restore it. `lmstore storage gc-blobs [--dry-run] [--grace-hours N] [--project P]` runs this on its own.

`lmstore storage delete-project <project> [--dry-run]` removes a project's segments (both tiers), manifest entries, blobs and index entries.

Compaction, migration, retention and project deletion keep the trace, partition, duration and text indexes in step with the manifest through a small journal written next to the data. If a process stops mid-commit, the next compaction run repairs the indexes, or run `lmstore storage repair-indexes`.

### Manifest Protocol

1. Segment files are immutable once written
2. Metadata commits are snapshot-based (new manifest per commit)
3. A commit creates the next version with a conditional put; a writer that loses the race reloads and reapplies its change, so several writers (replicas, the CLI, maintenance) can commit safely
4. Readers consume a stable snapshot for query lifetime
5. Garbage collection only removes unreachable files

### Integrity

Every segment file carries a CRC32 per written byte range. Full decodes check the whole file; projected and filtered scans check each range they fetch. A mismatch fails the read with a segment-corruption error naming the file, the same as a failed full decode.

### Maintenance

The server runs maintenance on a schedule (`[maintenance]` in the config, every 5 minutes by default): compaction (keeping the indexes in step), index-journal recovery, retention (when `retention_policy` points to a policy file), blob garbage collection and trace-index backfill (indexing segments the trace index does not cover yet). A lease object in storage makes sure only one process in a deployment runs maintenance at a time, however many replicas share the bucket.

The `lmstore storage` commands (`verify`, `migrate`, `retention apply`, `delete-project`, `gc-blobs`, `repair-indexes`, `backfill-trace-index`, `compact`) go through the running server's admin API (`--server`, default `http://localhost:8080`, or `LMQL_SERVER`; `--api-key`/`LMQL_API_KEY` when the API requires one). With no server reachable they open the data directory directly; if another process holds it, mutating commands stop with an error instead of racing it. `--offline` skips the server.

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
   (inline media above 64 KiB was already moved to blob storage at ingest)
2. When threshold reached (size or time):
   a. Split by project (one segment per project)
   b. Sort by (project, start_time)
   c. Encode as a Vortex file (adaptive columnar encodings + zone maps)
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

1. Identify small segments in same partition (time bucket, project, tier)
2. Read (v1 or v2) and merge into larger segment, one per project
3. Write new segment to object storage (always format v2)
4. Update manifest atomically
5. Schedule old segments for garbage collection

### Compaction Triggers

- Segment count per partition exceeds threshold
- Average segment size below target
- The server's maintenance schedule, or `lmstore storage compact`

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
1. lmstore start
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
2. lmstore init --data-dir /data/lmql
3. lmstore recover --from-object-storage
   # Downloads manifests, rebuilds indexes
4. lmstore start

Time estimate: 15-60 minutes
```

Key insight: Object storage is source of truth; local state is rebuildable.
