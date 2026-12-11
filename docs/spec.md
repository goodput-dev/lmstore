# LMStore Specification

## 1. Problem

Existing query systems for trace data generally provide either:
- SQL-first analytics that treat spans as rows, or
- pipeline query syntaxes that are readable but weakly typed and weakly composable.

For AI/agent workloads, this is insufficient. The query language must handle:
- nested span attributes and high-cardinality fields,
- structural and temporal relationships across spans,
- both interactive and streaming query execution,
- predictable performance on object-storage-backed datasets.

## 2. Product goals

LMQL v1 MUST provide:

1. First-class trace semantics.
2. Explicit stream-shape transitions.
3. Composable and reusable query building blocks.
4. Strong performance characteristics with explainability.
5. Compatibility with collector-based ingestion and object storage backends.

## 2.1 Baseline and differentiation

LMQL is explicitly designed to exceed BTQL-style clause pipelines in these areas:

1. Native structural trace predicates instead of row-only filtering.
2. Explicit, typed shape transitions instead of implicit shape switching.
3. Reusable query definitions (`let`, parameterized patterns) as a language primitive.
4. Streaming semantics (windows, watermarks, incremental updates) as first-class behavior.
5. Required explain/profile outputs tied to optimization guarantees.

## 3. Non-goals (v1)

1. Full general-purpose graph query language.
2. Arbitrary recursive fixed-point queries.
3. Complete SQL dialect replacement.
4. UI/query-builder specification.

## 4. Assumptions

1. Telemetry is ingested via a collector (OpenTelemetry-compatible pipeline).
2. Trace payloads are written to object storage as immutable columnar segments (Vortex, format v2), one project per segment.
3. A query service maintains hot metadata and index state for fast filtering.
4. Multi-tenant isolation is required.
5. Cost posture favors object storage durability and a small always-on server footprint with elastic scaling for ingest/query bursts.

## 4.1 Mandatory implementation constraints

The reference LMQL architecture for this project MUST use:

1. `bf-tree` as the hot mutable indexing structure for selective query acceleration.
2. `sled` as the local embedded durable store for metadata, WAL bookkeeping, and operational state.
3. `rkyv` as the canonical serialization format for internal records that require fast decode/zero-copy access (WAL entries, manifests, index payloads). Span segments use the columnar Vortex format instead (see FR-18 and [segment-format-v2.md](segment-format-v2.md)).
4. `async-nng` as the inter-node transport for query-plan distribution and batch/result streaming.

## 5. Personas and core jobs

1. Incident responder: find failing traces and causal paths in seconds.
2. LLM quality engineer: correlate model/tool behavior with score regressions.
3. Platform engineer: build reusable org-level query modules and alerts.
4. SRE: run large-window analytics with controlled cost.

## 6. Functional requirements

### FR-1 Data model

LMQL MUST model `Span`, `Trace`, `Event`, and `Link` entities aligned to OpenTelemetry semantics.

### FR-2 Stream shapes

LMQL MUST expose explicit typed stream outputs:
- `SpanStream`
- `TraceStream`
- `TableStream`

Operators MUST declare input/output shape.

### FR-3 Structural query operators

LMQL MUST support parent/child/ancestor/descendant semantics and ordered sequence matching inside traces.

### FR-4 Temporal predicates

LMQL MUST support temporal relationships (`before`, `after`, bounded `within`) between bound spans.

### FR-5 Scoped predicates

LMQL MUST support scope-qualified fields (`span.*`, `resource.*`, `event.*`, `link.*`, `trace:*`).

### FR-6 Reuse

LMQL MUST support `let` bindings for reusable predicates and pattern fragments.

### FR-7 Aggregation

LMQL MUST support grouped aggregations over both span and trace shapes, including percentile functions.

### FR-8 Streaming mode

LMQL MUST support incremental evaluation with windows, watermarks, and emission cadence.

### FR-9 Explainability

LMQL MUST support:
- `EXPLAIN` (logical + physical plan),
- `PROFILE` (runtime metrics by operator),
- index usage visibility.

### FR-10 Pagination and partial results

LMQL MUST support deterministic pagination and progressive result streaming for long-running queries.

### FR-11 Multi-tenancy

LMQL MUST enforce tenant/project boundaries in parsing, planning, and execution.

### FR-12 Alert-readiness

LMQL queries MUST be executable in continuous mode with stable evaluation semantics.

### FR-13 Compatibility surface

LMQL MUST support a dual query surface inspired by BTQL design:
- SQL query mode for relational workflows.
- LMQL pipeline mode for trace-native structural workflows.
- Query-mode auto-detection at API boundary based on query shape/prefix, with explicit override support.

### FR-14 Deterministic semantics

Given the same snapshot and settings, LMQL MUST return deterministic results.

### FR-15 Error model

LMQL MUST provide explicit parser, type, planning, and runtime error classes with actionable messages.

### FR-16 bf-tree integration

The query execution stack MUST route selective predicate planning through `bf-tree` indexes when available and expose this decision in `EXPLAIN`.

### FR-17 sled integration

The system MUST persist metadata state needed for crash recovery and operational continuity in `sled`.

### FR-18 rkyv and columnar segment integration

The system MUST use `rkyv`-encoded payloads for internal index/record representations on critical lookup paths (WAL, manifest, index entries).

Span segments MUST use the columnar segment format v2 (Vortex files, [segment-format-v2.md](segment-format-v2.md)) so that scans can push projections and filters into the reader and fetch only the byte ranges they need. Legacy rkyv segments (format v1) MUST remain readable until migrated (`lmstore storage migrate`); all writers (ingest, compaction, migration) produce v2.

### FR-19 async-nng integration

Distributed execution MUST use `async-nng` messaging for coordinator/worker control and data streaming channels.

## 7. Non-functional requirements

### NFR-1 Latency targets (interactive)

See [Performance Specification](performance.md) for detailed SLOs by query class. Summary targets on warm cache:
- Indexed lookup (24h): p95 <= 1s
- Selective search (24h): p95 <= 5s
- Aggregation (7d): p95 <= 15s

### NFR-2 Throughput targets (ingest)

The system SHOULD sustain sustained ingest without dropping accepted spans, subject to configured admission control.

### NFR-3 Storage efficiency

The system SHOULD use columnar compression and predicate pushdown metadata to minimize scanned bytes.

Segment format v2 meets this with Vortex's adaptive columnar encodings, per-chunk statistics (zone maps) and ranged reads: a projected, filtered scan fetches the file tail plus only the column chunks it needs. Measured sizes and scan costs against format v1 and Parquet are in [performance.md](performance.md) §4.7. Segments hold one project each and media bytes are stored once per project as content-addressed blobs, never inside segments.

### NFR-4 Observability

The query and ingest subsystems MUST emit metrics sufficient to debug latency, scan volume, queueing, and rejection causes.

### NFR-5 Fault tolerance

Segment writes MUST be crash-safe and idempotent under retried collector deliveries.

### NFR-6 Cost efficiency and elasticity

The system MUST optimize for object-storage-backed durability with minimal always-on compute, and MUST support elastic scale-out/in for ingest and query workloads.

## 8. Acceptance criteria

1. Language conformance test suite covering parser, typing, and semantic operators.
2. Golden query corpus with expected outputs for structural/temporal cases.
3. Benchmark suite showing SLO compliance for representative workloads.
4. Explain/profile output validation for index and pushdown behavior.
5. End-to-end ingest test with collector retries and partial-success handling.
6. Differentiation suite: each LMQL-only capability in section 2.1 has at least one passing conformance query that cannot be expressed without custom extensions in plain BTQL-style clause mapping.
7. Dual-surface conformance suite: SQL-mode and LMQL-mode auto-detection plus explicit mode override must produce deterministic parser routing.

## 9. Open questions

1. Exact UDF sandbox and security model.
2. Cross-tenant federation semantics.
3. Cost-based optimizer details for mixed index + scan plans.
4. `rkyv` schema evolution and backward compatibility policy for persisted records (WAL, manifest, index). Segment compatibility is defined in [segment-format-v2.md](segment-format-v2.md).
5. `async-nng` delivery guarantees and retry model for distributed operators.

Note: `bf-tree` recovery strategy is addressed in [Architecture Specification](architecture.md) section 11.11.
