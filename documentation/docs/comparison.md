# Why LMStore?

**LMQL** is the query language built specifically for AI observability. **LMStore** is the storage engine that makes it fast. While general-purpose databases and APM tools treat traces as logs or tables, LMQL understands trace structure natively, and LMStore provides sub-second query visibility.

Like Braintrust separates BTQL (language) from BrainStore (engine), we separate LMQL (language) from LMStore (engine).

## The Problem with General-Purpose Tools

Traditional observability tools fall into two categories:

1. **SQL-first analytics** (ClickHouse, BigQuery) treat spans as independent rows. Finding patterns like "tool failure followed by model fallback" requires complex self-joins, window functions, and careful timestamp handling.

2. **Pipeline query languages** (Datadog, Honeycomb) provide readable syntax but lack typed structure and composability. Pattern matching is either limited or requires custom code.

For AI/LLM workloads, you need:

- **Structural queries** across parent/child span relationships
- **Temporal patterns** with sequence operators and timing constraints
- **Typed stream shapes** that catch errors at parse time, not runtime
- **Performance visibility** to understand why queries are slow

LMQL provides all of this as a first-class language design.

## Feature Comparison Matrix

### LMQL Language Features

| Feature | LMQL | BTQL | ClickHouse SQL | Datadog | Honeycomb |
|---------|------|------|----------------|---------|-----------|
| Query style | Pipeline + SQL | Pipeline + SQL | SQL | Custom | Custom |
| Sequence operators (`->`) | Yes | No | No | No | No |
| Timing constraints (`within`) | Yes | No | No | No | No |
| Structural pattern matching | Native `match {}` | `ANY_SPAN()` only | UDFs | Limited | BubbleUp |
| Typed stream shapes | Explicit transitions | Implicit | No | No | No |
| Reusable patterns (`let`) | Yes | No | Views | Saved | Derived |
| Parent/child predicates | Built-in | Limited | Manual | Limited | Yes |
| EXPLAIN/PROFILE | Built in (CLI `--explain`/`--profile`, `POST /query/explain`) | No | Yes | No | No |

### LMStore Engine Features

| Feature | LMStore | BrainStore | ClickHouse | Datadog | Honeycomb |
|---------|---------|------------|------------|---------|-----------|
| Full-text search | Tantivy | Tantivy | Custom | Limited | Limited |
| Indexed trace lookup (p95) | <1s | <1s | ~1s | ~3s | ~2s |
| Full-text search (p95) | <500ms | <500ms | ~1s | ~3s | ~2s |
| Pattern match (p95) | <5s | N/A | ~30s+ | ~10s | ~5s |
| 7-day aggregation (p95) | <15s | <15s | ~5s | ~20s | ~15s |
| Object storage native | Yes | Yes | Yes | No | No |
| Scale-to-zero | Yes | No | No | No | No |
| Distributed mode | Yes | Yes | Yes | Yes | Yes |
| Streaming mode | Native | No | Materialized | Custom | No |
| Open source | Yes | No | Yes | No | No |

### AI/LLM Specific

| Pattern | LMStore | Braintrust | Others |
|---------|----------------|------------|--------|
| Tool call pattern detection | Native | Manual | Manual |
| Fallback model detection | Native | Manual | Manual |
| Agent workflow analysis | Native | Limited | Manual |

## Query Comparison: LMQL vs SQL

The difference becomes clear when you compare actual queries.

### Example: Find Tool Call Retries

**LMQL:**

```lmql
from spans(project = "agent")
| toTraces
| match {
    fail: span(span.name = "tool.call" and span.attributes.tool = "search" and span.status matches "^error")
    -> retry: span(span.name = "tool.call" and span.attributes.tool = "search")
    within 60s
  }
| select trace.trace_id, fail.attributes.tool, fail.attributes.error_type
```

Referencing an earlier binding inside a later predicate (e.g.
`span.attributes.tool = fail.attributes.tool`) is not supported yet, so the
tool is named explicitly; the SQL below instead joins on any matching tool.

**ClickHouse SQL (25+ lines):**

```sql
WITH tool_failures AS (
  SELECT
    trace_id,
    span_id,
    JSONExtractString(attributes, 'tool') as tool,
    JSONExtractString(attributes, 'error_type') as error_type,
    start_time
  FROM spans
  WHERE name = 'tool.call'
    AND status = 'error'
    AND project = 'agent'
),
tool_retries AS (
  SELECT
    trace_id,
    span_id,
    JSONExtractString(attributes, 'tool') as tool,
    start_time
  FROM spans
  WHERE name = 'tool.call'
    AND project = 'agent'
)
SELECT DISTINCT
  f.trace_id,
  f.tool,
  f.error_type
FROM tool_failures f
JOIN tool_retries r
  ON f.trace_id = r.trace_id
  AND f.tool = r.tool
  AND r.start_time > f.start_time
  AND r.start_time <= f.start_time + INTERVAL 60 SECOND
  AND r.span_id != f.span_id
```

The LMQL version is:

- **6x shorter** and easier to read
- **Semantically correct** - the `->` operator ensures causal ordering within the trace structure
- **Type-safe** - invalid patterns fail at parse time

## Detailed Comparisons

### vs. Braintrust (BTQL + BrainStore)

**Braintrust** offers a complete AI observability stack with a naming convention we've adopted:

| Component | Braintrust | LMQL Project |
|-----------|------------|--------------|
| **Query Language** | BTQL | LMQL |
| **Storage Engine** | BrainStore | LMStore |

**Braintrust** provides:

- **BrainStore**: S3-native storage engine built on Tantivy (Rust), with sub-second full-text search
- **BTQL**: Pipe-delimited query language with SQL mode
- Evaluation framework, experiment tracking, and dataset management
- Used by Notion, Stripe, Vercel

#### BrainStore Performance

BrainStore is impressive storage infrastructure:

- 23.9x faster full-text search vs competitors
- Sub-second queries on terabytes of data
- Built on Tantivy with custom WAL for immediate read visibility

#### BTQL Query Capabilities

BTQL provides:

- Shapes: `spans`, `traces`, `summary`
- `ANY_SPAN()` for trace-level filtering
- `FILTER_SPANS()` for span-level results
- `MATCH` for full-text word search
- Aggregations, sorting, sampling

#### What BTQL Cannot Express

BTQL lacks structural pattern matching. Consider finding "tool error followed by model fallback within 30 seconds":

**LMQL:**
```lmql
from spans()
| toTraces
| match {
    span(span.name = "tool.call" and span.status matches "^error")
    -> span(span.name = "llm.completion" and span.attributes.is_fallback = true)
    within 30s
  }
```

**BTQL (not expressible):**
```sql
-- BTQL can find traces with BOTH conditions, but NOT the sequence:
SELECT * FROM project_logs('id', shape => 'traces')
WHERE ANY_SPAN(name = 'tool.call' AND error IS NOT NULL)
  AND ANY_SPAN(span_attributes.is_fallback = true)
-- Does NOT verify fallback happened AFTER the error
-- Does NOT verify they occurred within 30 seconds
```

#### Feature Comparison: LMQL vs BTQL

| Capability | LMQL | BTQL |
|------------|------|------|
| **Full-text search** | `match "query"` (Tantivy) | `MATCH()` (Tantivy) |
| **Sequence detection** | `match { a -> b }` | Not supported |
| **Timing constraints** | `within 30s` | Not supported |
| **Full-text + Sequence combo** | Yes | Not supported |
| **Typed stream transitions** | `SpanStream` → `TraceStream` → `TableStream` | Implicit |
| **Streaming alerts** | `streaming` queries with windows | Not supported |
| **Query introspection** | `lmstore query --explain` / `--profile`, `POST /query/explain` | Not supported |
| **Open source** | Yes | No |

#### Killer Queries: What LMQL Can Do That BTQL Cannot

These are real questions ML engineers ask. LMQL answers them directly; BTQL requires workarounds or cannot answer them at all.

##### 1. Tool Retry Chain Detection

**Question:** "Find traces where a tool failed, was retried, and eventually succeeded."

**BTQL (cannot verify sequence):**
```sql
SELECT * FROM project_logs('agent', shape => 'traces')
WHERE ANY_SPAN(name = 'tool.call' AND error IS NOT NULL)
  AND ANY_SPAN(name = 'tool.call' AND error IS NULL)
-- PROBLEM: Doesn't verify retry came AFTER failure
-- PROBLEM: Doesn't verify same tool was retried
```

**LMQL (correct semantics):**
```lmql
from spans(project = "agent")
| toTraces
| match {
    fail: span(span.name = "tool.call" and span.attributes.tool = "search" and span.status matches "^error")
    -> success: span(span.name = "tool.call" and span.attributes.tool = "search" and span.status = "ok")
    within 60s
  }
| select trace.trace_id, fail.attributes.tool, fail.start_time, success.start_time
```

(The tool is named explicitly because cross-binding references such as
`fail.attributes.tool` inside a later predicate are not supported yet.)

##### 2. Cascading Error Detection

**Question:** "Find traces where an error in service A caused an error in service B within 5 seconds."

**BTQL (cannot verify causation):**
```sql
SELECT * FROM project_logs('app', shape => 'traces')
WHERE ANY_SPAN(resource.service.name = 'service-a' AND error IS NOT NULL)
  AND ANY_SPAN(resource.service.name = 'service-b' AND error IS NOT NULL)
-- PROBLEM: No ordering - could be coincidental, not cascading
```

**LMQL (proves causation chain):**
```lmql
from spans()
| toTraces
| match {
    cause: span(span.resource.service_name = "service-a" and span.status matches "^error")
    -> effect: span(span.resource.service_name = "service-b" and span.status matches "^error")
    within 5s
  }
| select trace.trace_id, cause.name, effect.name,
    effect.start_time - cause.start_time as propagation_delay
```

##### 3. Agent Loop Detection

**Question:** "Find traces where an agent called the same tool 5+ times consecutively (stuck in a loop)."

**BTQL (impossible to express):**
```sql
-- BTQL cannot express "5 consecutive calls to same tool"
SELECT trace_id, span_attributes.tool, COUNT(*) as call_count
FROM project_logs('agent', shape => 'spans')
WHERE name = 'tool.call'
GROUP BY trace_id, span_attributes.tool
HAVING COUNT(*) >= 5
-- PROBLEM: Counts ALL calls, not CONSECUTIVE calls
```

**LMQL (planned, not supported yet):** repetition quantifiers such as `[5+]`
and `where` clauses inside `match` are not implemented. The intended form is
illustrative only and does not parse today:

```text
from spans(project = "agent")
| toTraces
| match {
    loop: span(span.name = "tool.call")[5+]
    where all(loop.attributes.tool = loop[0].attributes.tool)
  }
```

Today a fixed-length run can be spelled out as an explicit sequence:

```lmql
from spans(project = "agent")
| toTraces
| match {
    first: span(span.name = "tool.call" and span.attributes.tool = "search")
    -> span(span.name = "tool.call" and span.attributes.tool = "search")
    -> span(span.name = "tool.call" and span.attributes.tool = "search")
    -> span(span.name = "tool.call" and span.attributes.tool = "search")
    -> span(span.name = "tool.call" and span.attributes.tool = "search")
  }
| select trace.trace_id, first.attributes.tool as stuck_tool
```

##### 4. Full-Text Search + Sequence (LMQL Unique Combo)

**Question:** "Find traces where a 'rate limit' error was followed by a fallback within 10 seconds."

**BTQL (cannot combine full-text with sequence):**
```sql
SELECT * FROM project_logs('agent', shape => 'traces')
WHERE ANY_SPAN(MATCH(error_message, 'rate limit'))
  AND ANY_SPAN(span_attributes.is_fallback = true)
-- PROBLEM: No ordering - rate limit could have happened AFTER fallback
```

**LMQL (full-text + sequence in one query):**
```lmql
from spans(project = "agent")
| toTraces
| match {
    rate_limited: span(span.status matches "^error" and span.attributes.error_message match "rate limit")
    -> fallback: span(span.name = "llm.completion" and span.attributes.is_fallback = true)
    within 10s
  }
| select trace.trace_id, rate_limited.resource.service_name, fallback.attributes.model
```

**This is the killer feature:** LMQL combines Tantivy-powered full-text search with sequence operators. BTQL has full-text search OR trace filtering, but cannot combine them with ordering constraints.

#### Honest Comparison: When to Use Each

**Braintrust Advantages (Be Honest):**

| Advantage | Why It Matters |
|-----------|----------------|
| **Managed SaaS** | No infrastructure to operate |
| **Evals Framework** | Built-in A/B testing, experiment tracking |
| **Enterprise Adoption** | Used by Notion, Stripe, Vercel |
| **UI-Driven Exploration** | Non-engineers can explore visually |

**LMStore Advantages:**

| Advantage | Why It Matters |
|-----------|----------------|
| **Full-Text Search** | Tantivy-powered, same tech as BrainStore |
| **Sequence Operators** | `a -> b within 30s` - BTQL cannot express this |
| **Full-Text + Sequence** | Combine text search with ordering - unique to LMQL |
| **Open Source** | No vendor lock-in, self-hosted, audit the code |
| **Distributed Scaling** | Independent ingest/query node scaling |
| **Cost Model** | Object storage + scale-to-zero |

**Choose Braintrust when:**
- You want managed SaaS with minimal operations
- You need the evals/experiments ecosystem
- UI-driven exploration is your primary workflow

**Choose LMStore when:**
- You need sequence/pattern detection (retry chains, cascading errors, loops)
- You need to combine full-text search with sequence constraints
- You want open source with self-hosted deployment
- Cost efficiency on object storage matters
- You need independent scaling of ingest vs query nodes

### vs. ClickHouse

**ClickHouse** is a powerful columnar analytics database. It excels at:

- High-throughput aggregations
- Mature SQL ecosystem
- Sub-second analytics on large datasets
- Extensive function library

**LMQL** provides advantages for trace workloads:

- **No complex JOINs** for structural patterns - native `match {}` syntax
- **Typed stream shapes** catch errors early
- **Built-in EXPLAIN/PROFILE** (`lmstore query --explain/--profile`, `POST /query/explain`) for query optimization
- **Trace-aware indexing** optimized for span/trace lookups

**Query complexity comparison:**

| Pattern | LMQL | ClickHouse |
|---------|------|------------|
| Sequence detection | `match { span(...) -> span(...) }` | Self-join + window functions |
| Parent/child | `match { parent_of(p: span(...), c: span(...)) }` | Recursive CTE or multiple JOINs |
| Timing constraints | `within 30s` | Manual timestamp arithmetic |
| Typed results | Compile-time checking | Runtime errors |

### vs. Datadog

**Datadog** provides comprehensive full-stack observability:

- Unified metrics, traces, and logs
- Extensive integrations (400+)
- Dashboards and alerting
- APM with automatic instrumentation

**LMQL** offers advantages when you need:

- **Deeper query expressiveness** for complex trace analysis
- **Cost efficiency** with object storage backends
- **Open source** with no vendor lock-in
- **Custom pattern matching** that Datadog's query language can't express

**Complementary architecture:** Use Datadog for infrastructure monitoring and dashboards, route traces to LMQL for deep analysis.

### vs. Honeycomb

**Honeycomb** pioneered high-cardinality observability:

- BubbleUp for automatic anomaly detection
- Excellent high-cardinality handling
- Intuitive exploration UX
- Team collaboration features

**LMQL** provides advantages for:

- **Deterministic pattern matching** vs. exploratory BubbleUp
- **Explicit stream shapes** with typed transitions
- **Sequence operators** for ordered pattern detection
- **Streaming mode** for real-time alerting

**Key difference:** Honeycomb excels at exploration ("what's different?"), LMQL excels at verification ("find this specific pattern").

## When to Choose LMStore

### Choose LMStore when:

- You need **structural trace analysis** (parent/child, sequences, patterns)
- You're debugging **AI/LLM agent workflows** with complex tool usage
- You want **predictable, inspectable query execution** with EXPLAIN/PROFILE
- **Cost efficiency** on object storage matters (LMStore)
- You need **streaming alerts** on trace patterns
- You prefer **open source** with self-hosted deployment
- You need **independent scaling** of ingest and query capacity (LMStore)

### Consider alternatives when:

- You need **full-stack APM** with dashboards, alerts, and 400+ integrations (Datadog)
- You're primarily doing **experiment tracking and offline evaluation** (Braintrust)
- You need **general SQL analytics** beyond trace data (ClickHouse)
- You want **managed SaaS** with minimal operations (Honeycomb)
- **Exploratory analysis** is more important than deterministic patterns (Honeycomb BubbleUp)

## Migration Paths

### From ClickHouse

LMQL can coexist with ClickHouse. Common migration path:

1. **Dual-write traces** to both systems during evaluation
2. **Migrate trace queries** to LMQL syntax
3. **Keep ClickHouse** for non-trace analytics

Query translation guide:

| ClickHouse | LMQL |
|------------|------|
| `SELECT ... FROM spans WHERE ...` | `from spans() \| where ...` |
| `GROUP BY` | `summarize ... by ...` |
| `ORDER BY ... LIMIT` | `sort ... \| limit ...` |
| Self-join for sequences | `match { span(...) -> span(...) }` |
| Window functions for traces | `toTraces` |

### From Datadog/Honeycomb

1. **Configure OTLP export** (OTLP/gRPC on port 4317; OTLP/HTTP on 4318 is not implemented yet) to send traces to LMStore alongside your existing platform
2. **Use LMQL for deep analysis** while keeping existing platform for dashboards
3. **Optionally migrate** dashboards to Grafana with LMQL as data source

## Performance Benchmarks

LMQL is designed for predictable performance on trace workloads:

| Query Class | Target SLO | Description |
|-------------|------------|-------------|
| Trace-by-ID lookup | p95 < 1s | Retrieve full trace by trace_id |
| Filtered span search | p95 < 5s | Search spans with predicates (24h window) |
| Structural pattern match | p95 < 5s | `match { a -> b }` patterns (24h window) |
| Aggregation | p95 < 15s | `summarize` queries (7-day window) |

### Storage Efficiency

LMStore's three-tier storage architecture optimizes cost:

| Tier | Time Range | Storage | Index | Cost |
|------|------------|---------|-------|------|
| Hot | 0-12h | RAM | Full bf-tree | Highest |
| Warm | 12h-7d | SSD | Selective bf-tree | Medium |
| Cold | >7d | Object storage | Bloom filters | Lowest |

Object storage (S3, GCS) typically costs 10-100x less than managed observability platforms for the same data volume.

## Next Steps

- [Getting Started](getting-started/quickstart.md) - Install and run your first query
- [Use Cases](use-cases/index.md) - Ready-to-use queries for AI/LLM debugging
- [Language Reference](language/overview.md) - Complete syntax documentation
