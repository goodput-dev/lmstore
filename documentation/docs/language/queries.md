# Query Syntax

## Basic Structure

Every LMQL query starts with a `from` clause and optionally chains pipeline stages:

```text
[batch | streaming] from <source>
| <stage>
| <stage>
...
```

`<source>` is `spans()` or `traces()`. Comments start with `#` or `//`.

## Sources

### Spans

Query individual spans:

```lmql
from spans()
```

```lmql
from spans(project = "myapp")
```

`project` is the only source argument. Filter by service with `where`:

```lmql
from spans(project = "myapp")
| where span.resource.service_name = "api"
```

### Traces

Query complete traces:

```lmql
from traces()
```

```lmql
from traces(project = "myapp")
```

## Pipeline Stages

### WHERE - Filtering

Filter rows based on predicates:

```lmql
from spans()
| where span.name = "http.request"
| where span.duration_ms > 100
| where span.status matches "^error"
```

`span.status` is rendered as `ok`, `unset`, or `error: <message>`, so errors are matched with the regex `^error` (`span.status = "error"` matches nothing).

Combine predicates with `and`/`or`:

```lmql
from spans()
| where span.name = "db.query" and span.duration_ms > 500
| where span.status matches "^error" or span.duration_ms > 1000
```

### SELECT - Projection

Select specific fields:

```lmql
from spans()
| select span.name, span.duration_ms, span.status
```

With aliases:

```lmql
from spans()
| select
    span.name as operation,
    span.duration_ms as latency_ms,
    span.resource.service_name as service
```

With expressions:

```lmql
from spans()
| select
    span.name,
    span.duration_ms / 1000.0 as latency_sec,
    concat(span.resource.service_name, "/", span.name) as full_name
```

### toTraces - Grouping

Convert a SpanStream to TraceStream:

```lmql
from spans()
| where span.start_time > ago(1h)
| toTraces
| where trace.span_count > 10
```

### SUMMARIZE - Aggregation

Aggregate with optional grouping. Name results with `alias = agg(expr)` (not `agg(expr) as alias`); the aggregates are `count`, `sum`, `avg`, `min`, `max`, `p50`, `p90`, `p95` and `p99`, plus `count(distinct expr)`:

```lmql
# Simple aggregation
from spans()
| summarize total = count()
```

```lmql
# With grouping
from spans()
| summarize
    total = count(),
    avg_latency = avg(span.duration_ms)
  by span.resource.service_name
```

```lmql
# Multiple group keys
from spans()
| summarize spans_n = count()
  by span.resource.service_name, span.name
```

### SORT - Ordering

Sort results:

```lmql
from spans()
| sort span.duration_ms desc
```

```lmql
from spans()
| sort span.start_time asc, span.name
```

### LIMIT - Row Limiting

Limit output rows:

```lmql
from spans()
| limit 100
```

```lmql
from spans()
| sort span.duration_ms desc
| limit 10
```

### DISTINCT

Remove duplicate rows:

```lmql
from spans()
| select distinct span.name
```

```lmql
from spans()
| select distinct span.resource.service_name, span.name
```

## Field References

### Span Fields

All span fields carry the `span.` prefix, in `where`, `select`, `summarize` and inside `span(...)` match predicates alike:

```text
span.name                    # Span operation name
span.trace_id                # Trace identifier
span.span_id                 # Span identifier
span.parent_id               # Parent span ID
span.start_time              # Start timestamp
span.end_time                # End timestamp
span.duration_ms             # Duration in milliseconds
span.duration_ns             # Duration in nanoseconds
span.status                  # Status: ok, unset, or "error: <message>"
span.kind                    # Span kind (server, client, etc.)
span.project                 # Project name
span.service                 # Service name (service.name)
span.resource.service_name   # Service name from resource
span.resource.<attr>         # Other resource attribute
span.attributes.<key>        # Custom attribute (dotted keys allowed)
```

There is no `span.ts` (use `span.start_time`), and bare names such as `name`, `duration_ms`, `resource.x` or `attributes.x` evaluate to null.

### Trace Intrinsics

When working with TraceStream (after `toTraces` or `from traces()`):

```text
trace.trace_id       # Trace identifier
trace.span_count     # Number of spans in trace
trace.duration_ms    # Total trace duration
trace.service_count  # Number of distinct services
trace.error_count    # Number of error spans
trace.root_span_name # Root span operation name
trace.root_service   # Root span service name
```

## Examples

### Find Slow Operations

```lmql
from spans()
| where span.start_time > ago(1h)
| where span.duration_ms > 500
| select span.name, span.duration_ms, span.resource.service_name
| sort span.duration_ms desc
| limit 20
```

### Service Latency Summary

```lmql
from spans()
| where span.start_time > ago(24h)
| summarize
    requests = count(),
    avg_latency = avg(span.duration_ms),
    p95_latency = p95(span.duration_ms),
    p99_latency = p99(span.duration_ms)
  by span.resource.service_name
| sort p95_latency desc
```

### Error Analysis

```lmql
from spans()
| where span.status matches "^error"
| where span.start_time > ago(1h)
| summarize errors = count()
  by span.name, span.resource.service_name
| sort errors desc
| limit 10
```
