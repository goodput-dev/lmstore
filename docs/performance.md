# LMStore Performance Specification

## 1. Objectives

LMQL performance targets must be predictable and inspectable.

## 2. SLOs

### 2.1 Query latency SLOs

For representative production datasets per tenant:

1. Indexed point/trace lookup (24h window): p95 <= 1s
2. Selective filtered search (24h window): p95 <= 5s
3. Aggregated service-level query (7d window): p95 <= 15s

### 2.2 Ingest SLOs

1. No silent drop after accepted ingest response.
2. Backpressure before overload-induced data loss.
3. Durable commit latency tracked at p50/p95.

### 2.3 Cost and elasticity SLOs

1. Baseline deployment MUST run with a small always-on footprint.
2. Query/ingest scale-out latency and scale-in stabilization time MUST be measured and reported.
3. Cost-per-ingested-span and cost-per-query-class metrics MUST be tracked.

## 3. Query classes

1. Q1: Trace-by-ID retrieval
2. Q2: Selective span filter + top-N traces
3. Q3: Structural/temporal pattern match
4. Q4: Aggregation and percentile over trace summaries
5. Q5: Streaming alert query with hopping windows

All benchmarks and regressions MUST report results by class.

## 4. Optimization requirements

### 4.1 Pushdown

Engine MUST push down:
- conjunction predicates,
- projected columns,
- time-range filters.

Implementation (segment format v2): `ScanPushdown` pushes a core-column projection and conjunctive filters on start/end time lower bounds, project, span name, service name and status (ok/unset) into the Vortex scan; `EXPLAIN` prints them as `pushdown=[...]`. The Filter operator still runs, so pushdown only narrows the input, and an equivalence test compares results with pushdown on and off. See [segment-format-v2.md](segment-format-v2.md) §3 for the exact rules.

### 4.2 Scope-aware filtering

Scope-qualified fields must map directly to physical columns when available.

v2 maps `span.name`, `span.kind`, `span.status`, `span.start_time`, `span.end_time`, `span.duration_*`, `span.project` and `span.resource.service.name` to physical columns.

### 4.3 Dedicated columns

Frequently queried scoped attributes SHOULD use dedicated physical columns.

v2 has dedicated columns for `gen_ai.request.model`, `gen_ai.response.model`, `gen_ai.usage.input_tokens`, `gen_ai.usage.output_tokens`, `error.message`, `service.name`, and the derived media `modality`. Values move out of the generic attribute lists, so they are stored once.

### 4.4 Scan minimization

Planner MUST prioritize plans that minimize bytes scanned, not just rows returned.

v2 segments are read with ranged requests: the file tail, then only the byte ranges of projected columns in chunks whose zone maps can match. Archived segments are skipped unless the query opts in, and one project per segment lets project filters skip whole objects using the manifest.

### 4.5 Cost model inputs

Cost estimation SHOULD include:
- per-column selectivity statistics,
- partition cardinality and segment size,
- index posting cardinalities,
- expected object-store round trips.

### 4.6 Mandatory stack performance responsibilities

1. `bf-tree`: candidate generation and hot index probes MUST stay on the low-latency path for selective predicates.
2. `sled`: metadata/WAL reads and writes MUST not become the dominant share of end-to-end query latency.
3. `rkyv`: decode overhead for indexed payloads (WAL, manifest, index entries) SHOULD remain negligible relative to remote/object-store read time.
4. `vortex` (segments): projected, filtered scans SHOULD fetch only the columns and chunks they need; §4.7 records measured sizes and costs.
5. `async-nng`: coordinator/worker transport overhead MUST be visible in profile output and bounded in benchmark runs.

### 4.7 Segment format measurements

`cargo bench -p lmql-bench --bench storage` (criterion, warm-up 1 s, measurement 5 s), 10,000 datagen spans in one project (3-10 attributes each, events, half with GenAI model/token attributes). Run on an Intel i9-12950HX (24 threads), rustc 1.97.1, with release profile overrides `CARGO_PROFILE_RELEASE_LTO=thin CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16` (the workspace default is fat LTO with 1 codegen unit). The S3 rows use a local MinIO container (`LMQL_S3_ENDPOINT`, `LMQL_S3_BUCKET`, `LMQL_S3_ACCESS_KEY`, `LMQL_S3_SECRET_KEY`; the MinIO benches skip without them).

This run (December 2026) was made on the quietest machine available: load average 5-8 on 24 hardware threads from unrelated processes (an earlier run in this section was made under a load average of about 40). Two runs of the scan group agree within 6%.

| | v1 (rkyv) | v2 (Vortex) | v2 without checksums | Parquet (zstd, reference) |
|---|---|---|---|---|
| Size | 6,161,376 B | 829,655 B | 824,311 B | 903,914 B |
| Encode (median) | 10.2 ms | 61.8 ms | 62.6 ms | 27.6 ms |
| Full decode to spans (median) | 12.0 ms | 21.9 ms | 22.1 ms | 15.5 ms |
| Filtered, projected scan, in memory | 12.4-12.9 ms | 0.72-0.75 ms | 0.65-0.69 ms | 1.95-2.20 ms |
| Same scan, ranged reads from an in-memory object store (size from a `size` call) | | 0.77-0.78 ms | | |
| Same scan, ranged reads, size and footer checksum from the manifest | | 0.81 ms | 0.79 ms | |
| Same scan against MinIO (ranged reads over HTTP) | | 4.04-4.23 ms | 3.09-3.25 ms | |

S3 primitives against the same MinIO: put 1 KB 5.7 ms, put 1 MB 12.1 ms, get 1 KB 0.49 ms, get 1 MB 1.24 ms, list of 100 objects 2.5 ms.

**What checksums cost.** "Without checksums" is the same file written without the checksum table (`Segment::serialize_without_checksums`, the format of older v2 files) and read without the footer checksum. The table and footer region add 5,344-5,504 B (0.7%) to the file. Encode and full decode are unchanged within noise (the content checksum, which both variants compute, dominates). The in-memory scan pays 6-10% for verifying the ranges it reads; the manifest-driven ranged scan 2%. Against MinIO the difference is about 1 ms, and it is one request, not CPU: the scan fetches 390,863 B in 3 requests with checksums and 388,715 B in 2 without; the third request is the checksum table, which lies outside the ranges Vortex reads. At about 1 ms per small GET, that request is the whole difference.

**The 2.09 ms question.** The previous idle run (before range checksums and payload compression) measured 2.39 ms in memory and 2.09 ms ranged; the loaded run after them measured 2.40 and 2.30 ms, which left open whether checksums slowed ranged scans by 10%. They do not: on the quiet machine the ranged scan is 0.77-0.81 ms with checksums against 0.79 ms without, both read paths are within 10% of each other, and today's absolute times are about 3x lower than either earlier run. The earlier differences were machine load. The absolute drop since the first run comes from the changes between them (integer id columns, complete scan pushdown, compact payload compression) and from the quiet machine; compare rows within one run.

v2 files carry range checksums (verified on every read, including the ranged scan) and a footer checksum recorded in the manifest (verified before Vortex parses the footer), and use the compact BtrBlocks profile (zstd strings) for the payload columns `attributes`, `resource_attributes`, `events`, `links` and `media` (`segment::SEGMENT_COMPRESSION`). Profiling by column (`cargo run --release -p lmql-bench --example segment_profile`) showed the attribute lists at 809,688 B of the 1.22 MB file before that change (Parquet: 508,382 B for the same column) and the JSON events at 42,512 B (Parquet: 14,734 B); with the compact profile the attribute column is about 438,000 B. Writer variants measured on the same data (loaded machine, same-run A/B):

| Variant | File size | Filtered scan (same-run A/B, loaded machine) |
|---|---|---|
| Default profile, sorted by `(project, start_time)` (before) | 1,226,591 B | 2.52-3.04 ms in memory, 2.25-2.64 ms ranged |
| Compact profile on every column | 748,759 B | 3.39-3.73 ms in memory, 3.51-3.65 ms ranged (rejected: the filtered columns then need zstd decoding) |
| **Compact profile on payload columns only (chosen)** | 829,671 B | 2.32-2.57 ms in memory, 2.53-2.93 ms ranged |
| Compact everywhere, sorted by `(project, trace_id, start_time)` | 711,012 B | not timed (rejected: weakens start-time pruning inside files) |
| Compact everywhere, 16,384-row blocks | 735,336 B | not timed (0.7% smaller; coarser zone maps) |

Filtered scan: `name = <frequent name> AND start_time >= median`, projected to the core columns, 94 matching rows; all formats return the same rows. The v1 path must fetch and decode the whole object. The Parquet path uses projection only (no row-group pruning or row filter), decoding projected rows and filtering them. The ranged v2 scan reads 47.6% of the file.

Reading the numbers:
- v2 encode is about 6x slower than v1 and 2.2x slower than Parquet. It includes Vortex's sampling compressor, the content checksum, the range checksums and the Arrow conversion. Encoding runs once per segment in background flush/compaction, off the query path.
- Full decode includes both checksum verifications for v2 (semantic + content checksum over every field) plus the range checksums and the integer-to-binary id conversion; the v1 and Parquet decodes verify less (v1 semantic checksum only, Parquet none).
- The scan is the query path: v2 is about 17x faster than v1 and 2.6-3x faster than the projection-only Parquet reference here, and reads under half of the bytes.
- Over S3 the scan is bound by requests, not bytes or CPU: 3 GETs of a 390 KB total take about 4 ms against a local MinIO, of which decoding is under 1 ms.
- Segment pruning by manifest stats (including the attribute value statistics) and the trace index is not in this single-segment benchmark; its effect is checked for correctness in `pushdown_equivalence.rs` (`manifest_value_stats_prune_segments`), and the load test below exercises it end to end.

Not measured: cold-cache runs, and multi-segment end-to-end query latency outside the load test.

### 4.8 Load test (two servers, shared bucket)

`cargo run --release -p lmql-bench --example goodput_load` (env: `LMQL_LOAD_S3_ENDPOINT`, `LMQL_LOAD_BUCKET` (an empty bucket), `LMQL_LOAD_S3_ACCESS_KEY`, `LMQL_LOAD_S3_SECRET_KEY`, `LMQL_LOAD_REDIS`, `LMQL_LOAD_SECONDS`). It follows Goodput's workload (goodput.dev):
- two lmql servers in distributed mode in one process, sharing one MinIO bucket and one Redis, with API key auth on;
- 8 ingest workers sending LLM-shaped traces (agent, LLM calls with GenAI attributes, tool spans; 1 in 400 traces carries about 96 KB of inline media, offloaded to blobs) for 200 tenants with Zipf-distributed sizes, alternating between the servers;
- 5 "archive" tenants ingesting 40-day-old spans in the first 20 s, against a retention policy that deletes after 30 days;
- 4 workers doing trace-id lookups over HTTP on either server, each checked for completeness;
- `delete-project` of three tenants through the admin API at 40% of the run;
- scheduled maintenance on both servers every 10 s (journal recovery, retention, blob GC, compaction of segments older than 20 s, trace-index backfill) under the shared lease, with a 120 s replaced-file grace period.

At the end it drains, reconciles every tenant's span count on both servers against what was acknowledged, checks that deleted and expired tenants are gone, verifies every segment, and checks the blobs of sampled media spans.

**Correctness (final run, 180 s):** every live tenant's count matches on both servers (1,114,759 spans in 197 tenants). The three deleted tenants and the expired spans are gone, all 34,751 segments verify, and the sampled media blobs exist. Zero lookups were incomplete or errored (899 lookups). One full count during draining hit its 110 s timeout and passed on the next attempt.

Earlier runs found five defects, all fixed on this branch:
1. **Duplicates.** Distributed WAL compaction compacted every registered WAL file again on each cycle, on both servers, until the file expired, so spans were committed several times: 4.4x on one run. It is now exactly once (segment-format-v2.md §5).
2. **Lost spans.** WAL files were deleted by age (30 s) whether or not compaction had reached them.
3. **Deleted projects came back.** Spans still in WAL files when their project was deleted were committed afterwards; manifest v4 now records deletions.
4. **Failed scans.** A query scanning while compaction (here or on the other server) replaced its segments failed with "segment corrupted: not found"; replaced files now stay readable for a grace period.
5. **Unaligned manifests.** Reading a manifest from S3 could fail rkyv's alignment check (found by the MinIO tests).

Maintenance also changed: retention now runs before compaction (it never ran under load before), and compaction yields the lease after a budget. The trace index is also backfilled by the server that does not hold the lease.

**Throughput and latency** (final run). Treat these numbers as a floor, not a measurement of lmql: the machine was shared with unrelated heavy jobs (a long `make`/clang build and three qemu VMs) at a load average of 40-70 on 24 threads throughout, and both servers, MinIO, Redis and the load generator ran on it.

| | |
|---|---|
| Ingest | 1,151,427 spans acknowledged in 526 s, about 2,190 spans/s (no errors); batch of about 340 spans p50 100 ms, p99 65 s |
| Trace-id lookups during ingest (HTTP, either server) | 899 lookups, p50 1.5 s, p99 11.2 s |
| Full count by project (1.1 M spans, about 35,000 segments) | 19-88 s per server |
| `delete-project` during ingest | 7.7 s, or 184-200 s when a running compaction merge held the lease |

On a quieter machine (load average about 6, before the fixes), the first run sustained 37,239 spans/s, with batch p50 26 ms and p99 377 ms.

What limits these numbers:
- **Ingest serialises per server.** Each call holds the pipeline's write lock, which includes a WAL upload whenever the buffer fills. This drives the p99 under load.
- **Segments are tiny.** WAL compaction writes one segment per tenant per WAL compaction cycle, about 30-100 spans each, so a full scan opens tens of thousands of objects until storage compaction merges them (after `age_threshold`, default 1 h). Scans now read up to 16 small segments ahead concurrently.
- **Lookups read every hot WAL file.** A lookup lists and decodes every unflushed WAL file in the bucket. Since this change the hot scan applies the pushed filter before building rows, but reads stay proportional to the hot window.
- **One merge task can outlast the compaction budget.** A request then waits up to `lease_wait` (here 3 minutes once).


## 5. Explain/profile output contract

`EXPLAIN` MUST include:
- logical plan,
- physical plan,
- pushdown decisions,
- chosen indexes.

`PROFILE` MUST include:
- per-operator time,
- rows and bytes read/written,
- remote/object-store read volume,
- cache hit ratios.

## 6. Benchmark protocol

1. Fixed synthetic corpus + production-shaped corpus.
2. Cold-cache and warm-cache runs reported separately.
3. Median of at least 5 runs for stable classes.
4. Publish schema/cardinality assumptions with results.
5. Report scanned bytes, remote reads, and index hit rate in addition to latency.

## 7. Capacity planning inputs

Required inputs:
- ingest spans/sec,
- average span size,
- retention period,
- query QPS by class,
- % of structural queries,
- hot-window size.

## 8. Regression policy

A release is blocked if:
1. any p95 SLO regresses > 15% without approved exception, or
2. scanned bytes regress > 25% for benchmark-equivalent outputs.

## 9. Required runtime metrics

The system MUST emit, at minimum:
1. query latency by class and tenant (`p50`, `p95`, `p99`)
2. bytes scanned and bytes returned
3. object-store request count and error rate
4. planner time vs execution time
5. ingestion queue depth and WAL flush latency

Additionally, component-level metrics MUST include:
1. `bf-tree` lookup latency and hit ratio by index family
2. `sled` write latency and stall time
3. `rkyv` encode/decode throughput and failure counts
4. `async-nng` queue depth, send/receive latency, and dropped/failed message counts

Cost/elasticity metrics MUST include:
1. active worker count by role over time
2. scale events and time-to-ready
3. object-storage operation and transfer costs
4. compute cost by query class and ingest volume tier
