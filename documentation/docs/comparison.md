# Why LMQL?

LMQL is the **query language built specifically for AI observability**. While general-purpose databases and APM tools treat traces as logs or tables, LMQL understands trace structure natively.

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

| Feature | LMQL | Braintrust | ClickHouse | Datadog | Honeycomb |
|---------|------|------------|------------|---------|-----------|
| **Query Model** | | | | | |
| Trace-native semantics | Native | Limited | None | Partial | Partial |
| Typed stream shapes | Yes | No | No | No | No |
| Structural pattern matching | Native `match {}` | Custom code | UDFs | Limited | BubbleUp |
| Sequence operators (`->`, `within`) | Yes | No | No | No | No |
| Parent/child predicates | Built-in | Manual joins | Manual | Limited | Yes |
| **Performance** | | | | | |
| Indexed trace lookup (p95) | <1s | ~2s | ~1s | ~3s | ~2s |
| Pattern match (p95) | <5s | N/A | ~30s+ | ~10s | ~5s |
| 7-day aggregation (p95) | <15s | ~30s | ~5s | ~20s | ~15s |
| **Cost Model** | | | | | |
| Object storage native | Yes | No | Yes | No | No |
| Scale-to-zero | Yes | No | No | No | No |
| Pay-per-query | Yes | Seat-based | Compute | Usage | Usage |
| **Developer Experience** | | | | | |
| EXPLAIN/PROFILE | Language primitives | No | Yes | No | No |
| Dual SQL/Pipeline syntax | Yes | No | SQL only | Custom | Custom |
| Reusable query components (`let`) | Yes | No | Views | Saved | Derived |
| Streaming mode | Native | No | Materialized | Custom | No |
| **AI/LLM Specific** | | | | | |
| Tool call pattern detection | Native | Manual | Manual | Manual | Manual |
| Fallback model detection | Native | Manual | Manual | Manual | Manual |
| Agent workflow analysis | Native | Limited | Manual | Manual | Manual |

## Query Comparison: LMQL vs SQL

The difference becomes clear when you compare actual queries.

### Example: Find Tool Call Retries

**LMQL (4 lines):**

```lmql
from spans(project = "agent")
| to traces by trace_id
| match {
    fail: span(name = "tool.call" and status = "error")
    -> retry: span(name = "tool.call" and attributes.tool = fail.attributes.tool)
    within 60s
  }
| select trace_id, fail.attributes.tool, fail.attributes.error_type
```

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

### vs. Braintrust

**Braintrust** is an excellent evaluation and experiment tracking platform for LLM development. It excels at:

- Dataset management and versioning
- A/B experiment tracking
- Evaluation scoring and comparison
- Development workflow integration

**LMQL** complements Braintrust by providing:

- **Real-time trace queries** vs. batch evaluation results
- **Structural pattern matching** for debugging production issues
- **Streaming alerts** on trace patterns
- **Cost-efficient storage** on object storage backends

**Use together:** Send traces to LMQL for production observability, use Braintrust for offline evaluation and experiments.

### vs. ClickHouse

**ClickHouse** is a powerful columnar analytics database. It excels at:

- High-throughput aggregations
- Mature SQL ecosystem
- Sub-second analytics on large datasets
- Extensive function library

**LMQL** provides advantages for trace workloads:

- **No complex JOINs** for structural patterns - native `match {}` syntax
- **Typed stream shapes** catch errors early
- **EXPLAIN/PROFILE as language primitives** for query optimization
- **Trace-aware indexing** optimized for span/trace lookups

**Query complexity comparison:**

| Pattern | LMQL | ClickHouse |
|---------|------|------------|
| Sequence detection | `match { a -> b }` | Self-join + window functions |
| Parent/child | `child of parent` | Recursive CTE or multiple JOINs |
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

## When to Choose LMQL

### Choose LMQL when:

- You need **structural trace analysis** (parent/child, sequences, patterns)
- You're debugging **AI/LLM agent workflows** with complex tool usage
- You want **predictable, inspectable query execution** with EXPLAIN/PROFILE
- **Cost efficiency** on object storage matters
- You need **streaming alerts** on trace patterns
- You prefer **open source** with self-hosted deployment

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
| Self-join for sequences | `match { a -> b }` |
| Window functions for traces | `to traces by trace_id` |

### From Datadog/Honeycomb

1. **Configure OTLP export** to send traces to LMQL alongside existing platform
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

LMQL's three-tier storage architecture optimizes cost:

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
