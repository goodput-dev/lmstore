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
| where span.status = "error"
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
| to traces
| match {
    span(name = "request") -> span(name = "db.query") within 5s
  }
```

**Target:** p95 < 5s

**Optimization factors:**
- Filter spans before `to traces` conversion
- Use `within` clause to limit search space
- Simpler patterns are faster

### Q4: Aggregation Queries

Wide-window aggregations:

```lmql
from spans()
| where span.start_time > ago(7d)
| summarize
    count() as requests,
    p95(span.duration_ms) as p95_latency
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
stream
from spans()
| where span.status = "error"
| window tumbling 1m
| summarize count() as errors by span.resource.service_name
| where errors > 10
```

**Characteristics:**
- Continuous execution
- Window-based aggregation
- Low latency for alert triggering

## Using EXPLAIN

The `EXPLAIN` command shows the query execution plan:

```lmql
explain
from spans()
| where span.start_time > ago(1h)
| where span.resource.service_name = "api"
| summarize count() by span.name
```

**Output includes:**

- **Logical plan** - High-level query structure
- **Physical plan** - Execution operators
- **Pushdown decisions** - Which predicates are pushed to storage
- **Index usage** - Which indexes are used

### Reading EXPLAIN Output

```
Logical Plan:
  Summarize(count() by span.name)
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

The `PROFILE` command shows actual execution metrics:

```lmql
profile
from spans()
| where span.start_time > ago(1h)
| where span.status = "error"
| limit 100
```

**Output includes:**

| Metric | Description |
|--------|-------------|
| Per-operator time | Time spent in each operator |
| Rows in/out | Row counts at each stage |
| Bytes scanned | Data volume read from storage |
| Remote reads | Object store read operations |
| Cache hit ratio | Hot cache utilization |
| Index hit ratio | Index lookup efficiency |

### Interpreting PROFILE Output

```
Operator              Rows In    Rows Out    Time      Bytes
IndexScan             -          50000       120ms     15MB
  cache_hit_ratio: 0.85
  index_hit_ratio: 0.95
Filter(status=error)  50000      1200        5ms       -
Limit(100)            1200       100         <1ms      -

Total: 126ms
Bytes scanned: 15MB
Remote reads: 3
```

**Key indicators:**
- High `cache_hit_ratio` (> 0.8) indicates good caching
- High `index_hit_ratio` (> 0.9) indicates efficient index use
- Low bytes scanned relative to time window indicates good filtering

## Optimization Guidelines

### Time Range Optimization

Narrow time windows reduce scan volume:

```lmql
-- Fast: 1 hour window
from spans()
| where span.start_time > ago(1h)

-- Slower: 7 day window (168x more data)
from spans()
| where span.start_time > ago(7d)
```

### Predicate Ordering

Most selective predicates should come first:

```lmql
-- Good: time first, then selective predicate
from spans()
| where span.start_time > ago(1h)
| where span.trace_id = "abc123"

-- Less optimal: broader predicate first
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
-- Uses indexes effectively
from spans()
| where span.start_time > ago(1h)
| where span.trace_id = "abc123"
```

### Pattern Matching Optimization

For `match` queries:

1. Filter spans before `to traces`:
```lmql
from spans()
| where span.start_time > ago(1h)  -- Filter first
| to traces
| match { ... }
```

2. Use `within` clauses:
```lmql
| match {
    span(name = "a") -> span(name = "b") within 5s  -- Limits search
  }
```

3. Keep patterns simple:
```lmql
-- Faster: simple sequence
| match { span(a) -> span(b) }

-- Slower: long chain
| match { span(a) -> span(b) -> span(c) -> span(d) }
```

### Aggregation Optimization

1. Pre-filter aggressively:
```lmql
from spans()
| where span.start_time > ago(1h)
| where span.resource.service_name = "api"  -- Reduce input
| summarize count() by span.name
```

2. Limit group cardinality:
```lmql
-- High cardinality (slow)
| summarize count() by span.attributes.request_id

-- Low cardinality (fast)
| summarize count() by span.resource.service_name
```

3. Use appropriate percentiles:
```lmql
-- Faster
| summarize count(), avg(span.duration_ms)

-- Slower (percentile calculation)
| summarize p50(span.duration_ms), p95(span.duration_ms), p99(span.duration_ms)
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
