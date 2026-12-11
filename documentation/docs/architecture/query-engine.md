# Query Engine Architecture

The LMQL query engine processes queries through a pipeline of parsing, optimization, and execution stages.

## Query Pipeline

```
┌──────────┐   ┌──────────┐   ┌──────────┐   ┌──────────┐   ┌──────────┐
│  Parse   │ → │  Bind    │ → │ Optimize │ → │ Physical │ → │ Execute  │
│          │   │  & Type  │   │          │   │   Plan   │   │          │
└──────────┘   └──────────┘   └──────────┘   └──────────┘   └──────────┘
     │              │              │              │              │
     ▼              ▼              ▼              ▼              ▼
   AST         Typed AST      Logical       Physical       Results
                              Plan           Plan
```

## Stage 1: Parsing

The parser converts LMQL query text into an Abstract Syntax Tree (AST).

### Lexical Analysis

```
from spans()
| where span.duration_ms > 100
| select span.name, span.duration_ms
| limit 10
```

Tokens:
```
FROM, IDENT("spans"), LPAREN, RPAREN, PIPE,
WHERE, IDENT("span"), DOT, IDENT("duration_ms"), GT, INT(100), PIPE,
SELECT, IDENT("span"), DOT, IDENT("name"), COMMA, ...
```

### AST Construction

```
Query {
  source: FunctionCall("spans", [])
  operators: [
    Where {
      predicate: BinaryOp(GT, Field("span.duration_ms"), Literal(100))
    },
    Select {
      fields: [Field("span.name"), Field("span.duration_ms")]
    },
    Limit { count: 10 }
  ]
}
```

## Stage 2: Binding and Type Checking

### Name Resolution

- Resolve field references to schema columns
- Validate function names and arity
- Check scope qualifiers (`span.*`, `span.resource.*`, `span.attributes.*`, and `trace.*` after `toTraces`)

### Type Checking

| Expression | Input Type | Output Type |
|------------|------------|-------------|
| `span.duration_ms > 100` | (Int, Int) | Bool |
| `span.name = "http"` | (String, String) | Bool |
| `count()` | SpanStream | Int |
| `avg(span.duration_ms)` | SpanStream | Float |

### Stream Shape Validation

Operators declare required input/output shapes:

| Operator | Input Shape | Output Shape |
|----------|-------------|--------------|
| `from spans()` | - | SpanStream |
| `where` | SpanStream | SpanStream |
| `toTraces` | SpanStream | TraceStream |
| `summarize` | SpanStream/TraceStream | TableStream |
| `select` | Any | TableStream |

## Stage 3: Logical Plan

The logical plan represents the query as an operator tree:

```
Query:
  from spans()
  | where span.start_time > ago(1h)
  | where span.duration_ms > 100
  | select span.name, span.duration_ms

Logical Plan:
  Project [span.name, span.duration_ms]
    └─ Filter [span.duration_ms > 100]
         └─ Filter [span.start_time > ago(1h)]
              └─ SpanScan [all segments]
```

## Stage 4: Optimization

### Predicate Pushdown

Push filters as close to data source as possible:

```
Before:
  Project
    └─ Filter [span.status matches "^error"]
         └─ SpanScan

After:
  Project
    └─ SpanScan [filter: span.status matches "^error"]
```

### Filter Combination

Merge consecutive filters:

```
Before:
  Filter [duration_ms > 100]
    └─ Filter [name = "http.request"]
         └─ SpanScan

After:
  Filter [duration_ms > 100 AND name = "http.request"]
    └─ SpanScan
```

### Column Pruning

Only read required columns:

```
Query: select span.name, span.duration_ms

Pruned columns: [span_id, trace_id, name, duration_ms, start_time]
Skipped columns: [attributes, events, links, resource, ...]
```

### Index Selection

Choose optimal access path:

```
Query: from spans() | where span.trace_id = "abc123"

Access Path:
  1. Probe trace_id index for "abc123"
  2. Get segment locations from index
  3. Read only matching segments
  4. Skip segment scan entirely
```

## Stage 5: Physical Plan

Convert logical operators to executable physical operators:

| Logical Operator | Physical Operator |
|------------------|-------------------|
| SpanScan | SegmentReader + RowIterator |
| Filter | PredicateEvaluator |
| Project | ColumnExtractor |
| Sort | ExternalMergeSort |
| Limit | TakeN |
| Summarize | HashAggregate |

### Physical Plan Example

```
PhysicalPlan:
  TakeN(10)
    └─ ColumnExtractor [name, duration_ms]
         └─ PredicateEvaluator [duration_ms > 100]
              └─ SegmentReader
                   segments: [seg-001, seg-002]
                   columns: [name, duration_ms]
                   time_filter: start_time > ago(1h)
```

## Stage 6: Execution

### Iterator Model

Operators implement a pull-based iterator interface:

```rust
trait Operator {
    fn next(&mut self) -> Option<Row>;
    fn schema(&self) -> &Schema;
}
```

### Execution Flow

```
1. Executor calls root.next()
2. Root operator (TakeN) calls child.next()
3. Chain continues down to SegmentReader
4. SegmentReader reads from storage
5. Results flow up through operators
6. Each operator transforms/filters rows
7. Final row returned to client
```

### Streaming Execution

Results stream incrementally:

```
Client ←─ Row ←─ Row ←─ Row ←─ ...
           │
           └─ Each row flows through pipeline
              as soon as it's available
```

## Distributed Execution

For queries spanning multiple shards:

```
┌──────────────┐
│  Coordinator │
│    (Plan)    │
└──────┬───────┘
       │ Scatter
       ├──────────────┬──────────────┐
       ▼              ▼              ▼
┌──────────┐   ┌──────────┐   ┌──────────┐
│  Shard 0 │   │  Shard 1 │   │  Shard 2 │
│ Execute  │   │ Execute  │   │ Execute  │
└────┬─────┘   └────┬─────┘   └────┬─────┘
     │              │              │
     │ Gather       │              │
     └──────────────┼──────────────┘
                    ▼
            ┌──────────────┐
            │  Coordinator │
            │   (Merge)    │
            └──────────────┘
```

### Cross-Shard Query Flow

1. Coordinator receives query
2. Extract time range from query
3. Compute affected time buckets
4. Map buckets to shard owners
5. Fan out sub-queries via async-nng
6. Each shard executes locally
7. Coordinator merges results

## Query Classes

### Q1: Trace-by-ID Retrieval

```lmql
from spans() | where span.trace_id = "abc123"
```

Execution:
1. Probe trace_id index
2. Get segment locations
3. Read specific segments
4. Return all spans in trace

Target: p95 < 1s

### Q2: Selective Filter + Top-N

```lmql
from spans()
| where span.start_time > ago(1h)
| where span.name = "http.request"
| sort span.duration_ms desc
| limit 10
```

Execution:
1. Time-range prune segments
2. Apply name filter (push down)
3. Sort by duration
4. Take top 10

Target: p95 < 5s

### Q3: Structural Pattern Match

```lmql
from spans()
| toTraces
| match {
    span(span.name = "api.call") -> span(span.name = "db.query")
  }
```

Execution:
1. Build trace structures
2. Pattern matching engine
3. Return matching traces

Target: p95 < 5s

### Q4: Aggregation with Percentiles

```lmql
from spans()
| where span.start_time > ago(7d)
| summarize
    requests = count(),
    p50_ms = p50(span.duration_ms),
    p99_ms = p99(span.duration_ms)
  by span.resource.service_name
```

Execution:
1. Scan 7 days of segments
2. Stream through T-Digest for percentiles
3. Group by service name
4. Return aggregated results

Target: p95 < 15s

### Q5: Streaming Alert Query

```lmql
streaming from spans()
| where span.status matches "^error"
| window hop(5m, 1m) on span.start_time
| summarize error_count = count()
| where error_count > 100
```

Execution:
1. Continuous ingestion
2. Watermark-based window emission
3. Incremental aggregation
4. Alert on threshold breach

## EXPLAIN and PROFILE

EXPLAIN and PROFILE are not LMQL stages. Request them with the CLI flags
`lmstore query --explain "<query>"` / `lmstore query --profile "<query>"`, or
via `POST /query/explain`. The outputs below are illustrative and abbreviated.

### EXPLAIN Output

```bash
lmstore query --explain 'from spans() | where span.duration_ms > 100 | limit 10'
```

```

Logical Plan:
  Limit(10)
    └─ Filter(duration_ms > 100)
         └─ SpanScan

Physical Plan:
  TakeN(10)
    └─ PredicateEvaluator
         └─ SegmentReader
              segments: 5
              columns: [all]
              pushed_filter: duration_ms > 100
              index_used: time_range

Optimization Notes:
  - Predicate pushed to segment reader
  - Using time_range index for pruning
  - Estimated rows: 1000
```

### PROFILE Output

```bash
lmstore query --profile 'from spans() | where span.duration_ms > 100 | limit 10'
```

```

Execution Statistics:
  Total time: 45ms

  TakeN(10):
    time: 0.1ms
    rows_in: 10
    rows_out: 10

  PredicateEvaluator:
    time: 12ms
    rows_in: 50000
    rows_out: 2500
    selectivity: 5%

  SegmentReader:
    time: 32ms
    segments_scanned: 5
    rows_read: 50000
    bytes_read: 4.2MB
    cache_hits: 3
    cache_misses: 2
```

## Performance Optimizations

### Late Materialization

Defer reading large columns until needed:

```
1. Read only filter columns first
2. Apply predicates
3. Read projection columns for surviving rows
```

### Vectorized Execution

Process rows in batches for CPU efficiency:

```
Instead of: for each row, evaluate predicate
Do:         evaluate predicate on 1000 rows at once
```

### Index-First Candidate Generation

For selective predicates:

```
1. Probe bf-tree index
2. Get candidate row IDs
3. Fetch only candidate rows from segments
4. Skip full segment scan
```

### Operator Cancellation

Stop processing when limit is reached:

```
Limit operator signals cancellation
  → Sort stops accepting rows
    → Filter stops processing
      → Scan stops reading
```
