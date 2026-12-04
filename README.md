# LMQL + LMStore

[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)
[![CI](https://github.com/lmql-dev/lmql/actions/workflows/ci.yml/badge.svg)](https://github.com/lmql-dev/lmql/actions)
[![Rust](https://img.shields.io/badge/rust-1.75+-orange.svg)](https://www.rust-lang.org)
[![Docs](https://img.shields.io/badge/docs-lmql.dev-blue)](https://lmql.dev)
[![Discord](https://img.shields.io/badge/discord-join-7289da)](https://discord.gg/lmql)

**The query language and storage engine for AI observability**

**LMQL** is a trace-native query language designed for AI observability systems. **LMStore** is the high-performance storage and server engine that executes LMQL queries over distributed trace data.

| Component | Purpose | Analogy |
|-----------|---------|---------|
| **LMQL** | Query language: syntax, operators, type system | SQL |
| **LMStore** | Storage engine: ingestion, storage, execution | PostgreSQL |
| **CLI** | Command-line interface for both | psql |

```
┌────────────────────────────────────────────┐
│               User Query                    │
│  "from spans() | where status = 'error'"   │
└────────────────────┬───────────────────────┘
                     │
                     ▼
┌────────────────────────────────────────────┐
│                  LMQL                       │
│  • Syntax and grammar                       │
│  • Type system (SpanStream, TraceStream)    │
│  • Operators (where, match, summarize)      │
└────────────────────┬───────────────────────┘
                     │
                     ▼
┌────────────────────────────────────────────┐
│                LMStore                      │
│  • Parse and optimize LMQL queries          │
│  • OTLP ingestion (gRPC/HTTP)               │
│  • Storage (bf-tree, S3, WAL)               │
│  • Execute and return results               │
└────────────────────────────────────────────┘
```

## Quick Start

### 1. Build from source

```bash
git clone https://github.com/lmql-dev/lmql.git
cd lmql
cargo build --release
```

### 2. Start LMStore

```bash
./target/release/lmql server
```

LMStore exposes:
- **HTTP API** on port 8080
- **OTLP gRPC** on port 4317
- **OTLP HTTP** on port 4318

### 3. Send traces

Point your OpenTelemetry collector to LMStore:

```yaml
# otel-collector-config.yaml
exporters:
  otlp:
    endpoint: "localhost:4317"
    tls:
      insecure: true

service:
  pipelines:
    traces:
      exporters: [otlp]
```

### 4. Query your data

```bash
./target/release/lmql query "from spans() | where span.start_time > ago(1h) | limit 10"
```

## Features

- **Full-text search** — Tantivy-powered sub-second search across error messages, span names, and attributes
- **Sequence operators** — `->` and `within` for finding patterns like "error followed by fallback within 30s"
- **Full-text + Sequence combo** — Combine text search with ordering constraints (unique to LMQL)
- **Trace-native semantics** — First-class support for parent/child relationships and structural patterns
- **Typed stream shapes** — Explicit `SpanStream`, `TraceStream`, and `TableStream` transitions
- **OpenTelemetry native** — OTLP gRPC and HTTP ingestion with semantic convention support

## Why LMQL + LMStore?

**LMQL** is the query language built specifically for AI observability. **LMStore** is the storage engine that makes it fast. While general-purpose databases treat traces as logs or tables, LMQL understands trace structure natively, and LMStore provides sub-second query visibility over petabytes of trace data.

### LMQL Language Features

| Capability | LMQL | BTQL | Traditional SQL |
|------------|------|------|-----------------|
| **Full-text search** | `match "query"` (Tantivy) | `MATCH()` (Tantivy) | Custom |
| **Sequence operators** | `a -> b within 30s` | Not supported | Complex JOINs |
| **Full-text + Sequence** | Yes | Not supported | Not supported |
| **Typed stream shapes** | Explicit transitions | Implicit | N/A |

### LMStore Engine Features

| Capability | LMStore | BrainStore | Traditional |
|------------|---------|------------|-------------|
| **Full-text search** | < 500ms p95 | < 500ms p95 | ~1s+ |
| **Object-storage native** | Yes | Yes | Varies |
| **Distributed scaling** | Independent ingest/query | Yes | Coupled |
| **Open source** | Yes | No | Varies |

### The Killer Feature: Full-Text + Sequence

LMQL can combine Tantivy-powered full-text search with sequence operators. **No other query language can do this:**

```lmql
-- Find "rate limit" errors followed by model fallback within 10 seconds
from spans(project = "agent")
| where span.attributes.error_message match "rate limit"   -- Full-text search
| to traces
| match {
    rate_limited: span(status = "error")
    -> fallback: span(name = "llm.completion" and attributes.is_fallback = true)
    within 10s
  }
| summarize count() as rate_limit_fallbacks by rate_limited.resource.service_name
```

BTQL has full-text search. BTQL has trace filtering. But BTQL **cannot combine them with ordering constraints** - you'd need post-processing.

### Built for AI/LLM Debugging

More examples of queries AI engineers need:

```lmql
-- Find tool retry chains: failure -> same tool succeeds
from spans(project = "agent")
| to traces
| match {
    fail: span(name = "tool.call" and status = "error")
    -> success: span(name = "tool.call" and attributes.tool = fail.attributes.tool and status = "ok")
    within 60s
  }
```

These queries are **4-6 lines in LMQL**. In SQL, they require complex self-joins, window functions, and careful timestamp handling — typically 25+ lines. In BTQL, they're simply not expressible.

### Comparison with Alternatives

Like Braintrust separates BTQL (language) from BrainStore (engine), we separate LMQL (language) from LMStore (engine):

| vs. | LMQL + LMStore Advantage |
|-----|--------------------------|
| **Braintrust (BTQL + BrainStore)** | Sequence operators, full-text + sequence combo, **open source** |
| **ClickHouse** | Trace-native semantics, no complex JOINs for patterns |
| **Datadog** | Query depth, cost efficiency, open source |
| **Honeycomb** | Deterministic patterns, explicit stream shapes |

**Honest note:** Braintrust has advantages too - managed SaaS, evals/experiments ecosystem, enterprise adoption. Choose LMQL when you need sequence detection or prefer open source.

See the full [Comparison Guide](https://lmql.dev/comparison/) for detailed analysis.

## Use Cases

LMQL includes ready-to-use queries for common AI/LLM debugging scenarios:

- **[Tool Call Failures](https://lmql.dev/use-cases/tool-call-failures/)** — Find failures, retries, and abandonment patterns
- **[Model Fallbacks](https://lmql.dev/use-cases/fallback-detection/)** — Detect GPT-4 → GPT-3.5 fallback chains
- **[Latency Analysis](https://lmql.dev/use-cases/latency-analysis/)** — Break down prompt-to-response time
- **[Agent Root Cause](https://lmql.dev/use-cases/agent-root-cause/)** — Debug complex agent failures

Browse all [Use Cases](https://lmql.dev/use-cases/).

## Example

Find traces where a browser tool call was followed by a fallback LLM completion:

```lmql
from spans(project = "checkout")
| where span.ts >= now() - 24h
| to traces by trace_id
| match {
    span(name = "tool.call" and attributes.tool = "browser")
    -> span(name = "llm.completion" and attributes.model = "fallback") within 20s
  }
| summarize
    count(*) as traces,
    p95(span.duration_ms) as p95_latency
  by resource.service.name
| sort p95_latency desc
| limit 20
```

## Performance Targets

| Query Class | SLO |
|-------------|-----|
| Trace-by-ID lookup | p95 < 1s |
| Filtered span search | p95 < 5s |
| Structural pattern match | p95 < 5s |
| Aggregation (7-day window) | p95 < 15s |

## Documentation

Full documentation is available at [lmql.dev](https://lmql.dev):

- [Getting Started](https://lmql.dev/getting-started/quickstart/) — Installation and first query
- [LMQL Language Reference](https://lmql.dev/language/overview/) — Query syntax and semantics
- [LMStore Architecture](https://lmql.dev/architecture/overview/) — Storage and server design
- [API Reference](https://lmql.dev/api/rest-api/) — REST and CLI usage

## Technical Stack

LMStore is built on a carefully chosen foundation:

- **[bf-tree](https://github.com/microsoft/bf-tree)** — Hot mutable indexing and candidate generation
- **[sled](https://sled.rs)** — Local durable metadata and WAL
- **[rkyv](https://rkyv.org)** — Zero-copy binary serialization (WAL, manifests, index entries)
- **[Vortex](https://vortex.dev)** — Columnar segment files with ranged reads and scan pushdown ([format v2](docs/segment-format-v2.md))
- **[async-nng](https://docs.rs/async-nng)** — Distributed messaging

## Contributing

We welcome contributions to both LMQL and LMStore! See our [development guide](https://lmql.dev/contributing/development/) for setup instructions and guidelines.

## License

Apache-2.0 — see [LICENSE](LICENSE) for details.
