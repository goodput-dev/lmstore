# Performance Reference

Performance targets, tuning guidelines, and optimization strategies for LMQL.

## SLOs by Query Class

LMQL defines five query classes with specific performance targets:

| Query Class | Description | SLO Target |
|-------------|-------------|------------|
| Q1 | Trace-by-ID retrieval | p95 < 1s |
| Q2 | Selective filtered span search | p95 < 5s |
| Q3 | Structural/temporal pattern match | p95 < 5s |
| Q4 | Aggregation over 7-day window | p95 < 15s |
| Q5 | Streaming alert queries | Continuous |

### Q1: Trace-by-ID Lookup

Direct trace retrieval by ID:

```lmql
from spans()
| where span.trace_id = "abc123def456"
```

**Target:** p95 < 1s

**Optimization factors:**
- Uses trace_id index for direct lookup
- Benefits from hot cache when recently accessed
- Performance scales with trace size, not total data volume

### Q2: Selective Filtered Search

Filtering spans with selective predicates:

```lmql
from spans()
| where span.start_time > ago(24h)
| where span.status matches "^error"
| where span.resource.service_name = "api"
| limit 100
```

**Target:** p95 < 5s

**Optimization factors:**
- Time range determines data scanned
- Predicate selectivity affects performance
- Index usage on time and indexed attributes

### Q3: Structural Pattern Match

Pattern matching on traces:

```lmql
from spans()
| where span.start_time > ago(1h)
| toTraces
| match {
    span(span.name = "request") -> span(span.name = "db.query") within 5s
  }
```

**Target:** p95 < 5s

**Optimization factors:**
- Filter spans before `toTraces` conversion
- Use `within` clause to limit search space
- Simpler patterns are faster

### Q4: Aggregation Queries

Wide-window aggregations:

```lmql
from spans()
| where span.start_time > ago(7d)
| summarize
    requests = count(),
    p95_latency = p95(span.duration_ms)
  by span.resource.service_name
```

**Target:** p95 < 15s

**Optimization factors:**
- Window size directly affects scan volume
- Group cardinality impacts memory usage
- Percentile calculations are more expensive than count/sum

### Q5: Streaming Queries

Continuous queries for alerting:

```lmql
streaming from spans()
| where span.status matches "^error"
| window tumble(1m) on span.start_time
| summarize errors = count() by span.resource.service_name
| where errors > 10
```

**Characteristics:**
- Continuous execution
- Window-based aggregation
- Low latency for alert triggering

## Using EXPLAIN

`EXPLAIN` is not an LMQL stage. Request the query execution plan with the
CLI's `--explain` flag (or `POST /query/explain`):

```bash
lmstore query --explain 'from spans()
| where span.start_time > ago(1h)
| where span.resource.service_name = "api"
| summarize spans_count = count() by span.name'
```

**Output includes:**

- **Logical plan** - High-level query structure
- **Physical plan** - Execution operators
- **Pushdown decisions** - Which predicates are pushed to storage
- **Index usage** - Which indexes are used

### Reading EXPLAIN Output

```
Logical Plan:
  Summarize(spans_count = count() by span.name)
    Filter(span.resource.service_name = "api")
      Filter(span.start_time > ago(1h))
        Scan(spans)

Physical Plan:
  HashAggregate(keys=[name], aggregates=[count])
    IndexScan(time_range=[now-1h, now])
      Pushdown: service_name = "api"
      Using: time_partition_index, service_name_index
```

## Using PROFILE

`PROFILE` is not an LMQL stage either. Run the query with the CLI's
`--profile` flag to execute it and show actual execution metrics:

```bash
lmstore query --profile 'from spans()
| where span.start_time > ago(1h)
| where span.status matches "^error"
| limit 100'
```

**Output includes:**

| Metric | Description |
|--------|-------------|
| Per-operator time | Time spent in each operator |
| Rows in/out | Row counts at each stage |
| Selectivity | Fraction of rows a filter keeps |
| Segments scanned/skipped | Segments read vs. pruned (by stats or trace index) |
| Segment hit ratio | Share of scanned segments that produced rows |

### Interpreting PROFILE Output

```
Summary:
  Rows Output:      11
  Rows Processed:   11
  Segments Scanned: 1
  Segments Skipped: 0
  Execution Time:   227ms

Efficiency:
  Overall Selectivity: 100.0%
  Segment Hit Ratio:   100.0%

Operator Breakdown:
Operator           Rows In   Rows Out  Time (ms) Details
SpanScan                 0        188     214.83 segments: 1 scanned, 0 skipped (0 by stats, 0 by trace index)
Filter                 188         11      12.09 selectivity: 5.9%
Limit                   11         11       0.00 limit: 100
```

**Key indicators:**
- Many segments skipped relative to scanned indicates effective time/stats pruning
- Low filter selectivity close to the scan means most rows read were discarded; narrow the time range or add more selective predicates

## Optimization Guidelines

### Time Range Optimization

Narrow time windows reduce scan volume:

```lmql
# Fast: 1 hour window
from spans()
| where span.start_time > ago(1h)
```

```lmql
# Slower: 7 day window (168x more data)
from spans()
| where span.start_time > ago(7d)
```

### Predicate Ordering

Most selective predicates should come first:

```lmql
# Good: time first, then selective predicate
from spans()
| where span.start_time > ago(1h)
| where span.trace_id = "abc123"
```

```lmql
# Less optimal: broader predicate first
from spans()
| where span.name = "http.request"
| where span.start_time > ago(1h)
```

### Index-Friendly Filtering

Use indexed fields when possible:

**Indexed fields:**
- `span.start_time` - Time partition index
- `span.trace_id` - Trace ID index
- `span.resource.service_name` - Service index (if configured)

```lmql
# Uses indexes effectively
from spans()
| where span.start_time > ago(1h)
| where span.trace_id = "abc123"
```

### Pattern Matching Optimization

For `match` queries:

1. Filter spans before `toTraces`:
```lmql
from spans()
| where span.start_time > ago(1h)  # Filter first
| toTraces
| match { span(span.name = "db.query") }
```

2. Use `within` clauses:
```lmql
from spans()
| toTraces
| match {
    span(span.name = "a") -> span(span.name = "b") within 5s  # Limits search
  }
```

3. Keep patterns simple:
```lmql
# Faster: simple sequence
from spans()
| toTraces
| match { span(span.name = "a") -> span(span.name = "b") }
```

```lmql
# Slower: long chain
from spans()
| toTraces
| match {
    span(span.name = "a") -> span(span.name = "b")
    -> span(span.name = "c") -> span(span.name = "d")
  }
```

### Aggregation Optimization

1. Pre-filter aggressively:
```lmql
from spans()
| where span.start_time > ago(1h)
| where span.resource.service_name = "api"  # Reduce input
| summarize spans_count = count() by span.name
```

2. Limit group cardinality:
```lmql
# High cardinality (slow)
from spans()
| summarize spans_count = count() by span.attributes.request_id
```

```lmql
# Low cardinality (fast)
from spans()
| summarize spans_count = count() by span.resource.service_name
```

3. Use appropriate percentiles:
```lmql
# Faster
from spans()
| summarize requests = count(), avg_ms = avg(span.duration_ms)
```

```lmql
# Slower (percentile calculation)
from spans()
| summarize
    p50_ms = p50(span.duration_ms),
    p95_ms = p95(span.duration_ms),
    p99_ms = p99(span.duration_ms)
```

## Capacity Planning

### Input Requirements

For capacity planning, gather these metrics:

| Metric | Description |
|--------|-------------|
| Ingest spans/sec | Average span ingestion rate |
| Span size (avg) | Average span size in bytes |
| Retention period | How long data is kept |
| Query QPS | Queries per second by class |
| Pattern query % | Percentage of structural queries |
| Hot window size | Recent data window for fast access |

### Sizing Guidelines

**Storage:**
```
Daily storage = spans/sec × 86400 × avg_span_size
Total storage = daily_storage × retention_days × 1.3 (overhead)
```

**Memory:**
- Hot index: ~1GB per 100M spans
- Query execution: ~1GB per concurrent complex query
- WAL buffer: ~512MB

**Compute:**
- 1 core per 10K spans/sec ingest
- 1 core per 10 concurrent queries

## Monitoring Metrics

### Query Metrics

Monitor these metrics for query performance:

| Metric | Description | Alert Threshold |
|--------|-------------|-----------------|
| `query_latency_p95` | 95th percentile latency by class | > SLO target |
| `query_latency_p99` | 99th percentile latency | > 2× SLO target |
| `bytes_scanned` | Bytes read per query | Anomaly detection |
| `cache_hit_ratio` | Cache effectiveness | < 0.7 |

### Ingestion Metrics

| Metric | Description | Alert Threshold |
|--------|-------------|-----------------|
| `ingest_rate` | Spans ingested per second | Capacity limit |
| `wal_flush_latency` | WAL write latency | > 100ms |
| `segment_size` | Segment file sizes | > 2× target |
| `backpressure_events` | Ingestion throttling | > 0/min |

### Storage Metrics

| Metric | Description | Alert Threshold |
|--------|-------------|-----------------|
| `storage_bytes_total` | Total storage used | > 80% capacity |
| `object_store_errors` | S3/GCS error rate | > 0.1% |
| `compaction_lag` | Pending compaction work | > 1 hour |

## Regression Policy

A release is blocked if:

1. Any p95 SLO regresses > 15% without approved exception
2. Bytes scanned regresses > 25% for equivalent queries

## Next Steps

- [Configuration](configuration.md) - Configure LMQL for your workload
- [Architecture](../architecture/overview.md) - Understand system design
- [Query Engine](../architecture/query-engine.md) - Execution internals
