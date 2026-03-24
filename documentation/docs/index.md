# LMQL

**The query language for AI observability**

LMQL is a trace-native query language designed for modern AI observability systems. It provides expressive, high-performance queries over distributed traces with first-class support for temporal relationships, structural patterns, and streaming analytics.

## Features

- **Trace-Native Semantics** - First-class support for parent/child relationships, trace ordering, and structural patterns
- **Stream Types** - Explicit `SpanStream`, `TraceStream`, and `TableStream` types for predictable query behavior
- **Pattern Matching** - Powerful structural matching with sequence operators and timing constraints
- **High Performance** - Streaming aggregations, segment-level filtering, and query optimization
- **OpenTelemetry Compatible** - Native OTLP ingestion via gRPC and HTTP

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

    Install LMQL via cargo or build from source

- :material-rocket-launch: **[Quickstart](getting-started/quickstart.md)**

    Run your first query in 5 minutes

- :material-cog: **[Configuration](getting-started/configuration.md)**

    Configure storage, ingestion, and query settings

</div>

## Learn More

- **[Language Reference](language/overview.md)** - Complete guide to LMQL syntax and semantics
- **[Architecture](architecture/overview.md)** - Understand how LMQL works under the hood
- **[API Reference](api/rest-api.md)** - REST API and OTLP ingestion endpoints
- **[Guides](guides/filtering-spans.md)** - Practical tutorials for common use cases
