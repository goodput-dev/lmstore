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
- **Query Introspection** — `EXPLAIN` and `PROFILE` via `lmstore query --explain` / `--profile` and `POST /query/explain`

## LMStore Engine Features

- **Object-Storage Native** — S3/MinIO as source of truth with tiered hot/warm/cold storage
- **Sub-Second Visibility** — Hot WAL architecture for querying recently ingested data
- **Distributed Scaling** — Independent horizontal scaling of ingest and query nodes
- **OpenTelemetry Compatible** — OTLP traces, logs and metrics over gRPC (port 4317) and OTLP/HTTP (port 4318), with project-scoped ingest keys

## Around the Store

- **[Web UI](guides/web-ui.md)** — Sign in, browse traces as a waterfall, follow coding-agent sessions, run LMQL, see tokens and spend
- **[Accounts, projects and keys](api/accounts.md)** — Users, organizations, roles, project ingest and API keys, quotas
- **[Langfuse and LangSmith SDKs](api/sdk-compat.md)** — Send traces from those SDKs by changing only the host and key
- **[Coding agents](guides/coding-agents.md)** — Claude Code, Codex, Gemini CLI, Copilot and Cline telemetry
- **[VS Code extension](guides/vscode.md)** — Traces and agent sessions in the editor
- **[Scoring spans](guides/scorers.md)** — Rhai scorers over a query's spans with `lmstore eval`

## Quick Example

```lmql
from spans(project = "checkout")
| where span.start_time > ago(1h)
| toTraces
| match {
    tool: span(span.name = "tool.call") -> llm: span(span.name = "llm.completion") within 5s
  }
| select trace.trace_id, trace.duration_ms, tool.attributes.tool, llm.duration_ms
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
