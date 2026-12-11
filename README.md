# LMStore

[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)
[![Test](https://github.com/goodput-dev/lmstore/actions/workflows/test.yml/badge.svg)](https://github.com/goodput-dev/lmstore/actions/workflows/test.yml)
[![Benchmarks](https://github.com/goodput-dev/lmstore/actions/workflows/benchmark.yml/badge.svg)](https://github.com/goodput-dev/lmstore/actions/workflows/benchmark.yml)
[![Rust](https://img.shields.io/badge/rust-1.95+-orange.svg)](https://www.rust-lang.org)
[![Docs](https://img.shields.io/badge/docs-lmstore.goodput.dev-blue)](https://lmstore.goodput.dev)

**LMStore — the trace store and query engine for AI observability. Query it with LMQL.**

**LMStore** is the high-performance storage and server engine that ingests OpenTelemetry traces and executes queries over distributed trace data. **LMQL** is LMStore's trace-native query language.

| Component | Purpose | Analogy |
|-----------|---------|---------|
| **LMQL** | Query language: syntax, operators, type system | SQL |
| **LMStore** | Storage engine: ingestion, storage, execution | PostgreSQL |
| **`lmstore` CLI** | Command-line interface for both | psql |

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
│  • OTLP ingestion (gRPC)                    │
│  • Storage (bf-tree, S3, WAL)               │
│  • Execute and return results               │
└────────────────────────────────────────────┘
```

## Quick Start

### 1. Build from source

```bash
git clone https://github.com/goodput-dev/lmstore.git
cd lmstore
cargo build --release
```

### 2. Start LMStore

```bash
./target/release/lmstore server --api-key dev-secret
```

LMStore exposes:
- **HTTP API** on port 8080 (`/query`, `/query/explain`, `/health`, `/status`, `/metrics`, `/admin/...`)
- **OTLP gRPC** on port 4317
- **Prometheus metrics** on port 9090

Data is stored in `~/.lmql/data` (`--data-dir` to change). Configure with a
TOML file (`--config`, see [`config/example.toml`](config/example.toml)) or
`LMQL_*` environment variables; see `lmstore server --help` and the
[configuration guide](documentation/docs/getting-started/configuration.md).
OTLP/HTTP (port 4318) is not implemented yet: export over gRPC.

Or with Docker:

```bash
docker build -t lmstore .
docker run --rm -p 8080:8080 -p 4317:4317 -p 9090:9090 \
  -e LMQL_AUTH_API_KEYS=dev-secret lmstore
```

### 3. Send traces

Point your OpenTelemetry SDK or collector at LMStore over OTLP gRPC:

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

Or send a test trace (Linux; elsewhere drop `--network host` and use `host.docker.internal:4317`):

```bash
docker run --rm --network host \
  ghcr.io/open-telemetry/opentelemetry-collector-contrib/telemetrygen:latest \
  traces --otlp-insecure --otlp-endpoint localhost:4317 --traces 1 --service quickstart-demo
```

Spans are queryable once written to a segment (every 10s by default).

### 4. Query your data

```bash
curl -X POST http://localhost:8080/query \
  -H "Authorization: Bearer dev-secret" \
  -H "Content-Type: application/json" \
  -d '{"query": "from spans() | where span.start_time > ago(1h) | limit 10"}'

# or read the local data directory directly
./target/release/lmstore query "from spans() | where span.start_time > ago(1h) | limit 10"
```

## Features

- **Full-text search** — Tantivy-powered sub-second search across error messages, span names, and attributes
- **Sequence operators** — `->` and `within` for finding patterns like "error followed by fallback within 30s"
- **Full-text + Sequence combo** — Combine text search with ordering constraints (unique to LMStore's LMQL)
- **Trace-native semantics** — First-class support for parent/child relationships and structural patterns
- **Typed stream shapes** — Explicit `SpanStream`, `TraceStream`, and `TableStream` transitions
- **OpenTelemetry native** — OTLP gRPC ingestion with semantic convention support (OTLP/HTTP planned)

## Why LMStore?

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

| vs. | LMStore (with LMQL) Advantage |
|-----|--------------------------|
| **Braintrust (BTQL + BrainStore)** | Sequence operators, full-text + sequence combo, **open source** |
| **ClickHouse** | Trace-native semantics, no complex JOINs for patterns |
| **Datadog** | Query depth, cost efficiency, open source |
| **Honeycomb** | Deterministic patterns, explicit stream shapes |

**Honest note:** Braintrust has advantages too - managed SaaS, evals/experiments ecosystem, enterprise adoption. Choose LMStore when you need sequence detection or prefer open source.

See the full [Comparison Guide](https://lmstore.goodput.dev/compare/) for detailed analysis.

## Use Cases

LMStore ships ready-to-use LMQL queries for common AI/LLM debugging scenarios:

- **[Tool Call Failures](https://lmstore.goodput.dev/use-cases/tool-call-failures/)** — Find failures, retries, and abandonment patterns
- **[Model Fallbacks](https://lmstore.goodput.dev/use-cases/fallback-detection/)** — Detect GPT-4 → GPT-3.5 fallback chains
- **[Latency Analysis](https://lmstore.goodput.dev/use-cases/latency-analysis/)** — Break down prompt-to-response time
- **[Agent Root Cause](https://lmstore.goodput.dev/use-cases/agent-root-cause/)** — Debug complex agent failures

Browse all [Use Cases](https://lmstore.goodput.dev/use-cases/).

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

Full documentation is available at [lmstore.goodput.dev](https://lmstore.goodput.dev) and in [`documentation/`](documentation/docs):

- [Quickstart](https://lmstore.goodput.dev/quickstart/) — Installation and first query
- [LMQL Language Reference](https://lmstore.goodput.dev/language/) — Query syntax and semantics
- [LMStore Engine](https://lmstore.goodput.dev/engine/) — Storage and server design
- [API Reference](documentation/docs/api) — REST and CLI usage

## Technical Stack

LMStore is built on a carefully chosen foundation:

- **[bf-tree](https://github.com/microsoft/bf-tree)** — Hot mutable indexing and candidate generation
- **[sled](https://sled.rs)** — Local durable metadata and WAL
- **[rkyv](https://rkyv.org)** — Zero-copy binary serialization (WAL, manifests, index entries)
- **[Vortex](https://vortex.dev)** — Columnar segment files with ranged reads and scan pushdown ([format v2](docs/segment-format-v2.md))
- **[async-nng](https://docs.rs/async-nng)** — Distributed messaging

## Contributing

We welcome contributions to LMStore and its LMQL language! See our [development guide](documentation/docs/contributing/development.md) for setup instructions and guidelines.

## License

Apache-2.0 — see [LICENSE](LICENSE) for details.
