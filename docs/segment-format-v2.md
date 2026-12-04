# Segment format v2 (Vortex)

Status: implemented. All writers (ingest, compaction, migration) produce v2. Format v1 is read-only.

Code: `crates/lmql-storage/src/{columnar,segment,segment_reader,vortex_io,segment_v1,blobs,retention,lifecycle}.rs`.

## 1. Summary

| | v1 (legacy) | v2 |
|---|---|---|
| Encoding | one rkyv blob per segment | [Vortex](https://vortex.dev/) file, one row per span |
| Extension / key | `segments/YYYY/MM/DD/{id}.seg` | `segments/{project_hash}/YYYY/MM/DD/{id}.vortex` |
| Projects per segment | any | exactly one (`_mixed/` only for legacy data) |
| Timestamps | milliseconds | nanoseconds |
| Reads | whole object, full decode | file tail + byte ranges of the projected columns/chunks |
| Pushdown | none | projection + filters (time, project, name, service, status; modality in the reader API) |
| Integrity | semantic checksum | semantic checksum + content checksum over every field |
| Media | n/a | references only; bytes in `blobs/{project_hash}/{sha256}` |

`project_hash` is the first 8 bytes of `sha256(project)` in hex, so project names never appear in object keys.

Format detection is by content: a v2 file ends with the Vortex magic `VTXF`; anything else is decoded as v1 (`SegmentFormat::detect`). Keys are also recognised by extension (`SegmentFormat::from_key`), which lets ranged readers pick a path without fetching the object.

## 2. Schema

The logical schema is Arrow (`columnar::span_schema()`); it is written to Vortex with `vortex::arrow` conversion. Rows are sorted by `(project, start_time)`.

| Column | Arrow type | Notes |
|---|---|---|
| `trace_id` | FixedSizeBinary(16) | stored as Binary, see §7 |
| `span_id` | FixedSizeBinary(8) | stored as Binary |
| `parent_span_id` | FixedSizeBinary(8), nullable | stored as Binary |
| `trace_flags` | UInt8 | |
| `trace_state` | Utf8 | |
| `project` | Utf8 | constant per v2 file |
| `service_name` | Utf8, nullable | moved out of resource attribute `service.name` (when a string) |
| `name` | Utf8 | |
| `kind` | UInt8 | OTLP numbering: 1 internal, 2 server, 3 client, 4 producer, 5 consumer |
| `status_code` | UInt8 | OTLP: 0 unset, 1 ok, 2 error |
| `status_message` | Utf8, nullable | error message of `SpanStatus::Error` |
| `start_time_ns`, `end_time_ns` | Timestamp(ns, UTC) | |
| `duration_ns` | Int64 | |
| `gen_ai_request_model`, `gen_ai_response_model` | Utf8, nullable | moved from `gen_ai.request.model` / `gen_ai.response.model` |
| `gen_ai_usage_input_tokens`, `gen_ai_usage_output_tokens` | Int64, nullable | moved from `gen_ai.usage.*_tokens` |
| `error_message` | Utf8, nullable | moved from `error.message` |
| `attributes`, `resource_attributes` | List<Struct{key Utf8, kind UInt8, s Utf8, i Int64, f Float64, b Bool, arr_json Utf8}> | every `AttributeValue` variant; arrays as JSON, non-finite floats round-trip |
| `events`, `links` | Utf8 (JSON), null when empty | rarely filtered on; kept compact |
| `modality` | UInt8 | 0 text, 1 image, 2 audio, 3 video, 4 document, 5 mixed (derived from `lmql.media`) |
| `media` | List<Struct{direction, modality, mime, size_bytes, sha256 FSB(32), blob_key, width, height, duration_ms}> | derived from `lmql.media` |

Dedicated columns are *moved* out of the attribute lists (only when the value has the column's type), never copied, so nothing is stored twice and decoding puts them back. The mapping is lossless: `record_batch_to_spans(spans_to_record_batch(x)) == x`, tested for every attribute variant, events, links, unicode, empty segments and nanosecond timestamps.

### File metadata

A Vortex metadata segment under the key `lmql.segment` holds JSON (`SegmentFileMetadata`): `format_version` (2), `segment_id`, `created_at`, `span_count`, `min/max_timestamp`, `projects`, `checksum` (semantic: trace id, span id, name, project, millisecond timestamps; identical definition in v1 and v2 so manifests stay valid across migration), `content_checksum` (sha256 over a canonical encoding of every field), and column stats (span-name counts, service names, error count, duration range). It can be read without decoding span data (`Segment::read_file_metadata`).

## 3. Reads and pushdown

`SegmentReader::scan(source, projection, filter)` returns a stream of Arrow record batches.

- **v2**: opens the file through `ObjectStorageReadAt` (a `VortexReadAt` over any `ObjectStorage` using `get_range`), so only the tail (footer, at least ~64 KiB) and the needed column chunks are fetched. The projection becomes a Vortex `select`, the `ScanFilter` a Vortex filter expression, which Vortex evaluates against its zone maps and the data.
- **v1**: fetches and decodes the whole object, filters rows, then projects, producing the same batches.

The query engine (`SpanScanOperator`) derives a `ScanPushdown` from the query (`Planner::extract_scan_pushdown`, shown by `EXPLAIN` as `pushdown=[...]`). The pushed filter only ever *narrows to a superset* of the result: the query's own `where` still runs. `crates/lmql-query/tests/pushdown_equivalence.rs` checks 20 queries over v2, v1 and archived segments with pushdown on and off and requires identical rows.

Rules (deliberately conservative):

- only the leading `where` stages before any reshaping stage are used, and joins disable pushdown;
- time bounds: only *lower* bounds on `start_time`/`end_time` are pushed (`ago()`/`now()` are evaluated again later and only move forward);
- `span.status`: only `"ok"` and `"unset"` are pushed (`span.status` renders errors as `"error: <msg>"`, so equality on errors is not a code filter);
- service: only the `span.resource.service.name` form;
- column projection to the core columns (no attributes/events/links/media) only when the query has a `select` or `summarize`, uses only `where/select/limit/sort/summarize/having`, has no CTEs, `let`, joins or set operations, and references only core `span.*` fields (`*` or bare `span` disable it).

The `vortex('path')` source (`from vortex('file.vortex')`, also in SQL mode) reads any Vortex file, including segment files, as a table.

## 4. Why Vortex (and not Lance or Parquet)

The workload: append-only, immutable segment files in object storage; mostly time-bounded filtered scans that touch a few columns; occasional point lookups by trace id; a Rust codebase.

- **Parquet** is the most widely readable columnar format and a sound baseline. Its weak spots for this workload are point lookups, wide footers and codec CPU cost; much of its performance depends on writer tuning (the Lance authors report over 60x better random access than default settings once Parquet is tuned, [arXiv:2504.15247](https://arxiv.org/html/2504.15247v1)). Newer encodings such as ALP reach Parquet readers slowly ([Pepite Data](https://pepitedata.com/data-file-formats-beyond-parquet/)).
- **Lance** targets random access for AI data, drops row groups, and brings versioning and vector indexes ([arXiv:2504.15247](https://arxiv.org/html/2504.15247v1)). Versioned datasets and vector search are not what segments need, and on Vortex's corpus Lance files average about twice the size of Parquet+zstd (a competitor's figure); its file version 2.3 was still marked unstable ([Pepite Data](https://pepitedata.com/data-file-formats-beyond-parquet/)).
- **Vortex** separates the logical schema from physical encodings, picks lightweight encodings per chunk (dictionary, run-end, FoR + FastLanes bit-packing, FSST, ALP, ...), keeps zone maps for pruning, computes on compressed data and hands off to Arrow without copies. It is an Apache-2.0 Linux Foundation project. Its own benchmarks report scans about 7.7x faster, writes about 2.6x faster and random access about 35x faster than Parquet, with files about 3% smaller ([vortex.dev](https://vortex.dev/), [bench.vortex.dev](https://bench.vortex.dev/)). An independent review notes the headline random-access gain shrinks to about 2.1-2.5x on S3, where request latency dominates, and that the file format has been backward compatible since 0.36.0 ([Pepite Data](https://pepitedata.com/data-file-formats-beyond-parquet/)).

Vortex fits best: object-storage ranged reads and filter/projection pushdown come with the format, the Rust API is native, and Arrow interop keeps Parquet export a one-liner. Its risk is API churn in 0.x releases; the dependency is pinned exactly and wrapped in `vortex_io.rs`, `segment.rs` and `segment_reader.rs`. Measurements on our own span data (v1 vs v2 vs Parquet) are in [performance.md](performance.md) §4.7.

## 5. Compatibility and migration

- **Reading**: v1 and v2 segments can coexist in one store and one query; `Segment::deserialize` and `SegmentReader` dispatch on the bytes/key.
- **Writing**: ingest, compaction (which groups by time bucket, project and tier) and migration always write v2.
- **Migration**: `lmql storage migrate [--dry-run]` decodes and verifies each v1 segment, splits it by project, writes v2, re-reads the result and checks the semantic checksum, swaps the manifest entries in one atomic commit (`ManifestManager::commit_edit`), and deletes the v1 object last. A single-project segment keeps its id; split parts get new ids and the trace/partition indexes are updated. Archived v1 segments stay archived.
- **Verification**: `lmql storage verify [--segment <path|key|id>]` checks both formats (structure, both checksums, and consistency with the manifest entry).
- **Manifest**: format v2 adds a tier per segment and nanosecond bounds. v1 manifests are still read (every segment hot, max bound widened by 999,999 ns) and are rewritten as v2 on the next commit.
- **Out of scope**: WAL records, manifests and sled index entries stay rkyv.

## 6. Dependencies and MSRV

- `vortex = "=0.96.0"` (features `files`, `tokio`, `zstd`, `object_store`; default features off). Pinned exactly because the 0.x API changes frequently.
- `arrow`/`parquet` 53 -> 60.1 and `object_store` 0.11 -> 0.14, to match vortex 0.96 (`object_store` 0.14 moved most methods to `ObjectStoreExt`).
- MSRV 1.75 -> **1.95** (vortex 0.96 declares `rust-version = "1.95"`). Built and tested with rustc 1.97.
- `zstd-safe` updated in `Cargo.lock` (7.2.1 did not build against the `zstd-sys` that vortex pulls in).

## 7. Media and retention

Media conventions (`media.rs`): a span declares media with the string attribute `lmql.media`, a JSON array of `{direction, modality?, mime, size_bytes?, sha256?, blob_key?, width?, height?, duration_ms?, data_base64?}`. Ingest (local and distributed pipelines) moves inline `data_base64` payloads above 64 KiB (configurable) into the blob store (`blobs.rs`: `put_blob` is content addressed and idempotent per project; `get_blob` verifies the hash and falls back to the archive location) and rewrites the entry with `blob_key`, `sha256` and `size_bytes`. Segments never contain media bytes above the threshold.

Retention (`retention.rs`): `RetentionPolicy {hot_days, archive_days, delete_after_days}` with a default and per-project overrides (`lmql storage retention apply [--dry-run] [--policy file.json] [--hot-days N] ...`). Expired hot segments are copied to `archive/<key>` (optionally with a storage class such as `GLACIER_IR`), marked `tier = archive` in one manifest commit, then the hot copy is deleted. Expired segments are deleted. Blobs referenced by those segments follow: deleted when no remaining segment of the project references them, archived when only archived segments do. Scans skip archived segments unless the execution context sets `include_archive`. `lmql storage delete-project <p> [--dry-run]` removes the project's segments in both tiers, manifest entries, everything under its segment and blob prefixes, and its trace/partition/duration/text index entries; legacy segments shared with other projects are rewritten without it.

## 8. Known gaps

- **FixedSizeBinary**: Vortex 0.96 has no FixedSizeBinary Arrow import, so id columns (and `media.sha256`) are stored as Binary and cast back on read. Correct, but a few bytes of offsets per value are spent and pushdown on ids is not implemented.
- **Pushdown coverage**: only lower time bounds; `status` only for ok/unset; service only via `span.resource.service.name`; no pushdown of attribute predicates (`span.attributes.*`) or of `trace_id` equality.
- **Checksums**: Vortex has no data checksums. v2 adds the content checksum, which is verified on full decode (`Segment::deserialize`, `verify`, `migrate`), not on projected/filtered scans. Some corrupt inputs make Vortex decoders panic; full decodes catch the panic and report corruption, but streaming (projected/filtered) scans are not wrapped in that guard.
- **Manifest sizes** are not trusted as the object size for ranged reads (an entry's `size_bytes` is not guaranteed to equal the stored object's length for every writer), so opening a v2 object costs one extra `HEAD`/size request.
- **Blob lifecycle**: retention only considers blobs referenced by the segments it archives or deletes; blobs never referenced by any segment (e.g. from spans rejected after offload) are removed only by `delete-project`.
- **Index maintenance** for lifecycle commands runs in the CLI against the sled indexes under `{data_dir}/indexes`, so the server must be stopped. The text index is not rebuilt for split segments.
- **File tables**: `where` on rows from `parquet(...)`/`vortex(...)`/`csv(...)` sources returns no rows (pre-existing limitation of file-table field resolution, unchanged here).
- **Compaction and existing indexes**: compaction still does not update the trace/partition indexes for merged segment ids (pre-existing behaviour).
