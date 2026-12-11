# LMStore

**LMStore — the trace store and query engine for AI observability. Query it with LMQL.**

**LMStore** is the high-performance storage and server engine that ingests OpenTelemetry traces and executes queries over distributed trace data. **LMQL** is LMStore's trace-native query language.

## Components

| Component | What It Does | Analogy |
|-----------|--------------|---------|
| **LMQL** | Query language: syntax, operators, type system | SQL |
| **LMStore** | Storage engine: ingestion, storage, execution | PostgreSQL |
| **`lmstore` CLI** | Command-line interface for both | psql |

## LMQL Language Features

- **Trace-Native Semantics** — First-class support for parent/child relationships, trace ordering, and structural patterns
- **Stream Types** — Explicit `SpanStream`, `TraceStream`, and `TableStream` types for predictable query behavior
- **Pattern Matching** — Powerful structural matching with sequence operators (`->`) and timing constraints (`within`)
- **Query Introspection** — `EXPLAIN` and `PROFILE` as language primitives

## LMStore Engine Features

- **Object-Storage Native** — S3/MinIO as source of truth with tiered hot/warm/cold storage
- **Sub-Second Visibility** — Hot WAL architecture for querying recently ingested data
- **Distributed Scaling** — Independent horizontal scaling of ingest and query nodes
- **OpenTelemetry Compatible** — Native OTLP ingestion via gRPC and HTTP

## Quick Example

```lmql
from spans(project = "checkout")
| where span.start_time > ago(1h)
| where span.name matches "llm.*"
| to traces
| match {
    span(name = "tool.call") -> span(name = "llm.completion") within 5s
  }
| summarize
    count() as traces,
    p95(span.duration_ms) as p95_latency
  by span.resource.service_name
| sort p95_latency desc
| limit 10
```

## Getting Started

<div class="grid cards" markdown>

- :material-download: **[Installation](getting-started/installation.md)**

    Install LMStore via cargo or build from source

- :material-rocket-launch: **[Quickstart](getting-started/quickstart.md)**

    Run your first query in 5 minutes

- :material-cog: **[Configuration](getting-started/configuration.md)**

    Configure LMStore storage, ingestion, and query settings

</div>

## Learn More

- **[LMQL Language Reference](language/overview.md)** — Complete guide to LMQL syntax and semantics
- **[LMStore Architecture](architecture/overview.md)** — Storage engine design and distributed deployment
- **[API Reference](api/rest-api.md)** — LMStore REST API and OTLP ingestion endpoints
- **[Guides](guides/filtering-spans.md)** — Practical tutorials for common use cases
