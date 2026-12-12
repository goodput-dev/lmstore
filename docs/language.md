# LMQL language reference

LMQL is the query language of LMStore. This page describes the syntax the
parser in `crates/lmql-query` accepts today. Every ```lmql block here (and in
README.md and `documentation/docs/`) is parsed by
`crates/lmql-query/tests/doc_examples.rs`, so an example that stops parsing
fails CI.

The examples use the attributes of the OpenTelemetry GenAI semantic
conventions (`gen_ai.request.model`, `gen_ai.usage.input_tokens`, ...), as sent
by `scripts/screenshots/genai_spans.py`.

## 1. Design principles

1. Trace-native: relationships inside traces are first-class.
2. Explicit shapes: type transitions are visible and checked.
3. Pipelines read left to right: one stage per `|`.
4. Performance-aware: `--explain` and `--profile` show what a query does.

## 2. Core entities

LMQL operates on OpenTelemetry-aligned entities:

- Span: name, context IDs, parent, kind, timestamps, attributes, status, resource.
- Trace: the set of spans that share a `trace_id`.
- Event: one OTLP log record (`from events()`), such as a coding agent's
  `claude_code.api_request`.
- Metric point: one OTLP metric data point (`from metrics()`).

## 3. Stream types

- `SpanStream`: a stream of spans.
- `TraceStream`: spans grouped by `trace_id`.
- `TableStream`: an aggregated or projected table.

### Shape transitions

- `from spans(...)` gives a `SpanStream`
- `from traces(...)` gives a `TraceStream`
- `from events(...)` and `from metrics(...)` give a `TableStream` of records
- `toTraces` turns a `SpanStream` into a `TraceStream`
- `summarize ... by ...` gives a `TableStream`

Stages that do not fit the current shape are rejected before execution, for
example `having` on a `TableStream`.

## 4. Query structure

```ebnf
query        = { let_binding } , [ mode ] , source , { "|" , stage } ;
let_binding  = "let" , ident , "=" , ( span_match | expr ) , ";" ;
mode         = "batch" | "streaming" ;
source       = "from" , ( "spans" | "traces" | "events" | "metrics" ) , [ "(" , [ "project" , "=" , string ] , ")" ] ;
stage        = where | select | summarize | to_traces | match | window | having | sort | limit | anomaly ;
where        = "where" , expr ;
select       = "select" , [ "distinct" ] , ( "*" | projection , { "," , projection } ) ;
projection   = expr , [ "as" , ident ] ;
summarize    = "summarize" , agg_item , { "," , agg_item } , [ "by" , expr , { "," , expr } ] ;
agg_item     = [ ident , "=" ] , agg_func , "(" , [ "distinct" ] , [ "*" | expr ] , ")" ;
agg_func     = "count" | "sum" | "avg" | "min" | "max" | "p50" | "p90" | "p95" | "p99" ;
to_traces    = "toTraces" | "to_traces" ;
match        = "match" , "{" , pattern , "}" ;
pattern      = hierarchy | term , { "->" , term , [ "within" , duration ] } ;
term         = [ "not" ] , [ ident , ":" ] , "span" , "(" , [ expr ] , ")" ;
hierarchy    = ( "parent_of" | "child_of" | "ancestor_of" | "descendant_of" ) , "(" , term , "," , term , ")" ;
window       = "window" , ( "tumble" , "(" , duration , ")" | "hop" , "(" , duration , "," , duration , ")" ) , "on" , expr ;
having       = "having" , expr ;
sort         = "sort" , [ "by" ] , expr , [ "asc" | "desc" ] , { "," , expr , [ "asc" | "desc" ] } ;
limit        = "limit" , integer ;
duration     = integer , ( "ms" | "s" | "m" | "h" | "d" ) ;
diff_query   = "diff" , "(" , query , ")" , "vs" , "(" , query , ")" , { "|" , stage } ;
```

Comments start with `#` or `//` and run to the end of the line. Keywords are
case-insensitive. A query that starts with `SELECT` is parsed as SQL instead.

## 5. Expressions

### 5.1 Fields

Field paths start with `span.`, including inside `span(...)` match
predicates:

| Field | Meaning |
|---|---|
| `span.name`, `span.kind`, `span.status` | name, kind, status (`ok`, `unset` or `error: <message>`) |
| `span.start_time`, `span.end_time` | timestamps |
| `span.duration_ms`, `span.duration_ns` | duration |
| `span.trace_id`, `span.span_id`, `span.parent_id` | context IDs |
| `span.project` | project (`service.namespace`, `lmql.project` or `service.name` at ingest) |
| `span.service`, `span.resource.service_name` | the resource's `service.name` |
| `span.resource.<key>` | any resource attribute |
| `span.attributes.<key>` | any span attribute, e.g. `span.attributes.gen_ai.request.model` |

After `toTraces`, rows are traces: `trace.trace_id`, `trace.duration_ms`,
`trace.span_count`, `trace.error_count`, `trace.service_count`,
`trace.root_service`, `trace.root_span_name`. Spans bound in a `match`
(`a: span(...)`) are referenced as `a.name`, `a.status`, `a.attributes.<key>`.

### 5.2 Operators

- Comparison: `=`, `!=`, `<`, `<=`, `>`, `>=`
- Logical: `and`, `or`, `not`
- Arithmetic: `+`, `-`, `*`, `/`, `%`
- Sets and ranges: `x in (a, b)`, `x not in (a, b)`, `x between a and b`
- Nulls: `x is null`, `x is not null`
- Text: `x matches "regex"` (regular expression), `x match "words"` (full-text)
- `case when ... then ... else ... end`

Span status is stored as `ok`, `unset` or `error: <message>`, so select
failed spans with `span.status matches "^error"`.

### 5.3 Null behavior

A comparison against an attribute a span does not have is not reliably false
yet (`>` can let such spans through). Guard with `is not null`, or filter on
the operation first:

```lmql
from spans(project = "support")
| where span.attributes.gen_ai.usage.input_tokens is not null
    and span.attributes.gen_ai.usage.input_tokens > 2000
| select span.name, span.attributes.gen_ai.usage.input_tokens
| limit 10
```

### 5.4 Functions

- Time: `now()`, `ago(1h)`, `now() - 1d`, `date`, `year`, `month`, `day`, `hour`, `minute`, `second`
- Text: `lower`, `upper`, `trim`, `ltrim`, `rtrim`, `len`, `substr`, `concat`, `replace`, `split`,
  `contains`, `starts_with`, `ends_with`, `regex_match`, `regex_extract`
- Numbers: `abs`, `ceil`, `floor`, `round`, `sqrt`, `pow`, `log`
- Other: `coalesce`, `nullif`, `if`, `to_int`, `to_float`, `to_string`, `to_bool`

### 5.5 Aggregates

`summarize` takes `alias = aggregate(expr)` items and optional `by` keys.
Without an alias the column is named after the function and field
(`count`, `avg_duration_ms`).

- `count()` / `count(*)` count rows; `count(expr)` counts non-null values; `count(distinct expr)`
- `sum`, `avg`, `min`, `max`
- `p50`, `p90`, `p95`, `p99`

```lmql
from spans(project = "support")
| where span.attributes.gen_ai.operation.name = "chat"
| summarize
    calls = count(),
    input_tokens = sum(span.attributes.gen_ai.usage.input_tokens),
    output_tokens = sum(span.attributes.gen_ai.usage.output_tokens),
    p95_ms = p95(span.duration_ms)
  by span.attributes.gen_ai.request.model
```

Aliases cannot be keywords such as `traces`, `count` or `limit`.

## 6. Trace-structural semantics

`match` runs per trace, after `toTraces` or on `from traces(...)`.

```lmql
from spans(project = "support")
| toTraces
| match {
    llm: span(span.name matches "^chat")
    -> failed: span(span.status matches "^error") within 10s
  }
| select trace.trace_id, llm.name, failed.name, failed.status
| limit 20
```

### Structural operators

- `a -> b`: `b` starts after `a`; `within <duration>` bounds the gap
- `not span(...)`: the trace has no such span
- `parent_of(a, b)`, `child_of(a, b)`, `ancestor_of(a, b)`, `descendant_of(a, b)`

```lmql
from spans(project = "support")
| toTraces
| match {
    parent_of(span(span.name matches "^invoke_agent"), span(span.status matches "^error"))
  }
| limit 20
```

### Binding rules

1. A trace matches only if the whole pattern is satisfied.
2. Named bindings (`a: span(...)`) can be selected by downstream stages (`a.name`).
3. A trace with several matching span combinations yields one row per combination.

## 7. Let bindings

`let` names a span pattern before the query; `exists <name>` keeps traces
that contain such a span.

```lmql
let failed_tool = span(span.status matches "^error");
from traces(project = "support")
| where exists failed_tool
| limit 20
```

## 8. Windows and streaming

```lmql
streaming
from spans(project = "support")
| where span.status matches "^error"
| window tumble(5m) on span.start_time
| summarize failures = count() by span.attributes.gen_ai.tool.name
```

`window hop(5m, 1m) on span.start_time` gives overlapping windows.

## 9. Comparing two result sets

`diff` runs two queries and joins them on their group keys, adding
`<column>_baseline`, `<column>_comparison`, `<column>_delta` and
`<column>_delta_pct` columns.

```lmql
diff (
  from spans() | where span.attributes.gen_ai.request.model = "gpt-4o"
  | summarize p95_ms = p95(span.duration_ms) by span.service
) vs (
  from spans() | where span.attributes.gen_ai.request.model = "gpt-4o-mini"
  | summarize p95_ms = p95(span.duration_ms) by span.service
)
```

## 10. Explain and profile

`EXPLAIN` and `PROFILE` are not LMQL keywords. Ask for them alongside the
query instead:

```bash
lmstore query --explain '<query>'     # logical plan, pushdown, optimizations
lmstore query --profile '<query>'     # runs it with per-operator timings
curl -X POST localhost:8080/query/explain -H "Authorization: Bearer $KEY" \
  -H "Content-Type: application/json" -d '{"query": "<query>"}'
```

The plan shows the shape of each stage and the predicates pushed into the
segment scan (`pushdown=[...]`), including the time range.

## 11. Events and metrics

OTLP logs are stored as events and OTLP metrics as metric points, in the same
project as spans. Their fields are `event.`- and `metric.`-prefixed
(`event.name`, `event.time`, `event.attributes.<key>`, `metric.name`,
`metric.value`, `metric.attributes.<key>`, ...); the full list is in
[OTLP ingest](../documentation/docs/api/otlp-ingest.md#event-and-metric-fields).

```lmql
from events(project = "claude-code")
| where event.name = "claude_code.api_request" and event.time > ago(7d)
| summarize calls = count(), cost = sum(event.attributes.cost_usd)
  by event.attributes.model
```

```lmql
from metrics()
| where metric.name = "claude_code.token.usage"
| summarize tokens = sum(metric.value) by metric.attributes.type
```

## 12. Known limitations

- `sort` and `where` after `summarize` or `select` do not take effect yet;
  sort spans before projecting them.
- `summarize` directly after `match` returns zero rows; use `select` with the
  bound spans.
- `events()` and `metrics()` support `where`, `select`, `sort`,
  `summarize ... by` and `limit`; trace operators (`toTraces`, `match`) apply
  to spans only.

## 13. Errors

Parse errors give the line and column of the first unexpected token, for
example `parse error at line 1, column 32: expected end of query, found contains`.
Type errors name the stage and the stream shape it was given.
