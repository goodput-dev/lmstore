# LMQL Language Specification (v1)

## 1. Design principles

1. Trace-native: relationships inside traces are first-class.
2. Explicit shapes: type transitions are visible and checked.
3. Composable: queries are reusable and parameterizable.
4. Performance-aware: users can predict and inspect execution.

## 2. Core entities

LMQL operates on OpenTelemetry-aligned entities:
- Span: name, context IDs, parent, kind, timestamps, attributes, events, links, status.
- Trace: rooted set of causally related spans.
- Event: timestamped annotation attached to a span.
- Link: causal reference to another span (same or different trace).

## 3. Stream types

- `SpanStream`: row-like stream of spans.
- `TraceStream`: grouped stream keyed by `trace_id` with span collections.
- `TableStream`: aggregated/tabular projection.

### Shape transitions

- `from spans(...)` => `SpanStream`
- `from traces(...)` => `TraceStream`
- `to traces by trace_id` => `TraceStream`
- `summarize ... by ...` => `TableStream`

Invalid operator-shape combinations are compile-time errors.

## 4. Query structure

LMQL uses left-to-right pipeline stages:

```ebnf
query        = [ mode ] , source , { "|" , stage } ;
mode         = "mode" , ( "batch" | "streaming" ) ;
source       = "from" , source_call ;
source_call  = spans_source | traces_source ;
spans_source = "spans" , "(" , [ arg_list ] , ")" ;
traces_source= "traces" , "(" , [ arg_list ] , ")" ;
stage        = where | let | match | to_traces | summarize | project | sort | limit | window | watermark ;
where        = "where" , bool_expr ;
let          = "let" , ident , [ "(" , param_list , ")" ] , "=" , expr ;
match        = "match" , "{" , pattern_expr , "}" ;
to_traces    = "to" , "traces" , "by" , ident ;
summarize    = "summarize" , agg_list , [ "by" , expr_list ] ;
window       = "window" , ( tumble | hop ) , "on" , time_expr ;
watermark    = "watermark" , time_expr , "lag" , duration ;
project      = "select" , expr_list ;
sort         = "sort" , sort_key_list ;
limit        = "limit" , integer ;

arg_list     = arg , { "," , arg } ;
arg          = ident , "=" , expr ;
param_list   = ident , { "," , ident } ;
expr_list    = expr , { "," , expr } ;
agg_list     = agg_expr , { "," , agg_expr } ;
agg_expr     = agg_func , "(" , expr , ")" , [ "as" , ident ] ;
sort_key_list= sort_key , { "," , sort_key } ;
sort_key     = expr , [ "asc" | "desc" ] ;
bool_expr    = expr ;
expr         = literal | field_ref | func_call | "(" , expr , ")" | expr , op , expr ;
pattern_expr = span_match , { "->" , span_match , [ "within" , duration ] } ;
span_match   = [ ident , ":" ] , "span" , "(" , bool_expr , ")" ;
time_expr    = field_ref | func_call ;
duration     = integer , ( "s" | "m" | "h" | "d" ) ;
integer      = digit , { digit } ;
tumble       = "tumble" , "(" , duration , ")" ;
hop          = "hop" , "(" , duration , "," , duration , ")" ;
```

## 5. Expressions

### 5.1 Field scopes

- `span.<field>`
- `span.attributes.<key>`
- `resource.<attr>`
- `event.<attr>`
- `link.<attr>`
- `trace:<intrinsic>` (e.g. `trace:duration`, `trace:rootName`, `trace:rootService`)

Trace intrinsics use colon notation to distinguish computed trace-level properties from span field paths.

### 5.2 Predicate operators

- Comparison: `=`, `!=`, `<`, `<=`, `>`, `>=`
- Logical: `and`, `or`, `not`
- Set/text: `in`, `includes`, `matches`
  - `expr in (value1, value2, ...)` - set membership
  - `array_field includes value` - array contains element
  - `string_field matches "regex"` - regex match

### 5.3 Null behavior

Comparisons with null yield false unless explicitly handled with `is null`/`is not null`.

### 5.4 Canonical field naming

LMQL examples and conformance tests MUST use explicit scoped paths.
- Use `span.ts` for event-time filtering.
- Use `span.duration_ms` for span duration.
- Use `span.attributes.<key>` for arbitrary attributes.
- Avoid unscoped shorthands such as bare `ts`, `duration_ms`, or `attrs.*` in normative examples.
Exception: inside `span(...)` match predicates, field names are implicitly span-scoped.

### 5.5 Built-in functions

#### Time functions
- `now()` - current timestamp
- `day(timestamp)` - extract day from timestamp
- `hour(timestamp)` - extract hour from timestamp

#### Aggregation functions
- `count(*)` - count rows
- `count(expr)` - count non-null values
- `sum(expr)`, `avg(expr)`, `min(expr)`, `max(expr)` - basic aggregations
- `p50(expr)`, `p95(expr)`, `p99(expr)` - percentile functions

## 6. Trace-structural semantics

LMQL introduces trace match expressions.

```lmql
match {
  span(<predA>) -> span(<predB>) within 20s
}
```

### Structural operators

- `parent_of(a, b)`
- `child_of(a, b)`
- `ancestor_of(a, b)`
- `descendant_of(a, b)`
- `before(a, b)` / `after(a, b)`

These operate within trace scope unless otherwise specified.

### Binding and evaluation rules

1. `match` evaluates per trace candidate.
2. Named bindings (`a: span(...)`) are immutable and can be referenced later in the same `match` block or downstream stages.
3. Sequence operator `->` enforces timestamp order by default; explicit parent/child constraints are separate predicates.
4. `within <duration>` applies to adjacent sequence terms unless grouped.
5. A trace matches only if the full pattern is satisfied.
6. Self-referential bindings (`a: span(... and a.field ...)`) are evaluated with the binding available within its own predicate scope for cross-field correlation.
7. Bound span variables (`p`, `c`, etc.) provide direct access to span fields without the `span.` prefix (e.g., `p.name` instead of `p.span.name`).

## 7. Reuse and parameterization

```lmql
let high_latency(threshold_ms) = span(name = "llm.completion" and duration_ms > threshold_ms);

from traces(project = "support")
| where exists high_latency(1500)
| summarize count(*) as high_latency_trace_count
```

`let` bindings are immutable and lexically scoped.

## 8. Windows and streaming

```lmql
mode streaming
from spans(project = "checkout")
| where span.attributes.http.status_code >= 500
| window hop(5m, 30s) on span.ts
| summarize count(*) as err by resource.service.name
| where err > 20
```

Streaming semantics:
- watermark controls late data tolerance,
- windows are deterministic per watermark policy,
- outputs can be configured as append or upsert.

If no watermark is provided in `mode streaming`, the engine default watermark policy MUST be documented and surfaced in `EXPLAIN`.

## 9. Projection and aggregation

```lmql
from spans(project = "checkout")
| where span.ts >= now() - 1d
| to traces by trace_id
| summarize
    count(*) as traces,
    p95(span.duration_ms) as p95
  by resource.service.name, day(span.ts)
| sort p95 desc
| limit 100
```

## 10. Explain and profile

- `EXPLAIN <query>` returns logical and physical plans.
- `PROFILE <query>` returns per-operator runtime metrics:
  - rows in/out
  - bytes scanned
  - index hit ratio
  - wall/CPU time

`EXPLAIN` output MUST indicate:
- shape transitions,
- pushdown predicates,
- index candidates considered and selected,
- estimated scan bytes.

## 11. Examples beyond BTQL-style querying

### A. Ordered causal pattern

```lmql
from spans(project = "agent-prod")
| to traces by trace_id
| match {
    span(name = "tool.call" and attributes.tool = "browser")
    -> span(name = "llm.completion" and attributes.model = "fallback") within 20s
  }
| select trace_id, trace:duration
```

### B. Parent-child scoped failures

```lmql
from spans(project = "payments")
| to traces by trace_id
| where exists span p where p.name = "agent.step" and p.attributes.tool = "payments"
| where exists child c of p where c.status = "error"
| select trace_id, p.span_id
```

### C. Cross-span correlation

```lmql
from spans(project = "checkout")
| to traces by trace_id
| match {
    a: span(name = "tool.result" and a.attributes.status_code = 429)
    -> b: span(name = "llm.completion" and b.attributes.model != a.attributes.model)
  }
| select trace_id, a.attributes.model as primary_model, b.attributes.model as fallback_model
```

## 12. Determinism and ordering

1. Unless a `sort` stage is present, row order is undefined.
2. Pagination requires deterministic ordering keys.
3. Snapshot timestamp or snapshot ID MUST be part of execution context for repeatable batch queries.

## 13. Errors

LMQL errors are classified as:
- `E_PARSE_*`: syntax and tokenization failures.
- `E_TYPE_*`: shape/type mismatch.
- `E_PLAN_*`: impossible or disallowed plan.
- `E_RUNTIME_*`: execution-time failures.

Each error MUST include message, stage, and position when available.
