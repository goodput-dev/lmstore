# LMQL Language Reference

Complete reference for the LMQL (Language for Monitoring Query Language) query syntax.

## Table of Contents

- [Query Structure](#query-structure)
- [Data Sources](#data-sources)
- [Pipeline Stages](#pipeline-stages)
- [Field References](#field-references)
- [Operators](#operators)
- [Functions](#functions)
- [Pattern Matching](#pattern-matching)
- [Window Functions](#window-functions)
- [Anomaly Detection](#anomaly-detection)
- [Advanced Features](#advanced-features)

---

## Query Structure

### Basic Pipeline

LMQL queries use a left-to-right pipeline syntax:

```text
[let <name> = span(<predicate>); ...]
[batch | streaming] from <source>
| <stage>
| <stage>
...
```

### Complete Query Example

```lmql
from spans(project = "myapp")
| where span.start_time > ago(1h)
| where span.duration_ms > 100
| toTraces
| summarize request_count = count() by trace.root_service
| sort request_count desc
| limit 10
```

### Query Modes

Queries can specify an execution mode by putting `batch` or `streaming` before `from` (there is no `mode` keyword):

```lmql
# Batch mode (default): process all data at once
batch from spans()
| where span.duration_ms > 100
```

```lmql
# Streaming mode: continuous processing
streaming from spans()
| where span.duration_ms > 100
```

---

## Data Sources

### spans()

Query individual spans:

```lmql
from spans()
```

```lmql
from spans(project = "myapp")
```

The only source argument is `project`. To narrow by service, filter with `where`:

```lmql
from spans(project = "myapp")
| where span.resource.service_name = "api"
```

### traces()

Query complete traces (pre-grouped spans):

```lmql
from traces()
```

```lmql
from traces(project = "myapp")
```

### File Sources and Table References

Not supported in LMQL syntax yet: `from` accepts only `spans()` and `traces()`. The following forms are planned but are rejected by the parser today:

```text
from csv('path/to/file.csv') | where column_name > 100
from parquet('path/to/file.parquet') | select col1, col2, col3
from my_table | where id > 100
```

---

## Pipeline Stages

### WHERE - Filtering

Filter rows based on predicates:

```lmql
from spans()
| where span.name = "http.request"
| where span.duration_ms > 100 and span.status matches "^error"
```

`span.status` is rendered as `ok`, `unset`, or `error: <message>`, so match errors with the regex `^error` rather than `= "error"`.

### SELECT - Projection

Project specific fields with optional aliases:

```lmql
from spans()
| select span.name, span.duration_ms
```

```lmql
# With aliases
from spans()
| select
    span.name as operation,
    span.duration_ms / 1000.0 as latency_sec
```

```lmql
# Select distinct values
from spans()
| select distinct span.name
```

### toTraces - Stream Conversion

Convert SpanStream to TraceStream:

```lmql
from spans()
| where span.start_time > ago(1h)
| toTraces
| where trace.span_count > 5
```

### SUMMARIZE - Aggregation

Aggregate data with optional grouping:

```lmql
# Global aggregation
from spans()
| summarize total = count(), avg_latency = avg(span.duration_ms)
```

```lmql
# With grouping
from spans()
| summarize
    requests = count(),
    p95_latency = p95(span.duration_ms)
  by span.resource.service_name
```

```lmql
# Multiple group keys
from spans()
| summarize spans_n = count() by span.resource.service_name, span.name
```

Aliases are written `alias = agg(expr)` (not `agg(expr) as alias`). Without an alias the column gets a default name such as `count` or `avg_duration_ms`. Group-by keys cannot be aliased.

### HAVING - Post-Aggregation Filtering

Not supported yet: the parser accepts a `having` stage, but the engine rejects it at execution time on every stream type.

```text
from spans()
| summarize cnt = count() by span.name
| having cnt > 100
```

### SORT - Ordering

Sort results:

```lmql
from spans()
| sort span.duration_ms desc
```

```lmql
# Multiple sort keys
from spans()
| sort span.start_time asc, span.name
```

### LIMIT - Row Limiting

Limit output rows:

```lmql
from spans()
| sort span.duration_ms desc
| limit 10
```

---

## Field References

### Span Fields

| Field | Type | Description |
|-------|------|-------------|
| `span.name` | string | Operation name |
| `span.trace_id` | string | Trace identifier |
| `span.span_id` | string | Span identifier |
| `span.parent_id` | string | Parent span ID (null for root) |
| `span.start_time` | timestamp | Start timestamp |
| `span.end_time` | timestamp | End timestamp |
| `span.duration_ms` | int | Duration in milliseconds |
| `span.duration_ns` | int | Duration in nanoseconds |
| `span.status` | string | Status: `ok`, `unset`, or `error: <message>` |
| `span.kind` | string | Span kind (server, client, etc.) |
| `span.project` | string | Project name |
| `span.service` | string | Service name (same as `service.name`) |
| `span.resource.service_name` | string | Service name |
| `span.resource.<attr>` | any | Other resource attribute |
| `span.attributes.<key>` | any | Custom attribute (dotted keys allowed, e.g. `span.attributes.gen_ai.operation.name`) |

Fields must always carry the `span.` prefix, including inside `span(...)` match predicates. There is no `span.ts` (use `span.start_time`), and bare `resource.x`, `attributes.x` or `duration_ms` evaluate to null.

### Trace Intrinsics

Available after `toTraces` (or when querying `from traces()`):

| Field | Type | Description |
|-------|------|-------------|
| `trace.trace_id` | string | Trace identifier |
| `trace.span_count` | int | Number of spans |
| `trace.duration_ms` | int | Total trace duration |
| `trace.service_count` | int | Distinct services |
| `trace.error_count` | int | Error span count |
| `trace.root_span_name` | string | Root operation name |
| `trace.root_service` | string | Root service name |

---

## Operators

### Comparison Operators

| Operator | Description | Example |
|----------|-------------|---------|
| `=` | Equal | `span.name = "http.request"` |
| `!=` | Not equal | `span.status != "ok"` |
| `<` | Less than | `span.duration_ms < 100` |
| `<=` | Less or equal | `span.duration_ms <= 100` |
| `>` | Greater than | `span.duration_ms > 500` |
| `>=` | Greater or equal | `span.duration_ms >= 500` |

### Logical Operators

| Operator | Description | Example |
|----------|-------------|---------|
| `and` | Logical AND | `a = 1 and b = 2` |
| `or` | Logical OR | `a = 1 or a = 2` |
| `not` | Logical NOT | `not span.status matches "^error"` |

Precedence: `not` > `and` > `or`

### Set Operators

| Operator | Example |
|----------|---------|
| `in` | `span.name in ("http.request", "db.query")` |
| `not in` | `span.name not in ("health.check")` |

```lmql
from spans()
| where span.name in ("http.request", "db.query")
```

### Text Operators

| Operator / Function | Description | Example |
|---------------------|-------------|---------|
| `match` | Full-text search (Tantivy indexed) | `span.attributes.message match "error timeout"` |
| `matches` | Regex match | `span.name matches "http\\..*"` |
| `contains(s, x)` | Substring test | `contains(span.name, "http")` |
| `starts_with(s, x)` | Prefix test | `starts_with(span.name, "db.")` |
| `ends_with(s, x)` | Suffix test | `ends_with(span.name, ".query")` |

There is no infix `contains`, `starts with`, `ends with` or `like`; use the functions.

```lmql
from spans()
| where starts_with(span.name, "db.") and span.name matches "\\.query$"
```

### Range Operators

| Operator | Example |
|----------|---------|
| `between` | `span.duration_ms between 100 and 500` |
| `not between` | `span.duration_ms not between 100 and 500` |

```lmql
from spans()
| where span.start_time between ago(2h) and ago(1h)
```

### Null Handling

```lmql
from spans()
| where span.parent_id is null       # Root spans only
| where span.attributes.user_id is not null
```

### Arithmetic Operators

| Operator | Description |
|----------|-------------|
| `+` | Addition |
| `-` | Subtraction |
| `*` | Multiplication |
| `/` | Division |
| `%` | Modulo |

```lmql
from spans()
| select
    span.duration_ms / 1000.0 as seconds,
    (span.end_time - span.start_time) as duration
```

---

## Functions

### Aggregation Functions

| Function | Description |
|----------|-------------|
| `count()` / `count(*)` | Count rows |
| `count(<field>)` | Count non-null values |
| `count(distinct <field>)` | Count unique values |
| `sum(<field>)` | Sum values |
| `avg(<field>)` | Average value |
| `min(<field>)` | Minimum value |
| `max(<field>)` | Maximum value |
| `p50(<field>)` | 50th percentile |
| `p90(<field>)` | 90th percentile |
| `p95(<field>)` | 95th percentile |
| `p99(<field>)` | 99th percentile |

No other aggregates exist (no `count_distinct`, `percentile`, `stddev`, `p75`, `rate`, `first`, ...).

### Time Functions

| Function | Description |
|----------|-------------|
| `now()` | Current timestamp |
| `ago(1h)` | Timestamp 1 hour ago (also `now() - 1h`) |
| `date(ts)` | Extract date |
| `year(ts)`, `month(ts)`, `day(ts)` | Extract date parts |
| `hour(ts)`, `minute(ts)`, `second(ts)` | Extract time parts |

```lmql
from spans()
| where span.start_time > ago(24h)
| summarize spans_n = count() by date(span.start_time), hour(span.start_time)
```

**Duration literals:** `ms` (milliseconds), `s` (seconds), `m` (minutes), `h` (hours), `d` (days)

### String Functions

| Function | Description | Example |
|----------|-------------|---------|
| `concat(...)` | Concatenate | `concat(a, "/", b)` |
| `lower(s)` | Lowercase | `lower(span.name)` |
| `upper(s)` | Uppercase | `upper(span.name)` |
| `trim(s)` | Trim whitespace | `trim(span.message)` |
| `ltrim(s)` | Left trim | `ltrim(span.name)` |
| `rtrim(s)` | Right trim | `rtrim(span.name)` |
| `substring(s, start, len)` / `substr` | Substring (0-based start) | `substring(span.name, 0, 10)` |
| `length(s)` / `len` | String length | `length(span.name)` |
| `replace(s, old, new)` | Replace | `replace(span.name, ".", "_")` |
| `split(s, delim)` | Split (parts rejoined with `,`) | `split(span.name, ".")` |
| `contains(s, x)` | Substring test | `contains(span.name, "http")` |
| `starts_with(s, x)` / `ends_with(s, x)` | Prefix / suffix test | `starts_with(span.name, "db.")` |
| `regex_match(s, re)` | Regex test | `regex_match(span.name, "^chat")` |
| `regex_extract(s, re[, group])` | Regex capture | `regex_extract(span.name, "^(\\w+)", 1)` |

### Math Functions

| Function | Description |
|----------|-------------|
| `abs(x)` | Absolute value |
| `floor(x)` | Round down |
| `ceil(x)` | Round up |
| `round(x)` | Round to nearest |
| `sqrt(x)` | Square root |
| `pow(x, y)` | Exponentiation |
| `log(x)` | Natural logarithm |
| `log(x, base)` | Logarithm with base |

### Conditional Functions

```lmql
from spans()
| select
    coalesce(span.attributes.user_id, "unknown") as user_id,       # first non-null
    nullif(span.attributes.retry_count, 0) as retries,              # null if equal
    if(span.duration_ms > 500, "slow", "fast") as speed,            # conditional
    case
      when span.duration_ms < 100 then "fast"
      when span.duration_ms < 500 then "normal"
      else "slow"
    end as speed_category
```

### Type Conversion

`to_int` / `int`, `to_float` / `float`, `to_string` / `str`, `to_bool` / `bool`:

```lmql
from spans()
| select
    to_int(span.attributes.retry_count) as retries,
    to_float(span.duration_ms) / 1000.0 as seconds,
    to_string(span.attributes.user_id) as user_id,
    to_bool(span.attributes.is_retry) as is_retry
```

---

## Pattern Matching

### Basic Patterns

The `match` stage finds structural patterns within traces. It runs on a TraceStream, so use `toTraces` (or `from traces()`) first. Inside `span(...)`, fields are written with the `span.` prefix just like everywhere else; a bare `name` evaluates to null and never matches.

```lmql
from spans()
| toTraces
| match {
    span(span.name = "http.request")
  }
```

### Sequence Patterns

Match spans in sequence (first span starts before second):

```lmql
from spans()
| toTraces
| match {
    span(span.name = "api.call") -> span(span.name = "db.query")
  }
```

### Timing Constraints

Constrain time between spans:

```lmql
from spans()
| toTraces
| match {
    span(span.name = "tool.call") -> span(span.name = "llm.completion") within 5s
  }
```

### Pattern Bindings

Bind matched spans for later reference:

```lmql
from spans()
| toTraces
| match {
    a: span(span.name = "request") -> b: span(span.name = "response")
  }
| select a.duration_ms, b.duration_ms
```

### NOT Patterns

Match traces that do NOT contain a pattern:

```lmql
from spans()
| toTraces
| match {
    not span(span.status matches "^error")
  }
```

### Chained Sequences

```lmql
from spans()
| toTraces
| match {
    span(span.name = "api.request")
    -> span(span.name = "auth.validate")
    -> span(span.name = "db.query")
  }
```

### Full-Text + Sequence (Unique to LMQL)

Combine full-text search with structural patterns:

```lmql
from spans()
| where span.attributes.error_message match "rate limit"
| toTraces
| match {
    rate_limited: span(span.status matches "^error")
    -> fallback: span(span.attributes.is_fallback = true)
    within 10s
  }
```

---

## Window Functions

### Tumbling Windows

Non-overlapping fixed-size windows:

```lmql
from spans()
| window tumble(1m) on span.start_time
| summarize requests_per_minute = count()
```

### Hopping Windows

Overlapping windows with fixed size and slide:

```lmql
from spans()
| window hop(5m, 1m) on span.start_time
| summarize moving_avg = avg(span.duration_ms)
```

Parameters:
- First argument: window duration
- Second argument (hop only): slide interval

---

## Anomaly Detection

Detect outliers using z-score analysis:

Not supported yet: the parser accepts an `anomaly` stage, but the engine rejects it at execution time on every stream type. The planned syntax is:

```text
from spans()
| anomaly span.duration_ms threshold 3

# Default threshold (2 standard deviations)
from spans()
| anomaly span.duration_ms
```

Planned output columns:
- `_anomaly_score`: z-score of the field value
- `_is_anomaly`: true if |z-score| > threshold

---

## Advanced Features

### Let Bindings

Name span patterns up front with `let`, then test a trace for them with `exists` in a `where` stage on a TraceStream:

```lmql
let slow_span = span(span.duration_ms > 1000);
let error_span = span(span.status matches "^error");
from spans()
| toTraces
| where exists slow_span and exists error_span
```

Referring to a `let` binding by name inside `match { ... }` (e.g. `slow_span -> error_span`) is not supported yet; write the `span(...)` patterns inline instead.

The features in this section and the next two (CTEs, set operations, joins, source aliases) are **not supported in LMQL pipeline syntax yet**. Queries that start with `SELECT` or `WITH` are handed to the SQL front end, which accepts some of these forms; the pipeline-style sketches below are kept as planned syntax only.

### Common Table Expressions (CTEs)

Name subqueries for reuse (planned):

```text
with error_traces as (
    from spans()
    | where span.status matches "^error"
    | select distinct span.trace_id
)
from spans()
| where span.trace_id in (select trace_id from error_traces)
```

### Set Operations

Combine query results (planned):

```text
# UNION (remove duplicates) / UNION ALL (keep duplicates)
from spans() | where span.status matches "^error"
union
from spans() | where span.duration_ms > 1000

# INTERSECT
from spans() | where span.status matches "^error"
intersect
from spans() | where span.duration_ms > 1000

# EXCEPT
from spans() | where span.status matches "^error"
except
from spans() | where span.name = "health.check"
```

### JOINs

Join data sources (planned):

```text
from spans as s
inner join traces as t on s.trace_id = t.trace_id
| select s.name, t.root_service

# Join types
inner join      # Only matching rows
left outer join # All left, matching right
right outer join # All right, matching left
full outer join # All from both
cross join      # Cartesian product
```

### USING Clause

```text
from spans
join traces using (trace_id)
```

### Diff Queries

Compare two time periods:

```lmql
diff (
  from spans()
  | where span.start_time between ago(2h) and ago(1h)
  | summarize avg_latency = avg(span.duration_ms) by span.name
) vs (
  from spans()
  | where span.start_time >= ago(1h)
  | summarize avg_latency = avg(span.duration_ms) by span.name
)
| where avg_latency_delta_pct > 50
```

Output columns, for each aggregate column `<agg>` (here `avg_latency`):
- `<agg>_baseline` and `<agg>_comparison`: the value from each side
- `<agg>_delta`: absolute change
- `<agg>_delta_pct`: percentage change

Group-by keys appear as `<key>_baseline` / `<key>_comparison` (e.g. `span.name_baseline`).

### Source Aliases

Not supported yet (planned):

```text
from spans() as s
| where s.duration_ms > 100
```

---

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

### Error Rate by Service

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize
    total = count(),
    errors = sum(if(span.status matches "^error", 1, 0))
  by span.resource.service_name
| select
    span.resource.service_name,
    total,
    errors,
    (errors * 100.0 / total) as error_rate
| sort error_rate desc
```

### LLM Tool Usage Patterns

```lmql
from spans(project = "ai-agent")
| where span.start_time > ago(24h)
| toTraces
| match {
    tool: span(starts_with(span.name, "tool."))
    -> completion: span(span.name = "llm.completion")
    within 30s
  }
| select
    tool.attributes.tool_name as tool_name,
    completion.duration_ms as completion_ms
```

Bound pattern variables (`tool`, `completion`) can be referenced in a following `select`.

### Find Error Cascades

```lmql
from spans()
| where span.start_time > ago(1h)
| toTraces
| match {
    root_error: span(span.status matches "^error" and span.parent_id is null)
    -> child_error: span(span.status matches "^error")
    within 5s
  }
| select root_error.name as root_operation, child_error.name as child_operation
```

### Latency Degradation Detection

```lmql
diff (
  from spans()
  | where span.start_time between ago(48h) and ago(24h)
  | summarize p95_ms = p95(span.duration_ms) by span.name
) vs (
  from spans()
  | where span.start_time > ago(24h)
  | summarize p95_ms = p95(span.duration_ms) by span.name
)
| where p95_ms_delta_pct > 20
| sort p95_ms_delta_pct desc
```

---

## See Also

- [Overview](overview.md) - LMQL design principles
- [Queries](queries.md) - Basic query syntax
- [Operators](operators.md) - Operator details
- [Functions](functions.md) - Function reference
- [Patterns](patterns.md) - Pattern matching details
