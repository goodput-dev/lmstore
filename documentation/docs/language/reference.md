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

```lmql
from <source>
| <stage>
| <stage>
...
```

### Complete Query Example

```lmql
from spans(project = "myapp")
| where span.start_time > ago(1h)
| where span.duration_ms > 100
| to traces
| summarize count() as request_count by trace.root_service
| sort request_count desc
| limit 10
```

### Query Modes

Queries can specify an execution mode:

```lmql
-- Batch mode (default): process all data at once
batch from spans() | ...

-- Streaming mode: continuous processing
streaming from spans() | ...
```

---

## Data Sources

### spans()

Query individual spans:

```lmql
from spans()
from spans(project = "myapp")
from spans(project = "myapp", service = "api")
```

### traces()

Query complete traces (pre-grouped spans):

```lmql
from traces()
from traces(project = "myapp")
```

### File Sources

Read from CSV or Parquet files:

```lmql
from csv('path/to/file.csv')
| where column_name > 100

from parquet('path/to/file.parquet')
| select col1, col2, col3
```

### Table References

Query registered tables:

```lmql
from my_table
| where id > 100
```

---

## Pipeline Stages

### WHERE - Filtering

Filter rows based on predicates:

```lmql
from spans()
| where span.name = "http.request"
| where span.duration_ms > 100 and span.status = "error"
```

### SELECT - Projection

Project specific fields with optional aliases:

```lmql
from spans()
| select span.name, span.duration_ms

-- With aliases
from spans()
| select
    span.name as operation,
    span.duration_ms / 1000.0 as latency_sec

-- Select distinct values
from spans()
| select distinct span.name
```

### TO TRACES - Stream Conversion

Convert SpanStream to TraceStream:

```lmql
from spans()
| where span.start_time > ago(1h)
| to traces
| where trace.span_count > 5
```

### SUMMARIZE - Aggregation

Aggregate data with optional grouping:

```lmql
-- Global aggregation
from spans()
| summarize count() as total, avg(span.duration_ms) as avg_latency

-- With grouping
from spans()
| summarize
    count() as requests,
    p95(span.duration_ms) as p95_latency
  by span.resource.service_name

-- Multiple group keys
from spans()
| summarize count() by span.resource.service_name, span.name
```

### HAVING - Post-Aggregation Filtering

Filter after aggregation:

```lmql
from spans()
| summarize count() as cnt by span.name
| having cnt > 100
```

### SORT - Ordering

Sort results:

```lmql
from spans()
| sort span.duration_ms desc

-- Multiple sort keys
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
| `span.status` | string | Status (ok, error, unset) |
| `span.kind` | string | Span kind (server, client, etc.) |
| `span.resource.service_name` | string | Service name |
| `span.attributes.<key>` | any | Custom attribute |

### Trace Intrinsics

Available after `to traces`:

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
| `not` | Logical NOT | `not span.status = "error"` |

Precedence: `not` > `and` > `or`

### Set Operators

```lmql
-- IN
span.name in ("http.request", "db.query")

-- NOT IN
span.name not in ("health.check")
```

### Text Operators

```lmql
-- Full-text search (Tantivy indexed)
span.message match "error timeout"

-- Regex matching
span.name matches "http\\..*"

-- Substring contains
span.name contains "http"

-- Prefix/suffix
span.name starts with "db."
span.name ends with ".query"
```

### Range Operators

```lmql
-- BETWEEN
span.duration_ms between 100 and 500
span.start_time between ago(2h) and ago(1h)

-- NOT BETWEEN
span.duration_ms not between 100 and 500
```

### Null Handling

```lmql
span.parent_id is null       -- Root spans only
span.attributes.user_id is not null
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
span.duration_ms / 1000.0 as seconds
(span.end_time - span.start_time) as duration
```

---

## Functions

### Aggregation Functions

| Function | Description |
|----------|-------------|
| `count()` | Count rows |
| `count(<field>)` | Count non-null values |
| `count_distinct(<field>)` | Count unique values |
| `sum(<field>)` | Sum values |
| `avg(<field>)` | Average value |
| `min(<field>)` | Minimum value |
| `max(<field>)` | Maximum value |
| `p50(<field>)` | 50th percentile |
| `p90(<field>)` | 90th percentile |
| `p95(<field>)` | 95th percentile |
| `p99(<field>)` | 99th percentile |

### Time Functions

```lmql
now()                -- Current timestamp
ago(1h)              -- 1 hour ago
ago(24h)             -- 24 hours ago
ago(7d)              -- 7 days ago

date(span.start_time)    -- Extract date
hour(span.start_time)    -- Extract hour
day(span.start_time)     -- Extract day
```

**Duration literals:** `s` (seconds), `m` (minutes), `h` (hours), `d` (days)

### String Functions

| Function | Description | Example |
|----------|-------------|---------|
| `concat(...)` | Concatenate | `concat(a, "/", b)` |
| `lower(s)` | Lowercase | `lower(span.name)` |
| `upper(s)` | Uppercase | `upper(span.name)` |
| `trim(s)` | Trim whitespace | `trim(span.message)` |
| `ltrim(s)` | Left trim | `ltrim(span.name)` |
| `rtrim(s)` | Right trim | `rtrim(span.name)` |
| `substring(s, start, len)` | Substring | `substring(span.name, 0, 10)` |
| `length(s)` | String length | `length(span.name)` |
| `replace(s, old, new)` | Replace | `replace(span.name, ".", "_")` |

### Math Functions

| Function | Description |
|----------|-------------|
| `abs(x)` | Absolute value |
| `floor(x)` | Round down |
| `ceil(x)` | Round up |
| `pow(x, y)` | Exponentiation |
| `log(x)` | Natural logarithm |
| `log(x, base)` | Logarithm with base |

### Conditional Functions

```lmql
-- COALESCE: first non-null
coalesce(span.attributes.user_id, "unknown")

-- NULLIF: return null if equal
nullif(span.attributes.count, 0)

-- IF: conditional
if(span.duration_ms > 500, "slow", "fast")

-- CASE expression
case
  when span.duration_ms < 100 then "fast"
  when span.duration_ms < 500 then "normal"
  else "slow"
end
```

### Type Conversion

```lmql
int(span.attributes.count)
float(span.duration_ms) / 1000.0
string(span.attributes.user_id)
bool(span.attributes.is_retry)
```

---

## Pattern Matching

### Basic Patterns

The `match` operator finds structural patterns within traces:

```lmql
from spans()
| to traces
| match {
    span(name = "http.request")
  }
```

### Sequence Patterns

Match spans in sequence (first span starts before second):

```lmql
from spans()
| to traces
| match {
    span(name = "api.call") -> span(name = "db.query")
  }
```

### Timing Constraints

Constrain time between spans:

```lmql
from spans()
| to traces
| match {
    span(name = "tool.call") -> span(name = "llm.completion") within 5s
  }
```

### Pattern Bindings

Bind matched spans for later reference:

```lmql
from spans()
| to traces
| match {
    a: span(name = "request") -> b: span(name = "response")
  }
| select a.duration_ms, b.duration_ms
```

### NOT Patterns

Match traces that do NOT contain a pattern:

```lmql
from spans()
| to traces
| match {
    not span(status = "error")
  }
```

### Chained Sequences

```lmql
from spans()
| to traces
| match {
    span(name = "api.request")
    -> span(name = "auth.validate")
    -> span(name = "db.query")
  }
```

### Full-Text + Sequence (Unique to LMQL)

Combine full-text search with structural patterns:

```lmql
from spans()
| where span.attributes.error_message match "rate limit"
| to traces
| match {
    rate_limited: span(status = "error")
    -> fallback: span(attributes.is_fallback = true)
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
| summarize count() as requests_per_minute
```

### Hopping Windows

Overlapping windows with fixed size and slide:

```lmql
from spans()
| window hop(5m, 1m) on span.start_time
| summarize avg(span.duration_ms) as moving_avg
```

Parameters:
- First argument: window duration
- Second argument (hop only): slide interval

---

## Anomaly Detection

Detect outliers using z-score analysis:

```lmql
from spans()
| anomaly span.duration_ms threshold 3

-- Default threshold (2 standard deviations)
from spans()
| anomaly span.duration_ms
```

Output columns:
- `_anomaly_score`: z-score of the field value
- `_is_anomaly`: true if |z-score| > threshold

---

## Advanced Features

### Let Bindings

Define reusable patterns:

```lmql
let slow_span = span(duration_ms > 1000);
let error_span = span(status = "error");

from spans()
| to traces
| match {
    slow_span -> error_span
  }
```

### Common Table Expressions (CTEs)

Name subqueries for reuse:

```lmql
with error_traces as (
    from spans()
    | where span.status = "error"
    | select distinct span.trace_id
)
from spans()
| where span.trace_id in (select trace_id from error_traces)
```

### Set Operations

Combine query results:

```lmql
-- UNION (remove duplicates)
from spans() | where span.status = "error"
union
from spans() | where span.duration_ms > 1000

-- UNION ALL (keep duplicates)
from spans() | where span.status = "error"
union all
from spans() | where span.duration_ms > 1000

-- INTERSECT
from spans() | where span.status = "error"
intersect
from spans() | where span.duration_ms > 1000

-- EXCEPT
from spans() | where span.status = "error"
except
from spans() | where span.name = "health.check"
```

### JOINs

Join data sources:

```lmql
from spans as s
inner join traces as t on s.trace_id = t.trace_id
| select s.name, t.root_service

-- Join types
inner join      -- Only matching rows
left outer join -- All left, matching right
right outer join -- All right, matching left
full outer join -- All from both
cross join      -- Cartesian product
```

### USING Clause

```lmql
from spans
join traces using (trace_id)
```

### Diff Queries

Compare two time periods:

```lmql
diff (
  from spans()
  | where span.start_time between ago(2h) and ago(1h)
  | summarize avg(span.duration_ms) as avg_latency by span.name
) vs (
  from spans()
  | where span.start_time >= ago(1h)
  | summarize avg(span.duration_ms) as avg_latency by span.name
)
| where delta_pct > 50
```

Output columns:
- Original aggregate columns with `_baseline` and `_comparison` suffixes
- `delta`: absolute change
- `delta_pct`: percentage change

### Source Aliases

```lmql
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
    count() as requests,
    avg(span.duration_ms) as avg_latency,
    p95(span.duration_ms) as p95_latency,
    p99(span.duration_ms) as p99_latency
  by span.resource.service_name
| sort p95_latency desc
```

### Error Rate by Service

```lmql
from spans()
| where span.start_time > ago(1h)
| summarize
    count() as total,
    sum(if(span.status = "error", 1, 0)) as errors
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
| to traces
| match {
    tool: span(name starts with "tool.")
    -> completion: span(name = "llm.completion")
    within 30s
  }
| summarize
    count() as usage_count,
    avg(completion.duration_ms) as avg_completion_time
  by tool.attributes.tool_name
| sort usage_count desc
```

### Find Error Cascades

```lmql
from spans()
| where span.start_time > ago(1h)
| to traces
| match {
    root_error: span(status = "error" and parent_id is null)
    -> child_error: span(status = "error")
    within 5s
  }
| summarize count() as cascade_count by root_error.name
| sort cascade_count desc
```

### Latency Degradation Detection

```lmql
diff (
  from spans()
  | where span.start_time between ago(48h) and ago(24h)
  | summarize p95(span.duration_ms) as p95 by span.name
) vs (
  from spans()
  | where span.start_time > ago(24h)
  | summarize p95(span.duration_ms) as p95 by span.name
)
| where delta_pct > 20
| sort delta_pct desc
```

---

## See Also

- [Overview](overview.md) - LMQL design principles
- [Queries](queries.md) - Basic query syntax
- [Operators](operators.md) - Operator details
- [Functions](functions.md) - Function reference
- [Patterns](patterns.md) - Pattern matching details
