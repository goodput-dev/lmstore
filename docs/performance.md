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

### 4.2 Scope-aware filtering

Scope-qualified fields must map directly to physical columns when available.

### 4.3 Dedicated columns

Frequently queried scoped attributes SHOULD use dedicated physical columns.

### 4.4 Scan minimization

Planner MUST prioritize plans that minimize bytes scanned, not just rows returned.

### 4.5 Cost model inputs

Cost estimation SHOULD include:
- per-column selectivity statistics,
- partition cardinality and segment size,
- index posting cardinalities,
- expected object-store round trips.

### 4.6 Mandatory stack performance responsibilities

1. `bf-tree`: candidate generation and hot index probes MUST stay on the low-latency path for selective predicates.
2. `sled`: metadata/WAL reads and writes MUST not become the dominant share of end-to-end query latency.
3. `rkyv`: decode overhead for indexed payloads SHOULD remain negligible relative to remote/object-store read time.
4. `async-nng`: coordinator/worker transport overhead MUST be visible in profile output and bounded in benchmark runs.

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
