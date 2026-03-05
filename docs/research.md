# Research Notes and Source Mapping

This document captures the primary sources used to shape LMQL and the concrete design implications.

## 1. Braintrust SQL/BTQL

Source:
- https://www.braintrust.dev/docs/reference/sql
- https://www.braintrust.dev/docs/observe/filter

Observed:
- Braintrust supports SQL and BTQL, with parser auto-detection.
- BTQL maps clause-by-clause (`select:`, `from:`, `filter:`, `dimensions:`, `sort:`, `limit:`), with BTQL-only `sample:` and `cursor:`.
- Query shapes include `spans`, `traces`, and `summary`.

LMQL decisions:
- Keep pipeline ergonomics.
- Add explicit shape typing and stronger semantics for structural/temporal trace logic.
- Adopt BTQL-style dual query surface behavior (SQL + pipeline) with mode auto-detection.

## 2. Grafana Tempo / TraceQL

Source:
- https://grafana.com/docs/tempo/latest/traceql/
- https://grafana.com/docs/tempo/latest/traceql/construct-traceql-queries/
- https://grafana.com/docs/tempo/latest/traceql/tune-traceql-queries/
- https://grafana.com/docs/tempo/latest/operations/dedicated_columns/
- https://grafana.com/docs/tempo/latest/introduction/architecture/

Observed:
- TraceQL is trace-structure-aware and includes structural operators.
- Some operators are marked experimental with potential false positives.
- Query performance guidance strongly emphasizes conjunction-friendly selectors, scoped attributes, fewer referenced columns, and dedicated columns over Parquet storage.
- Tempo architecture uses object storage as the durable store for tracing data.

LMQL decisions:
- Make structural semantics first-class, explicit, and testable.
- Encode pushdown- and scope-friendly patterns into planner rules and linting.
- Specify dedicated-column strategy in storage/index design.

## 3. OpenTelemetry trace and OTLP specs

Source:
- https://opentelemetry.io/docs/specs/otel/trace/api/
- https://opentelemetry.io/docs/specs/otlp/
- https://opentelemetry.io/docs/collector/configuration/

Observed:
- Span model includes IDs, parentage, kind, timestamps, attributes, links, events, status.
- OTLP is request/response over gRPC/HTTP with explicit partial-success semantics.
- Collector pipelines are receiver/processor/exporter based; enablement occurs in service pipelines; processor order matters.

LMQL decisions:
- Align language entities with OpenTelemetry data model.
- Require ingest contracts that preserve partial-success/rejection accounting.
- Assume collector-based ingestion and pipeline-aware operations.

## 4. Apache DataFusion

Source:
- https://datafusion.apache.org/user-guide/features.html
- https://datafusion.apache.org/user-guide/sql/explain.html
- https://datafusion.apache.org/library-user-guide/extending-sql.html
- https://datafusion.apache.org/library-user-guide/functions/adding-udfs.html
- https://datafusion.apache.org/library-user-guide/query-optimizer.html

Observed:
- DataFusion supports pushdown optimizations, streaming runtime primitives, custom `TableProvider`, UDF/UDAF/UDWF/UDTF, custom SQL extension points, and custom optimizer rules.
- `EXPLAIN` and `EXPLAIN ANALYZE` expose plan-level insight.

LMQL decisions:
- Keep execution architecture compatible with pluggable SQL kernels.
- Require explain/profile outputs independent of implementation choice.

## 5. Apache Parquet

Source:
- https://parquet.apache.org/docs/file-format/bloomfilter/
- https://parquet.apache.org/docs/file-format/pageindex/

Observed:
- Predicate pushdown is improved through min/max stats, dictionaries, bloom filters, and page-level index metadata.

LMQL decisions:
- Require segment metadata and indexes that enable aggressive pruning.
- Include scan-bytes minimization as a first-order optimization goal.

## 6. Apache Iceberg specification

Source:
- https://iceberg.apache.org/spec/

Observed:
- Snapshot- and manifest-based table metadata enables atomic commits and stable reader snapshots over immutable object-store files.

LMQL decisions:
- Require snapshot/manifest commit protocol for query consistency and safe garbage collection in object storage.

## 7. Required implementation stack (project constraint)

Source:
- https://github.com/microsoft/bf-tree
- https://github.com/spacejam/sled
- https://github.com/rkyv/rkyv
- https://github.com/Smolyan91/async-nng

Observed:
- The project architecture scope mandates these components as implementation constraints.

LMQL decisions:
- `bf-tree` is mandatory for hot mutable indexing.
- `sled` is mandatory for local durable metadata and WAL bookkeeping.
- `rkyv` is mandatory for internal binary serialization on critical data paths.
- `async-nng` is mandatory for distributed query transport.
