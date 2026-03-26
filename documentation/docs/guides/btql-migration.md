# Migrating from BTQL to LMQL

This guide helps Braintrust users migrate from BTQL to LMQL. Both languages share a similar pipeline syntax, making migration straightforward for basic queries. LMQL extends BTQL with sequence operators and full-text + sequence combinations.

## Quick Reference

| BTQL | LMQL | Notes |
|------|------|-------|
| `SELECT * FROM project_logs('id')` | `from spans(project = "id")` | Source syntax differs |
| `shape => 'traces'` | `to traces` | Explicit shape transition |
| `ANY_SPAN(condition)` | `where condition` in trace context | Similar semantics |
| `FILTER_SPANS(condition)` | `where condition` | Span-level filtering |
| `MATCH(field, 'query')` | `field match "query"` | Same Tantivy backend |
| N/A | `match { a -> b within 30s }` | **LMQL unique** |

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
| to traces
| where any(span.status = "error")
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
    count() as count,
    avg(span.attributes.duration_ms) as avg_latency
  by span.attributes.model
| sort count desc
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
| to traces
| match {
    error: span(name = "tool.call" and status = "error")
    -> fallback: span(name = "llm.completion" and attributes.is_fallback = true)
    within 30s
  }
```

### 2. Timing Constraints

Verify that events occurred within a specific time window.

**BTQL:** Not supported

**LMQL:**
```lmql
from spans()
| to traces
| match {
    start: span(name = "request.start")
    -> end: span(name = "request.end")
    within 5s  -- Must complete within 5 seconds
  }
```

### 3. Same-Entity Matching

Match events involving the same entity (same tool, same user, etc.).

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
| to traces
| match {
    fail: span(name = "tool.call" and status = "error")
    -> success: span(name = "tool.call" and attributes.tool = fail.attributes.tool and status = "ok")
    within 60s
  }
```

### 4. Consecutive Pattern Detection

Find N consecutive occurrences of an event.

**BTQL:** Not supported

**LMQL:**
```lmql
from spans(project = "agent")
| to traces
| match {
    loop: span(name = "tool.call")[5+]  -- 5+ consecutive
    where all(loop.attributes.tool = loop[0].attributes.tool)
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
| where span.attributes.error_message match "rate limit"
| to traces
| match {
    rate_limited: span(status = "error")
    -> fallback: span(attributes.is_fallback = true)
    within 10s
  }
```

## Migration Checklist

1. **Basic filtering**: Direct translation with syntax changes
2. **Aggregations**: Use `summarize ... by` instead of `GROUP BY`
3. **Full-text search**: Same Tantivy backend, similar syntax
4. **Trace filtering**: Use `to traces` for explicit shape transition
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
