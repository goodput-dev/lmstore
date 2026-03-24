# Trace Analysis

This guide covers analyzing complete traces, finding patterns, and understanding request flows in LMQL.

## Understanding Traces

### From Spans to Traces

Spans are individual operations. Traces are collections of related spans that form a complete request. Use `to traces` to work with complete traces:

```lmql
from spans()
| where span.start_time > ago(1h)
| to traces
```

### Stream Types

LMQL uses explicit stream types:

- **SpanStream** - Individual spans (default from `from spans()`)
- **TraceStream** - Complete traces (after `to traces`)
- **TableStream** - Aggregated results (after `summarize`)

### Trace Intrinsics

After `to traces`, you can access trace-level properties:

```lmql
from spans()
| to traces
| select
    trace.trace_id,
    trace.duration_ms,     -- Total trace duration
    trace.span_count,      -- Number of spans in trace
    trace.root_service     -- Service of the root span
```

## Basic Trace Queries

### Find Slow Traces

```lmql
from spans()
| where span.start_time > ago(1h)
| to traces
| where trace.duration_ms > 1000
| select trace.trace_id, trace.duration_ms, trace.span_count
| sort trace.duration_ms desc
| limit 20
```

### Find Traces with Errors

```lmql
from spans()
| where span.start_time > ago(1h)
| to traces
| where trace.has_error = true
| select trace.trace_id, trace.duration_ms
```

### Filter by Root Service

```lmql
from spans()
| where span.start_time > ago(1h)
| to traces
| where trace.root_service = "api-gateway"
```

## Pattern Matching

Pattern matching finds structural relationships within traces using the `match` operator.

### Single Span Patterns

Find traces containing a specific span:

```lmql
from spans()
| to traces
| match {
    span(name = "http.request")
  }
```

### Sequence Patterns

Find spans that occur in order using `->`:

```lmql
from spans()
| to traces
| match {
    span(name = "api.call") -> span(name = "db.query")
  }
```

The `->` operator means "followed by" - the second span starts after the first span starts.

### Timing Constraints

Use `within` to constrain time between spans:

```lmql
from spans()
| to traces
| match {
    span(name = "tool.call") -> span(name = "llm.completion") within 5s
  }
```

This matches when the second span starts within 5 seconds of the first.

### Named Bindings

Bind matched spans to names for later use:

```lmql
from spans()
| to traces
| match {
    a: span(name = "request") -> b: span(name = "response")
  }
| select
    trace.trace_id,
    a.duration_ms as request_time,
    b.duration_ms as response_time
```

### Chained Sequences

Match longer sequences:

```lmql
from spans()
| to traces
| match {
    span(name = "api.request")
    -> span(name = "auth.validate")
    -> span(name = "db.query")
  }
```

### NOT Patterns

Find traces that do NOT contain a pattern:

```lmql
from spans()
| to traces
| match {
    not span(status = "error")
  }
```

### Missing Steps

Find traces where an expected span is missing:

```lmql
from spans()
| to traces
| match {
    span(name = "checkout.start")
    and not span(name = "payment.complete") within 30s
  }
```

## Use Cases

### Incident Investigation

Find traces with error cascades:

```lmql
from spans()
| where span.start_time > ago(1h)
| to traces
| match {
    a: span(status = "error")
    -> b: span(status = "error") within 1s
  }
| select
    trace.trace_id,
    a.name as first_error,
    b.name as cascaded_error,
    a.attributes.error_message
| limit 50
```

### Find Root Cause of Slow Requests

```lmql
from spans()
| where span.start_time > ago(1h)
| to traces
| where trace.duration_ms > 2000
| match {
    slow: span(duration_ms > 1000)
  }
| select
    trace.trace_id,
    slow.name as slow_operation,
    slow.duration_ms,
    slow.resource.service_name
| sort slow.duration_ms desc
```

### LLM Agent Analysis

Find tool call patterns:

```lmql
from spans(project = "ai-agent")
| where span.start_time > ago(24h)
| to traces
| match {
    tool: span(name = "tool.call")
    -> llm: span(name = "llm.completion") within 20s
  }
| select
    trace.trace_id,
    tool.attributes.tool as tool_name,
    llm.attributes.model,
    llm.duration_ms
```

Find fallback patterns:

```lmql
from spans()
| to traces
| match {
    span(name = "llm.completion" and attributes.model = "gpt-4" and status = "error")
    -> span(name = "llm.completion" and attributes.model = "gpt-3.5-turbo")
  }
```

### Service Dependencies

Find cross-service traces:

```lmql
from spans()
| where span.start_time > ago(1h)
| to traces
| match {
    a: span(resource.service_name = "api")
    -> b: span(resource.service_name = "database")
  }
| summarize
    count() as traces,
    avg(b.duration_ms) as avg_db_time
  by a.name
```

### Identify Timeout Patterns

```lmql
from spans()
| to traces
| match {
    request: span(name = "http.request")
    -> timeout: span(attributes.error_type = "timeout")
  }
| select
    trace.trace_id,
    request.attributes.http_url,
    timeout.duration_ms
```

## Advanced Patterns

### Multiple Conditions in Patterns

```lmql
from spans()
| to traces
| match {
    span(name = "http.request"
         and attributes.method = "POST"
         and duration_ms > 500)
    -> span(name = "db.query" and duration_ms > 100)
  }
```

### Pattern with Aggregation

After matching, aggregate the results:

```lmql
from spans()
| where span.start_time > ago(24h)
| to traces
| match {
    span(name = "checkout.complete")
  }
| summarize
    count() as checkouts,
    p95(trace.duration_ms) as p95_latency
  by trace.root_service
```

### Debugging Failed Workflows

```lmql
from spans()
| where span.start_time > ago(1h)
| to traces
| match {
    start: span(name = "workflow.start")
    and not span(name = "workflow.complete") within 5m
  }
| select
    trace.trace_id,
    start.start_time,
    trace.duration_ms,
    trace.span_count
```

## Performance Considerations

### Filter Before Trace Conversion

Apply `where` clauses on spans before `to traces`:

```lmql
-- Good: filter spans first
from spans()
| where span.start_time > ago(1h)
| where span.resource.service_name = "api"
| to traces
| match { ... }

-- Less efficient: broader initial scan
from spans()
| where span.start_time > ago(24h)
| to traces
| match { ... }
```

### Use Time Constraints

The `within` clause helps prune the search space:

```lmql
-- More efficient with timing constraint
| match {
    span(name = "a") -> span(name = "b") within 5s
  }

-- Less efficient without
| match {
    span(name = "a") -> span(name = "b")
  }
```

### Limit Complex Patterns

Complex patterns with many spans are slower. Break them down if needed:

```lmql
-- Start with simpler patterns to narrow results
from spans()
| where span.start_time > ago(1h)
| to traces
| where trace.has_error = true
| match {
    span(status = "error")
  }
```

### Use EXPLAIN

Check pattern matching plans:

```lmql
explain
from spans()
| to traces
| match {
    span(name = "a") -> span(name = "b") within 5s
  }
```

## Next Steps

- [Filtering Spans](filtering-spans.md) - Filter spans before trace analysis
- [Aggregations](aggregations.md) - Aggregate trace data
- [Pattern Matching Reference](../language/patterns.md) - Complete pattern syntax
