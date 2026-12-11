# LMQL Language Overview

LMQL (Language for Monitoring Query Language) is a trace-native query language designed for AI observability systems. LMQL queries are executed by LMStore, the storage and server engine.

## LMQL vs LMStore

| Component | Purpose |
|-----------|---------|
| **LMQL** | Query language: syntax, operators, type system, semantics |
| **LMStore** | Storage engine: ingestion, storage, query execution, distribution |

This page documents LMQL, the query language. For storage and server details, see [LMStore Architecture](../architecture/overview.md).

## Design Principles

1. **Trace-Native** - Relationships inside traces (parent/child, ordering) are first-class concepts
2. **Explicit Shapes** - Type transitions between stream types are visible and checked
3. **Composable** - Queries are reusable and parameterizable
4. **Performance-Aware** - Users can predict and inspect execution behavior

## Core Entities

LMQL operates on OpenTelemetry-aligned entities:

| Entity | Description |
|--------|-------------|
| **Span** | A unit of work with name, timestamps, attributes, and relationships |
| **Trace** | A rooted tree of causally related spans sharing a trace ID |
| **Event** | A timestamped annotation attached to a span |
| **Link** | A causal reference to another span |

## Stream Types

LMQL uses three stream types to represent query state:

### SpanStream

A row-like stream of individual spans. This is the default stream type when querying `from spans()`.

```lmql
from spans()                     # SpanStream
| where span.duration_ms > 100   # Still SpanStream
| select span.name, span.duration_ms
```

### TraceStream

A grouped stream keyed by `trace_id` with span collections. Created by `from traces()` or the `toTraces` stage.

```lmql
from spans()
| toTraces              # Converts SpanStream to TraceStream
| where trace.span_count > 5
```

### TableStream

An aggregated/tabular projection. Created by `summarize`.

```lmql
from spans()
| summarize spans_n = count() by span.name    # Converts to TableStream
| sort spans_n desc
```

## Query Structure

LMQL uses left-to-right pipeline stages:

```lmql
from spans(project = "myapp")    # Source
| where span.start_time > ago(1h) # Filter
| toTraces                       # Shape transition
| summarize traces_n = count() by trace.root_service  # Aggregate
| sort traces_n desc              # Sort
| limit 10                        # Limit
```

### Pipeline Operators

| Operator | Input Type | Output Type | Description |
|----------|------------|-------------|-------------|
| `from spans()` | - | SpanStream | Start with spans |
| `from traces()` | - | TraceStream | Start with traces |
| `where` | Any | Same | Filter rows |
| `select` | Any | Same | Project columns |
| `toTraces` | SpanStream | TraceStream | Group by trace |
| `summarize` | Span/Trace | TableStream | Aggregate |
| `sort` | Any | Same | Order rows |
| `limit` | Any | Same | Limit rows |
| `window` | SpanStream | SpanStream | Tumbling / hopping time windows |
| `match` | TraceStream | TraceStream | Pattern match |

Name aggregates with `alias = agg(expr)`; without an alias, `count()` produces a column named `count`, which is a keyword and cannot be referenced in later stages such as `sort`. The `having` and `anomaly` stages are parsed but not supported by the engine yet.

## Next Steps

- [Queries](queries.md) - Query syntax details
- [Operators](operators.md) - Comparison and logical operators
- [Functions](functions.md) - Aggregation and utility functions
- [Pattern Matching](patterns.md) - Structural pattern matching
