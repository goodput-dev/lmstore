# LMQL

LMQL is a trace-native query language and execution model for AI observability systems.

It is designed for environments that:
- ingest spans through a collector pipeline,
- store data in object storage,
- need low-latency interactive debugging and high-throughput analytics,
- require query semantics that go beyond SQL and BTQL for temporal and structural trace analysis.

## Project status

This repository currently contains the LMQL specification set.

## Documentation

- [Specification](docs/spec.md)
- [Language specification](docs/language.md)
- [Architecture](docs/architecture.md)
- [Performance and SLOs](docs/performance.md)
- [Research and references](docs/research.md)
- [Implementation roadmap](docs/roadmap.md)

## What LMQL adds beyond BTQL-style pipelines

- First-class trace semantics (ordering, parent/child, descendant, scoped existence).
- Dual query surface (SQL + LMQL pipeline) with BTQL-style mode auto-detection.
- Explicit stream shapes (`SpanStream`, `TraceStream`, `TableStream`) to remove aggregation ambiguity.
- Composable query modules (`let`, reusable predicates, parameterized patterns).
- Performance as a language concern (`EXPLAIN`, `PROFILE`, predictable pushdown behavior).
- Streaming query mode for live dashboards and alerting.

## Example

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

## Scope

LMQL is specified here as:
- language semantics,
- storage and execution requirements,
- measurable performance objectives.

Implementation choices (engine/library/runtime) are constrained by these specs, not the other way around.

## Mandatory implementation stack

LMQL architecture requires these components:
- `bf-tree` (https://github.com/microsoft/bf-tree) for hot mutable indexing and candidate generation.
- `sled` for local durable metadata/WAL state and operational state.
- `rkyv` for zero-copy binary serialization of index payloads and internal records.
- `async-nng` for coordinator/worker messaging and streaming data-plane transport.

## Cost posture

LMQL is designed for object-storage-first durability with a small always-on server footprint and elastic scale on ingest/query demand.
