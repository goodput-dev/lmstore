# Trace Analysis

This guide covers analyzing complete traces, finding patterns, and understanding request flows in LMQL.

## Understanding Traces

### From Spans to Traces

Spans are individual operations. Traces are collections of related spans that form a complete request. Use `toTraces` to work with complete traces:

```lmql
from spans()
| where span.start_time > ago(1h)
| toTraces
```

### Stream Types

LMQL uses explicit stream types:

- **SpanStream** - Individual spans (default from `from spans()`)
- **TraceStream** - Complete traces (after `toTraces`)
- **TableStream** - Aggregated results (after `summarize`)

### Trace Intrinsics

After `toTraces`, you can access trace-level properties (`trace.trace_id`,
`trace.duration_ms`, `trace.span_count`, `trace.error_count`,
`trace.service_count`, `trace.root_service`, `trace.root_span_name`):

```lmql
from spans()
| toTraces
| select
    trace.trace_id,
    trace.duration_ms,     # Total trace duration
    trace.span_count,      # Number of spans in trace
    trace.root_service     # Service of the root span
```

## Basic Trace Queries

### Find Slow Traces

```lmql
from spans()
| where span.start_time > ago(1h)
| toTraces
| where trace.duration_ms > 1000
| select trace.trace_id, trace.duration_ms, trace.span_count
| sort trace.duration_ms desc
| limit 20
```

### Find Traces with Errors

```lmql
from spans()
| where span.start_time > ago(1h)
| toTraces
| where trace.error_count > 0
| select trace.trace_id, trace.duration_ms
```

### Filter by Root Service

```lmql
from spans()
| where span.start_time > ago(1h)
| toTraces
| where trace.root_service = "api-gateway"
```

## Pattern Matching

Pattern matching finds structural relationships within traces using the `match` operator.
`match` runs on a TraceStream, so it always comes after `toTraces` (or `from traces()`).
Fields inside `span(...)` predicates are written with the `span.` prefix, just like in `where`.

### Single Span Patterns

Find traces containing a specific span:

```lmql
from spans()
| toTraces
| match {
    span(span.name = "http.request")
  }
```

### Sequence Patterns

Find spans that occur in order using `->`:

```lmql
from spans()
| toTraces
| match {
    span(span.name = "api.call") -> span(span.name = "db.query")
  }
```

The `->` operator means "followed by" - the second span starts after the first span starts.

### Timing Constraints

Use `within` to constrain time between spans:

```lmql
from spans()
| toTraces
| match {
    span(span.name = "tool.call") -> span(span.name = "llm.completion") within 5s
  }
```

This matches when the second span starts within 5 seconds of the first.

### Named Bindings

Bind matched spans to names for later use:

```lmql
from spans()
| toTraces
| match {
    a: span(span.name = "request") -> b: span(span.name = "response")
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
| toTraces
| match {
    span(span.name = "api.request")
    -> span(span.name = "auth.validate")
    -> span(span.name = "db.query")
  }
```

### NOT Patterns

Find traces that do NOT contain a pattern:

```lmql
from spans()
| toTraces
| match {
    not span(span.status matches "^error")
  }
```

### Missing Steps

Find traces where an expected span is missing by chaining a positive `match`
with a negative one:

```lmql
from spans()
| toTraces
| match {
    span(span.name = "checkout.start")
  }
| match {
    not span(span.name = "payment.complete")
  }
```

Combining patterns with `and` inside one `match` block, or bounding an absence
with `within` (e.g. "no `payment.complete` within 30s of `checkout.start`"), is
not supported yet.

## Use Cases

### Incident Investigation

Find traces with error cascades:

```lmql
from spans()
| where span.start_time > ago(1h)
| toTraces
| match {
    a: span(span.status matches "^error")
    -> b: span(span.status matches "^error") within 1s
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
| toTraces
| where trace.duration_ms > 2000
| match {
    slow: span(span.duration_ms > 1000)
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
| toTraces
| match {
    tool: span(span.name = "tool.call")
    -> llm: span(span.name = "llm.completion") within 20s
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
| toTraces
| match {
    span(span.name = "llm.completion" and span.attributes.model = "gpt-4" and span.status matches "^error")
    -> span(span.name = "llm.completion" and span.attributes.model = "gpt-3.5-turbo")
  }
```

### Service Dependencies

Find cross-service traces:

```lmql
from spans()
| where span.start_time > ago(1h)
| toTraces
| match {
    a: span(span.resource.service_name = "api")
    -> b: span(span.resource.service_name = "database")
  }
| summarize
    trace_count = count(),
    avg_db_time = avg(b.duration_ms)
  by a.name
```

### Identify Timeout Patterns

```lmql
from spans()
| toTraces
| match {
    request: span(span.name = "http.request")
    -> timeout: span(span.attributes.error_type = "timeout")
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
| toTraces
| match {
    span(span.name = "http.request"
         and span.attributes.method = "POST"
         and span.duration_ms > 500)
    -> span(span.name = "db.query" and span.duration_ms > 100)
  }
```

### Pattern with Aggregation

After matching, aggregate the results:

```lmql
from spans()
| where span.start_time > ago(24h)
| toTraces
| match {
    span(span.name = "checkout.complete")
  }
| summarize
    checkouts = count(),
    p95_latency = p95(trace.duration_ms)
  by trace.root_service
```

### Debugging Failed Workflows

```lmql
from spans()
| where span.start_time > ago(1h)
| toTraces
| match {
    start: span(span.name = "workflow.start")
  }
| match {
    not span(span.name = "workflow.complete")
  }
| select
    trace.trace_id,
    start.start_time,
    trace.duration_ms,
    trace.span_count
```

## Performance Considerations

### Filter Before Trace Conversion

Apply `where` clauses on spans before `toTraces`:

```lmql
# Good: filter spans first
from spans()
| where span.start_time > ago(1h)
| where span.resource.service_name = "api"
| toTraces
| match { span(span.name = "db.query") }
```

```lmql
# Less efficient: broader initial scan
from spans()
| where span.start_time > ago(24h)
| toTraces
| match { span(span.name = "db.query") }
```

### Use Time Constraints

The `within` clause helps prune the search space:

```lmql
# More efficient with timing constraint
from spans()
| toTraces
| match {
    span(span.name = "a") -> span(span.name = "b") within 5s
  }
```

```lmql
# Less efficient without
from spans()
| toTraces
| match {
    span(span.name = "a") -> span(span.name = "b")
  }
```

### Limit Complex Patterns

Complex patterns with many spans are slower. Break them down if needed:

```lmql
# Start with simpler patterns to narrow results
from spans()
| where span.start_time > ago(1h)
| toTraces
| where trace.error_count > 0
| match {
    span(span.status matches "^error")
  }
```

### Use EXPLAIN

`EXPLAIN` is not an LMQL stage; check pattern matching plans with the CLI's
`--explain` flag (or `POST /query/explain`):

```bash
lmstore query --explain 'from spans()
| toTraces
| match {
    span(span.name = "a") -> span(span.name = "b") within 5s
  }'
```

## Next Steps

- [Filtering Spans](filtering-spans.md) - Filter spans before trace analysis
- [Aggregations](aggregations.md) - Aggregate trace data
- [Pattern Matching Reference](../language/patterns.md) - Complete pattern syntax
