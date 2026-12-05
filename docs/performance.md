# LMQL Performance Specification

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

`cargo bench -p lmql-bench --bench storage` (criterion, warm-up 1 s, measurement 5 s), 10,000 datagen spans in one project (3-10 attributes each, events, half with GenAI model/token attributes). Run on an Intel i9-12950HX (24 threads), rustc 1.97.1, with release profile overrides `CARGO_PROFILE_RELEASE_LTO=thin CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16` (the workspace default is fat LTO with 1 codegen unit). Data held in memory; no network.

| | v1 (rkyv) | v2 (Vortex) | Parquet (zstd, reference) |
|---|---|---|---|
| Size | 6,161,376 B | 829,391 B (7.4x smaller than v1, 9% smaller than Parquet) | 913,230 B |
| Encode (median) | 24.1 ms | 143.4 ms | 64.2 ms |
| Full decode to spans (median) | 31.6 ms | 54.0 ms | 37.6 ms |
| Filtered, projected scan (median) | 30.8 ms | 2.40 ms (in memory), 2.30 ms (ranged reads from object storage) | 5.21 ms |

This run (December 2026) was made on a shared machine under a load average of about 40 on 24 hardware threads, so absolute times are noisier and somewhat higher than an idle run; compare formats within the run. The previous run (idle machine, before range checksums and payload compression) measured 1,221,727 B for v2 against 894,505 B for Parquet, 162.3 ms encode, 57.0 ms decode, and 2.39 ms / 2.09 ms scans.

v2 files now carry range checksums (verified on every read, including the ranged scan) and use the compact BtrBlocks profile (zstd strings) for the payload columns `attributes`, `resource_attributes`, `events`, `links` and `media` (`segment::SEGMENT_COMPRESSION`). Profiling by column (`cargo run --release -p lmql-bench --example segment_profile`) showed the attribute lists at 809,688 B of the 1.22 MB file (Parquet: 508,382 B for the same column) and the JSON events at 42,512 B (Parquet: 14,734 B); with the compact profile the attribute column is about 438,000 B. Writer variants measured on the same data:

| Variant | File size | Filtered scan (same-run A/B, loaded machine) |
|---|---|---|
| Default profile, sorted by `(project, start_time)` (before) | 1,226,591 B | 2.52-3.04 ms in memory, 2.25-2.64 ms ranged |
| Compact profile on every column | 748,759 B | 3.39-3.73 ms in memory, 3.51-3.65 ms ranged (rejected: the filtered columns then need zstd decoding) |
| **Compact profile on payload columns only (chosen)** | 829,671 B | 2.32-2.57 ms in memory, 2.53-2.93 ms ranged |
| Compact everywhere, sorted by `(project, trace_id, start_time)` | 711,012 B | not timed (rejected: weakens start-time pruning inside files) |
| Compact everywhere, 16,384-row blocks | 735,336 B | not timed (0.7% smaller; coarser zone maps) |

The chosen variant fetches the same bytes for the scan as the default profile (390,639 vs 390,403 B in 3 requests; the share of the file is higher only because the file is smaller). Its scan times overlap the default profile's under this load; the ranged scan's median over the A/B runs was about 8% higher and the in-memory one about 10% lower, which is within the run-to-run spread here. Encode got faster (143 ms vs 162 ms) and decode stayed level.

Filtered scan: `name = <frequent name> AND start_time >= median`, projected to the core columns, 94 matching rows; all three formats return the same rows. The object size comes from a `size` call here, while query scans take it from the manifest and skip that request. The v1 path must fetch and decode the whole object. The Parquet path uses projection only (no row-group pruning or row filter), decoding projected rows and filtering them.

Reading the numbers:
- v2 encode is about 6x slower than v1 and 2.2x slower than Parquet. It includes Vortex's sampling compressor, the content checksum, the range checksums and the Arrow conversion. Encoding runs once per segment in background flush/compaction, off the query path.
- Full decode includes both checksum verifications for v2 (semantic + content checksum over every field) plus the range checksums and the integer-to-binary id conversion; the v1 and Parquet decodes verify less (v1 semantic checksum only, Parquet none).
- The scan is the query path: v2 is about 13x faster than v1 and about 2.2x faster than the projection-only Parquet reference here, and reads under half of the bytes.
- The earlier size gap (Parquet 27% smaller) came from the attribute lists and the JSON columns, which the default BtrBlocks profile does not zstd-compress. Random 64-bit ids remain incompressible in both formats.
- Segment pruning by manifest stats and the trace index is not in this single-segment benchmark; its effect is checked for correctness in `pushdown_equivalence.rs` but not timed.

Not measured: S3/MinIO latency (the MinIO backend benches skip when `LMQL_MINIO_*` is not reachable; none was available), cold-cache runs, and multi-segment end-to-end query latency.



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
