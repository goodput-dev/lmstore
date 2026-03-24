# LMQL

[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)
[![CI](https://github.com/lmql-dev/lmql/actions/workflows/ci.yml/badge.svg)](https://github.com/lmql-dev/lmql/actions)
[![Rust](https://img.shields.io/badge/rust-1.75+-orange.svg)](https://www.rust-lang.org)
[![Docs](https://img.shields.io/badge/docs-lmql.dev-blue)](https://lmql.dev)
[![Discord](https://img.shields.io/badge/discord-join-7289da)](https://discord.gg/lmql)

**The query language for AI observability**

LMQL is a trace-native query language designed for AI observability systems. It provides first-class semantics for temporal and structural trace analysis, going beyond what SQL or pipeline-style query languages can express.

## Quick Start

### 1. Build from source

```bash
git clone https://github.com/lmql-dev/lmql.git
cd lmql
cargo build --release
```

### 2. Start the server

```bash
./target/release/lmql server
```

The server exposes:
- **HTTP API** on port 8080
- **OTLP gRPC** on port 4317
- **OTLP HTTP** on port 4318

### 3. Send traces

Point your OpenTelemetry collector to LMQL:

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

- **Trace-native semantics** — First-class support for parent/child relationships, ordering, and structural patterns
- **Typed stream shapes** — Explicit `SpanStream`, `TraceStream`, and `TableStream` transitions eliminate aggregation ambiguity
- **Pattern matching** — Sequence operators with timing constraints (`->`, `within`) for finding complex trace patterns
- **Dual query surface** — SQL and pipeline modes with automatic detection
- **Performance-first** — `EXPLAIN` and `PROFILE` as language primitives with predictable pushdown behavior
- **OpenTelemetry native** — OTLP gRPC and HTTP ingestion with semantic convention support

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
- [Language Reference](https://lmql.dev/language/overview/) — Query syntax and semantics
- [Architecture](https://lmql.dev/architecture/overview/) — System design and storage
- [API Reference](https://lmql.dev/api/rest-api/) — REST and CLI usage

## Technical Stack

LMQL is built on a carefully chosen foundation:

- **[bf-tree](https://github.com/microsoft/bf-tree)** — Hot mutable indexing and candidate generation
- **[sled](https://sled.rs)** — Local durable metadata and WAL
- **[rkyv](https://rkyv.org)** — Zero-copy binary serialization
- **[async-nng](https://docs.rs/async-nng)** — Distributed messaging

## Contributing

We welcome contributions! See our [development guide](https://lmql.dev/contributing/development/) for setup instructions and guidelines.

## License

Apache-2.0 — see [LICENSE](LICENSE) for details.
