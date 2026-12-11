# Aggregations

This guide covers computing statistics, building summaries, and analyzing trends with LMQL aggregations.

## Basic Aggregations

### Count

Count all rows:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize total = count()
```

Count non-null values:

```lmql
from spans()
| summarize users_with_id = count(span.attributes.user_id)
```

Count distinct values:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize unique_traces = count(distinct span.trace_id)
```

### Sum

Sum numeric values:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize total_duration = sum(span.duration_ms)
```

### Average

Compute average:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize avg_latency = avg(span.duration_ms)
```

### Min / Max

Find minimum and maximum values:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize
    min_latency = min(span.duration_ms),
    max_latency = max(span.duration_ms)
```

### Percentiles

Calculate percentile values:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize
    p50_ms = p50(span.duration_ms),
    p90_ms = p90(span.duration_ms),
    p95_ms = p95(span.duration_ms),
    p99_ms = p99(span.duration_ms)
```

Supported aggregates are `count`, `sum`, `avg`, `min`, `max`, `p50`, `p90`,
`p95`, and `p99` (plus `count(distinct expr)`). Aliases must not be LMQL
keywords or aggregate names (`count`, `p95`, `traces`, ...), so use names such
as `p95_ms`.

## Grouping

### Single Group Key

Group by one field:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize spans_count = count() by span.resource.service_name
```

### Multiple Group Keys

Group by multiple fields:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize spans_count = count()
  by span.resource.service_name, span.name
```

### Multiple Aggregations with Grouping

Combine multiple aggregations:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize
    total = count(),
    avg_latency = avg(span.duration_ms),
    p95_latency = p95(span.duration_ms)
  by span.resource.service_name
```

## Stream Type Transitions

### Understanding summarize

The `summarize` operator transitions from `SpanStream` or `TraceStream` to `TableStream`:

```lmql
from spans()              # SpanStream
| where span.start_time > ago(1h)
| summarize total = count()   # TableStream (aggregated result)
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
    requests = count(),
    p95_ms = p95(span.duration_ms)
  by span.resource.service_name
| sort p95_ms desc
| limit 10
```

## Time-Based Aggregations

### Group by Hour

Group keys can be expressions such as `hour(span.start_time)`. Group keys
cannot be aliased (`by expr as name` is not valid); expression keys appear in
the output under generated column names (`group_0`, `group_1`, ...).

```lmql
from spans()
| where span.start_time > ago(24h)
| summarize requests = count()
  by hour(span.start_time)
```

### Group by Date

```lmql
from spans()
| where span.start_time > ago(7d)
| summarize
    requests = count(),
    avg_latency = avg(span.duration_ms)
  by date(span.start_time)
```

### Hour of Day Analysis

```lmql
from spans()
| where span.start_time > ago(7d)
| summarize requests = count()
  by hour(span.start_time)
```

### Combined Time and Service

```lmql
from spans()
| where span.start_time > ago(24h)
| summarize requests = count()
  by date(span.start_time), span.resource.service_name
```

## Real-World Examples

### Service Latency Dashboard

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize
    requests = count(),
    avg_latency = avg(span.duration_ms),
    p50_ms = p50(span.duration_ms),
    p95_ms = p95(span.duration_ms),
    p99_ms = p99(span.duration_ms)
  by span.resource.service_name
| sort p95_ms desc
```

### Error Rate by Endpoint

```lmql
from spans()
| where span.start_time > ago(1h)
  and span.name = "http.request"
| summarize
    total = count(),
    errors = count(if(span.status matches "^error", 1, null))
  by span.attributes.http_url
| select
    span.attributes.http_url,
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
| summarize requests = count()
  by hour(span.start_time), span.resource.service_name
```

### Top Slow Operations

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize
    occurrences = count(),
    avg_ms = avg(span.duration_ms),
    p95_ms = p95(span.duration_ms),
    max_ms = max(span.duration_ms)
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
    calls = count(),
    total_tokens = sum(span.attributes.tokens_used),
    avg_latency = avg(span.duration_ms),
    p95_latency = p95(span.duration_ms)
  by span.attributes.model
| sort total_tokens desc
```

### Trace Duration by Service

Aggregate at the trace level:

```lmql
from spans()
| where span.start_time > ago(1h)
| toTraces
| summarize
    trace_count = count(),
    avg_duration = avg(trace.duration_ms),
    p95_duration = p95(trace.duration_ms)
  by trace.root_service
| sort p95_duration desc
```

### Error Distribution

```lmql
from spans()
| where span.start_time > ago(1h)
  and span.status matches "^error"
| summarize errors = count()
  by span.resource.service_name, span.attributes.error_type
| sort errors desc
```

### Throughput Trends

Requests per minute (hour and minute of the span start time):

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize requests = count()
  by hour(span.start_time), minute(span.start_time)
```

## Advanced Patterns

### Conditional Aggregation

Use `if` for conditional counting:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize
    total = count(),
    errors = count(if(span.status matches "^error", 1, null)),
    slow = count(if(span.duration_ms > 500, 1, null))
  by span.resource.service_name
```

### Computed Metrics

Calculate derived metrics:

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize
    total = count(),
    errors = count(if(span.status matches "^error", 1, null))
  by span.resource.service_name
| select
    span.resource.service_name,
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
    requests = count(),
    p95_ms = p95(span.duration_ms)
  by span.resource.service_name, span.name, span.attributes.http_method
| sort requests desc
| limit 50
```

## Performance Considerations

### Filter Before Aggregating

Narrow the data before aggregation:

```lmql
# Good: filter first
from spans()
| where span.start_time > ago(1h)
| where span.resource.service_name = "api"
| summarize spans_count = count() by span.name
```

### Limit Group Cardinality

High-cardinality grouping is expensive. Avoid grouping by unique identifiers:

```lmql
# Expensive: high cardinality
from spans()
| summarize spans_count = count() by span.trace_id
```

```lmql
# Better: group by bounded fields
from spans()
| summarize spans_count = count() by span.resource.service_name
```

### Time Window Size

Larger time windows scan more data:

```lmql
# Fast: 1 hour window
from spans()
| where span.start_time > ago(1h)
| summarize total = count()
```

```lmql
# Slower: 7 day window
from spans()
| where span.start_time > ago(7d)
| summarize total = count()
```

### Use PROFILE

`PROFILE` is not an LMQL stage; run the query with the CLI's `--profile` flag
to execute it with per-operator timing:

```bash
lmstore query --profile 'from spans()
| where span.start_time > ago(1h)
| summarize spans_count = count() by span.resource.service_name'
```

## Next Steps

- [Filtering Spans](filtering-spans.md) - Filter data before aggregating
- [Trace Analysis](trace-analysis.md) - Analyze complete traces
- [Functions Reference](../language/functions.md) - Complete function documentation
