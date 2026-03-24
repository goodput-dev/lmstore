# Pattern Matching

LMQL supports structural pattern matching to find sequences and relationships within traces.

## The MATCH Operator

The `match` operator finds structural patterns within traces:

```lmql
from spans()
| to traces
| match {
    span(predicate) -> span(predicate) [within duration]
  }
```

## Basic Patterns

### Single Span Pattern

Match spans with a predicate:

```lmql
from spans()
| to traces
| match {
    span(name = "http.request")
  }
```

### Sequence Pattern

Match spans that occur in sequence:

```lmql
from spans()
| to traces
| match {
    span(name = "api.call") -> span(name = "db.query")
  }
```

The `->` operator means "followed by" - the second span starts after the first span starts.

## Timing Constraints

### WITHIN Clause

Constrain the time between spans:

```lmql
from spans()
| to traces
| match {
    span(name = "tool.call") -> span(name = "llm.completion") within 5s
  }
```

This matches when the second span starts within 5 seconds of the first span ending.

### Duration Units

- `s` - seconds
- `m` - minutes
- `h` - hours

```lmql
within 500ms
within 5s
within 2m
```

## Pattern Bindings

Bind matched spans to names for later reference:

```lmql
from spans()
| to traces
| match {
    a: span(name = "request") -> b: span(name = "response")
  }
| select a.duration_ms as request_time, b.duration_ms as response_time
```

## Complex Predicates

Use any valid predicate in span patterns:

```lmql
from spans()
| to traces
| match {
    span(name = "http.request" and attributes.method = "POST")
    -> span(name = "db.query" and duration_ms > 100)
  }
```

## NOT Patterns

Match traces that do NOT contain a pattern:

```lmql
from spans()
| to traces
| match {
    not span(status = "error")
  }
```

## Chained Sequences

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

## Use Cases

### Find Slow API Chains

```lmql
from spans()
| where span.start_time > ago(1h)
| to traces
| match {
    a: span(name = "api.request")
    -> b: span(name = "db.query" and duration_ms > 500)
  }
| select
    trace.trace_id,
    a.duration_ms as api_time,
    b.duration_ms as db_time
```

### Find Missing Steps

Find traces where an expected span is missing:

```lmql
from spans()
| to traces
| match {
    span(name = "checkout.start")
    and not span(name = "payment.complete") within 30s
  }
```

### Find Error Cascades

```lmql
from spans()
| to traces
| match {
    span(name = "upstream.call" and status = "error")
    -> span(status = "error") within 1s
  }
```

### LLM Tool Usage Patterns

```lmql
from spans(project = "ai-agent")
| to traces
| match {
    span(name = "tool.call" and attributes.tool = "browser")
    -> span(name = "llm.completion" and attributes.model = "gpt-4")
    within 20s
  }
| summarize count() by trace.root_service
```

## Performance Considerations

- Pattern matching operates on TraceStream (use `to traces` first)
- Complex patterns with many spans may be slower
- Use time-based `where` clauses before `to traces` to limit input
- The `within` clause helps prune the search space
