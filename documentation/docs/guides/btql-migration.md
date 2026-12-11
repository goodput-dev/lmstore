# Migrating from BTQL to LMQL

This guide helps Braintrust users migrate from BTQL to LMQL. Both languages share a similar pipeline syntax, making migration straightforward for basic queries. LMQL extends BTQL with sequence operators and full-text + sequence combinations.

## Quick Reference

| BTQL | LMQL | Notes |
|------|------|-------|
| `SELECT * FROM project_logs('id')` | `from spans(project = "id")` | Source syntax differs |
| `shape => 'traces'` | `toTraces` | Explicit shape transition |
| `ANY_SPAN(condition)` | `match { span(condition) }` after `toTraces` | Similar semantics |
| `FILTER_SPANS(condition)` | `where condition` | Span-level filtering |
| `MATCH(field, 'query')` | `field match "query"` | Same Tantivy backend |
| N/A | `match { span(...) -> span(...) within 30s }` | **LMQL unique** |

## Basic Queries

### Filtering Spans

**BTQL:**
```sql
SELECT * FROM project_logs('agent', shape => 'spans')
WHERE name = 'llm.completion'
  AND span_attributes.model = 'gpt-4'
LIMIT 100
```

**LMQL:**
```lmql
from spans(project = "agent")
| where span.name = "llm.completion"
| where span.attributes.model = "gpt-4"
| limit 100
```

### Trace-Level Filtering

**BTQL:**
```sql
SELECT * FROM project_logs('agent', shape => 'traces')
WHERE ANY_SPAN(status = 'error')
```

**LMQL:**
```lmql
from spans(project = "agent")
| toTraces
| match { span(span.status matches "^error") }
```

### Full-Text Search

**BTQL:**
```sql
SELECT * FROM project_logs('agent', shape => 'spans')
WHERE MATCH(error_message, 'connection timeout')
```

**LMQL:**
```lmql
from spans(project = "agent")
| where span.attributes.error_message match "connection timeout"
```

Both use Tantivy for indexing with < 500ms p95 performance.

### Aggregations

**BTQL:**
```sql
SELECT
  span_attributes.model,
  COUNT(*) as count,
  AVG(span_attributes.duration_ms) as avg_latency
FROM project_logs('agent', shape => 'spans')
WHERE name = 'llm.completion'
GROUP BY span_attributes.model
ORDER BY count DESC
```

**LMQL:**
```lmql
from spans(project = "agent")
| where span.name = "llm.completion"
| summarize
    calls = count(),
    avg_latency = avg(span.duration_ms)
  by span.attributes.model
| sort calls desc
```

## What LMQL Can Do That BTQL Cannot

### 1. Sequence Detection

Find patterns where event A is followed by event B.

**BTQL (cannot express):**
```sql
-- Can only check BOTH exist, not ordering
SELECT * FROM project_logs('agent', shape => 'traces')
WHERE ANY_SPAN(name = 'tool.call' AND error IS NOT NULL)
  AND ANY_SPAN(name = 'llm.completion' AND span_attributes.is_fallback = true)
```

**LMQL:**
```lmql
from spans(project = "agent")
| toTraces
| match {
    error: span(span.name = "tool.call" and span.status matches "^error")
    -> fallback: span(span.name = "llm.completion" and span.attributes.is_fallback = true)
    within 30s
  }
```

### 2. Timing Constraints

Verify that events occurred within a specific time window.

**BTQL:** Not supported

**LMQL:**
```lmql
from spans()
| toTraces
| match {
    start: span(span.name = "request.start")
    -> finish: span(span.name = "request.end")
    within 5s  # Must complete within 5 seconds
  }
```

### 3. Same-Entity Matching

Match a failure followed by a success for the same entity (same tool, same user, etc.).

**BTQL (cannot express):**
```sql
-- Cannot verify SAME tool was retried
SELECT * FROM project_logs('agent', shape => 'traces')
WHERE ANY_SPAN(name = 'tool.call' AND error IS NOT NULL)
  AND ANY_SPAN(name = 'tool.call' AND error IS NULL)
```

**LMQL:**
```lmql
from spans(project = "agent")
| toTraces
| match {
    fail: span(span.name = "tool.call" and span.attributes.tool = "search" and span.status matches "^error")
    -> success: span(span.name = "tool.call" and span.attributes.tool = "search" and span.status = "ok")
    within 60s
  }
```

Referencing an earlier binding inside a later predicate (for example
`span.attributes.tool = fail.attributes.tool`) is not supported yet, so name
the entity explicitly in both predicates as above.

### 4. Consecutive Pattern Detection

Find N consecutive occurrences of an event.

**BTQL:** Not supported

**LMQL:** Not supported yet. Repetition quantifiers such as `[5+]` and
per-binding `where` clauses inside `match` are planned but not implemented; the
following is illustrative only and does not parse today:

```text
from spans(project = "agent")
| toTraces
| match {
    loop: span(span.name = "tool.call")[5+]  # 5+ consecutive
    where all(loop.attributes.tool = loop[0].attributes.tool)
  }
```

A fixed-length run can be written today as an explicit sequence:

```lmql
from spans(project = "agent")
| toTraces
| match {
    span(span.name = "tool.call")
    -> span(span.name = "tool.call")
    -> span(span.name = "tool.call")
  }
```

### 5. Full-Text Search + Sequence (The Killer Combo)

Combine text search with sequence constraints. **This is unique to LMQL.**

**BTQL (cannot combine):**
```sql
-- Can do text search OR trace filter, not sequence
SELECT * FROM project_logs('agent', shape => 'traces')
WHERE ANY_SPAN(MATCH(error_message, 'rate limit'))
  AND ANY_SPAN(span_attributes.is_fallback = true)
```

**LMQL:**
```lmql
from spans(project = "agent")
| toTraces
| match {
    rate_limited: span(span.status matches "^error" and span.attributes.error_message match "rate limit")
    -> fallback: span(span.attributes.is_fallback = true)
    within 10s
  }
```

Put the full-text condition inside the `span(...)` predicate: a `where` before
`toTraces` would drop every other span (including the fallback) from the trace.

## Migration Checklist

1. **Basic filtering**: Direct translation with syntax changes
2. **Aggregations**: Use `summarize ... by` instead of `GROUP BY`
3. **Full-text search**: Same Tantivy backend, similar syntax
4. **Trace filtering**: Use `toTraces` for explicit shape transition
5. **Sequence patterns**: **New capability** - use `match { a -> b }`
6. **Timing constraints**: **New capability** - use `within`

## When to Stay with Braintrust

BTQL/Braintrust may still be better if:
- You need the managed SaaS experience
- You're heavily invested in Braintrust evals/experiments
- UI-driven exploration is your primary workflow
- You don't need sequence detection

## Getting Help

- [LMQL Language Reference](../language/overview.md)
- [Pattern Matching Guide](../language/patterns.md)
- [Full Comparison](../comparison.md)
