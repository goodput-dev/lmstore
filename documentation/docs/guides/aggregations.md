# Aggregations

This guide covers computing statistics, building summaries, and analyzing trends with LMQL aggregations.

## Basic Aggregations

### Count

Count all rows:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize count()
```

Count non-null values:

```lmql
from spans()
| summarize count(span.attributes.user_id) as users_with_id
```

Count distinct values:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize count_distinct(span.trace_id) as unique_traces
```

### Sum

Sum numeric values:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize sum(span.duration_ms) as total_duration
```

### Average

Compute average:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize avg(span.duration_ms) as avg_latency
```

### Min / Max

Find minimum and maximum values:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize
    min(span.duration_ms) as min_latency,
    max(span.duration_ms) as max_latency
```

### Percentiles

Calculate percentile values:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize
    p50(span.duration_ms) as median,
    p90(span.duration_ms) as p90,
    p95(span.duration_ms) as p95,
    p99(span.duration_ms) as p99
```

## Grouping

### Single Group Key

Group by one field:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize count() by span.resource.service_name
```

### Multiple Group Keys

Group by multiple fields:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize count()
  by span.resource.service_name, span.name
```

### Multiple Aggregations with Grouping

Combine multiple aggregations:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize
    count() as total,
    avg(span.duration_ms) as avg_latency,
    p95(span.duration_ms) as p95_latency
  by span.resource.service_name
```

## Stream Type Transitions

### Understanding summarize

The `summarize` operator transitions from `SpanStream` or `TraceStream` to `TableStream`:

```lmql
from spans()              -- SpanStream
| where span.start_time > ago(1h)
| summarize count()       -- TableStream (aggregated result)
```

After `summarize`, you work with tabular data and can use:

- `sort` - Order results
- `limit` - Limit row count
- `select` - Choose columns

### Working with TableStream

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize
    count() as requests,
    p95(span.duration_ms) as p95
  by span.resource.service_name
| sort p95 desc
| limit 10
```

## Time-Based Aggregations

### Group by Hour

```lmql
from spans()
| where span.start_time > ago(24h)
| summarize count() as requests
  by hour(span.start_time) as hour
| sort hour
```

### Group by Date

```lmql
from spans()
| where span.start_time > ago(7d)
| summarize
    count() as requests,
    avg(span.duration_ms) as avg_latency
  by date(span.start_time) as day
| sort day
```

### Hour of Day Analysis

```lmql
from spans()
| where span.start_time > ago(7d)
| summarize count() as requests
  by hour(span.start_time) % 24 as hour_of_day
| sort hour_of_day
```

### Combined Time and Service

```lmql
from spans()
| where span.start_time > ago(24h)
| summarize count() as requests
  by date(span.start_time) as day, span.resource.service_name as service
| sort day, service
```

## Real-World Examples

### Service Latency Dashboard

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize
    count() as requests,
    avg(span.duration_ms) as avg_latency,
    p50(span.duration_ms) as p50,
    p95(span.duration_ms) as p95,
    p99(span.duration_ms) as p99
  by span.resource.service_name
| sort p95 desc
```

### Error Rate by Endpoint

```lmql
from spans()
| where span.start_time > ago(1h)
  and span.name = "http.request"
| summarize
    count() as total,
    count(if(span.status = "error", 1, null)) as errors
  by span.attributes.http_url
| select
    http_url,
    total,
    errors,
    (errors * 100.0 / total) as error_rate
| sort error_rate desc
| limit 20
```

### Request Volume Over Time

```lmql
from spans()
| where span.start_time > ago(24h)
| summarize count() as requests
  by hour(span.start_time) as hour, span.resource.service_name as service
| sort hour, service
```

### Top Slow Operations

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize
    count() as occurrences,
    avg(span.duration_ms) as avg_ms,
    p95(span.duration_ms) as p95_ms,
    max(span.duration_ms) as max_ms
  by span.name
| where avg_ms > 100
| sort p95_ms desc
| limit 20
```

### LLM Usage Statistics

```lmql
from spans()
| where span.start_time > ago(24h)
  and span.name = "llm.completion"
| summarize
    count() as calls,
    sum(span.attributes.tokens_used) as total_tokens,
    avg(span.duration_ms) as avg_latency,
    p95(span.duration_ms) as p95_latency
  by span.attributes.model
| sort total_tokens desc
```

### Trace Duration by Service

Aggregate at the trace level:

```lmql
from spans()
| where span.start_time > ago(1h)
| to traces
| summarize
    count() as traces,
    avg(trace.duration_ms) as avg_duration,
    p95(trace.duration_ms) as p95_duration
  by trace.root_service
| sort p95_duration desc
```

### Error Distribution

```lmql
from spans()
| where span.start_time > ago(1h)
  and span.status = "error"
| summarize count() as errors
  by span.resource.service_name, span.attributes.error_type
| sort errors desc
```

### Throughput Trends

Requests per minute:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize count() as requests
  by floor(span.start_time / 60000) * 60000 as minute_bucket
| sort minute_bucket
```

## Advanced Patterns

### Conditional Aggregation

Use `if` for conditional counting:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize
    count() as total,
    count(if(span.status = "error", 1, null)) as errors,
    count(if(span.duration_ms > 500, 1, null)) as slow
  by span.resource.service_name
```

### Computed Metrics

Calculate derived metrics:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize
    count() as total,
    count(if(span.status = "error", 1, null)) as errors
  by span.resource.service_name
| select
    service_name,
    total,
    errors,
    (errors * 100.0 / total) as error_percent
| sort error_percent desc
```

### Nested Grouping

Group by multiple dimensions:

```lmql
from spans()
| where span.start_time > ago(24h)
| summarize
    count() as requests,
    p95(span.duration_ms) as p95
  by span.resource.service_name, span.name, span.attributes.http_method
| sort requests desc
| limit 50
```

## Performance Considerations

### Filter Before Aggregating

Narrow the data before aggregation:

```lmql
-- Good: filter first
from spans()
| where span.start_time > ago(1h)
| where span.resource.service_name = "api"
| summarize count() by span.name

-- Less efficient: aggregate all then filter would not work
```

### Limit Group Cardinality

High-cardinality grouping is expensive. Avoid grouping by unique identifiers:

```lmql
-- Expensive: high cardinality
| summarize count() by span.trace_id

-- Better: group by bounded fields
| summarize count() by span.resource.service_name
```

### Time Window Size

Larger time windows scan more data:

```lmql
-- Fast: 1 hour window
from spans()
| where span.start_time > ago(1h)
| summarize count()

-- Slower: 7 day window
from spans()
| where span.start_time > ago(7d)
| summarize count()
```

### Use PROFILE

Check aggregation performance:

```lmql
profile
from spans()
| where span.start_time > ago(1h)
| summarize count() by span.resource.service_name
```

## Next Steps

- [Filtering Spans](filtering-spans.md) - Filter data before aggregating
- [Trace Analysis](trace-analysis.md) - Analyze complete traces
- [Functions Reference](../language/functions.md) - Complete function documentation
