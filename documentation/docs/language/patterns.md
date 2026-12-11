# Pattern Matching

LMQL supports structural pattern matching to find sequences and relationships within traces.

## The MATCH Operator

The `match` stage finds structural patterns within traces. It runs on a TraceStream, so use `toTraces` (or `from traces()`) first. General form (`[...]` marks optional parts):

```text
from spans()
| toTraces
| match {
    [name:] span(<predicate>) -> [name:] span(<predicate>) [within <duration>]
  }
```

Inside `span(...)`, fields are written with the `span.` prefix exactly as in `where` (`span(span.name = "db.query")`). A bare field such as `span(name = "db.query")` evaluates to null and never matches.

A `match` block holds a single pattern: one `span(...)`, a `->` chain, a negated `not span(...)` (matches traces that contain no such span), or a hierarchy operator (`parent_of(span(...), span(...))`, `child_of`, `ancestor_of`, `descendant_of`). Combining patterns with `and`, `,` or `where` inside the braces, quantifiers such as `{n,m}`, and referencing one bound span from another pattern's predicate are not supported yet.

## Basic Patterns

### Single Span Pattern

Match spans with a predicate:

```lmql
from spans()
| toTraces
| match {
    span(span.name = "http.request")
  }
```

### Sequence Pattern

Match spans that occur in sequence:

```lmql
from spans()
| toTraces
| match {
    span(span.name = "api.call") -> span(span.name = "db.query")
  }
```

The `->` operator means "followed by" - the second span starts after the first span starts.

## Timing Constraints

### WITHIN Clause

Constrain the time between spans:

```lmql
from spans()
| toTraces
| match {
    span(span.name = "tool.call") -> span(span.name = "llm.completion") within 5s
  }
```

This matches when the second span starts within 5 seconds of the first span ending.

### Duration Units

- `ms` - milliseconds
- `s` - seconds
- `m` - minutes
- `h` - hours

```text
within 500ms
within 5s
within 2m
```

## Pattern Bindings

Bind matched spans to names for later reference:

```lmql
from spans()
| toTraces
| match {
    a: span(span.name = "request") -> b: span(span.name = "response")
  }
| select a.duration_ms as request_time, b.duration_ms as response_time
```

## Complex Predicates

Use any valid predicate in span patterns:

```lmql
from spans()
| toTraces
| match {
    span(span.name = "http.request" and span.attributes.method = "POST")
    -> span(span.name = "db.query" and span.duration_ms > 100)
  }
```

## NOT Patterns

Match traces that do NOT contain a pattern:

```lmql
from spans()
| toTraces
| match {
    not span(span.status matches "^error")
  }
```

## Chained Sequences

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

## Use Cases

### Find Slow API Chains

```lmql
from spans()
| where span.start_time > ago(1h)
| toTraces
| match {
    a: span(span.name = "api.request")
    -> b: span(span.name = "db.query" and span.duration_ms > 500)
  }
| select
    a.trace_id,
    a.duration_ms as api_time,
    b.duration_ms as db_time
```

### Find Missing Steps

Find traces where an expected span is missing. Name the span patterns with `let` and test for them with `exists` / `not exists`:

```lmql
let checkout = span(span.name = "checkout.start");
let payment = span(span.name = "payment.complete");
from spans()
| toTraces
| where exists checkout and not exists payment
```

This checks the whole trace and has no time bound. Combining patterns with `and` inside `match { ... }` is not supported yet, and a negated pattern on the right of `->` (`span(...) -> not span(...) within 30s`) parses but currently never matches.

### Find Error Cascades

```lmql
from spans()
| toTraces
| match {
    span(span.name = "upstream.call" and span.status matches "^error")
    -> span(span.status matches "^error") within 1s
  }
```

### LLM Tool Usage Patterns

```lmql
from spans(project = "ai-agent")
| toTraces
| match {
    tool: span(span.name = "tool.call" and span.attributes.tool = "browser")
    -> llm: span(span.name = "llm.completion" and span.attributes.model = "gpt-4")
    within 20s
  }
| select tool.resource.service_name as service, llm.duration_ms as completion_ms
```

## Performance Considerations

- Pattern matching operates on TraceStream (use `toTraces` first)
- Complex patterns with many spans may be slower
- Use time-based `where` clauses before `toTraces` to limit input
- The `within` clause helps prune the search space
