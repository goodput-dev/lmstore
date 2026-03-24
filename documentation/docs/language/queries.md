# Query Syntax

## Basic Structure

Every LMQL query starts with a `from` clause and optionally chains pipeline stages:

```lmql
from <source>
| <stage>
| <stage>
...
```

## Sources

### Spans

Query individual spans:

```lmql
from spans()
from spans(project = "myapp")
from spans(project = "myapp", service = "api")
```

### Traces

Query complete traces:

```lmql
from traces()
from traces(project = "myapp")
```

## Pipeline Stages

### WHERE - Filtering

Filter rows based on predicates:

```lmql
from spans()
| where span.name = "http.request"
| where span.duration_ms > 100
| where span.status = "error"
```

Combine predicates with `and`/`or`:

```lmql
from spans()
| where span.name = "db.query" and span.duration_ms > 500
| where span.status = "error" or span.duration_ms > 1000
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

### TO TRACES - Grouping

Convert a SpanStream to TraceStream:

```lmql
from spans()
| where span.start_time > ago(1h)
| to traces
| where trace.span_count > 10
```

### SUMMARIZE - Aggregation

Aggregate with optional grouping:

```lmql
-- Simple aggregation
from spans()
| summarize count()

-- With grouping
from spans()
| summarize
    count() as total,
    avg(span.duration_ms) as avg_latency
  by span.resource.service_name

-- Multiple group keys
from spans()
| summarize count()
  by span.resource.service_name, span.name
```

### SORT - Ordering

Sort results:

```lmql
from spans()
| sort span.duration_ms desc

from spans()
| sort span.start_time asc, span.name
```

### LIMIT - Row Limiting

Limit output rows:

```lmql
from spans()
| limit 100

from spans()
| sort span.duration_ms desc
| limit 10
```

### DISTINCT

Remove duplicate rows:

```lmql
from spans()
| select distinct span.name

from spans()
| select distinct span.resource.service_name, span.name
```

## Field References

### Span Fields

```lmql
span.name                    -- Span operation name
span.trace_id                -- Trace identifier
span.span_id                 -- Span identifier
span.parent_id               -- Parent span ID
span.start_time              -- Start timestamp
span.end_time                -- End timestamp
span.duration_ms             -- Duration in milliseconds
span.status                  -- Status (ok, error, unset)
span.kind                    -- Span kind (server, client, etc.)
span.resource.service_name   -- Service name from resource
span.attributes.<key>        -- Custom attribute
```

### Trace Intrinsics

When working with TraceStream:

```lmql
trace.trace_id       -- Trace identifier
trace.span_count     -- Number of spans in trace
trace.duration_ms    -- Total trace duration
trace.service_count  -- Number of distinct services
trace.error_count    -- Number of error spans
trace.root_span_name -- Root span operation name
trace.root_service   -- Root span service name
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
    count() as requests,
    avg(span.duration_ms) as avg_latency,
    p95(span.duration_ms) as p95_latency,
    p99(span.duration_ms) as p99_latency
  by span.resource.service_name
| sort p95_latency desc
```

### Error Analysis

```lmql
from spans()
| where span.status = "error"
| where span.start_time > ago(1h)
| summarize count() as errors
  by span.name, span.resource.service_name
| sort errors desc
| limit 10
```
