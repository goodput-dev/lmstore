# Segment format v2 (Vortex)

Status: implemented. All writers (ingest, compaction, migration) produce v2. Format v1 is read-only.

Code: `crates/lmql-storage/src/{columnar,segment,segment_reader,predicate,integrity,vortex_io,segment_v1,blobs,retention,lifecycle,lease,manifest}.rs`; scheduled maintenance in `crates/lmql-index/src/maintenance.rs` and `crates/lmql-server/src/maintenance.rs`.

## 1. Summary

| | v1 (legacy) | v2 |
|---|---|---|
| Encoding | one rkyv blob per segment | [Vortex](https://vortex.dev/) file, one row per span |
| Extension / key | `segments/YYYY/MM/DD/{id}.seg` | `segments/{project_hash}/YYYY/MM/DD/{id}.vortex` |
| Projects per segment | any | exactly one (`_mixed/` only for legacy data) |
| Timestamps | milliseconds | nanoseconds |
| Reads | whole object, full decode | file tail + byte ranges of the projected columns/chunks |
| Pushdown | none | projection + filters (time, duration, project, name, service, status, kind, GenAI models, token counts, trace id, any span attribute, `contains`/`starts_with`/`ends_with`/regex, `or`; modality in the reader API), segment pruning from manifest stats, trace index |
| Integrity | semantic checksum | semantic checksum + content checksum over every field (full decodes) + CRC32 per written byte range, verified on every read including projected/filtered scans |
| Media | n/a | references only; bytes in `blobs/{project_hash}/{sha256}` |

`project_hash` is the first 8 bytes of `sha256(project)` in hex, so project names never appear in object keys.

Format detection is by content: a v2 file ends with the Vortex magic `VTXF`; anything else is decoded as v1 (`SegmentFormat::detect`). Keys are also recognised by extension (`SegmentFormat::from_key`), which lets ranged readers pick a path without fetching the object.

## 2. Schema

The logical schema is Arrow (`columnar::span_schema()`); it is written to Vortex with `vortex::arrow` conversion. Rows are sorted by `(project, start_time)`. The payload columns (`attributes`, `resource_attributes`, `events`, `links`, `media`) are written with the BtrBlocks compressor's *compact* profile (zstd for strings, denser numeric encodings), the other columns with the default profile (`segment::SEGMENT_COMPRESSION`); this makes files about a third smaller without slowing core-column scans ([performance.md](performance.md) §4.7). Files written with other profiles read the same way.

| Column | Arrow type | Notes |
|---|---|---|
| `trace_id_hi`, `trace_id_lo` | UInt64 | big-endian halves of the 16-byte trace id: `hi` = bytes 0..8, `lo` = bytes 8..16 |
| `span_id` | UInt64 | the 8-byte span id read big-endian |
| `parent_span_id` | UInt64, nullable | null for root spans |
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

Id columns are stored as integers (`columnar::{trace_id_to_u64s, span_id_to_u64}` and back), which is lossless for every 16/8-byte id (all-zero and all-0xff ids included) and lets Vortex bit-pack them and evaluate equality and `IN` filters on them. The Arrow schema seen by readers of the storage batch (`columnar::storage_schema()`) has these integer columns; `from_storage_batch` turns them back into the logical `FixedSizeBinary` ids, and the `vortex(...)`/file-table sources present them as hex strings.

**Id layout and older files.** Files written before integer ids store `trace_id` (Binary, 16 bytes), `span_id` and `parent_span_id` (Binary, 8 bytes). The layout is detected from the file's schema (`IdLayout::detect`: a `trace_id` column means `LegacyBinary`, otherwise `Integer`), so no metadata read is needed to decide. The file metadata also records it: `format_minor` is `1` for integer ids and absent (read as `0`) in older files. Both layouts decode to the same spans and checksums; the reader projects and filters each file in its own layout. Legacy files are rewritten with integer ids when compaction merges them; `migrate` only converts v1.

Dedicated columns are *moved* out of the attribute lists (only when the value has the column's type), never copied, so nothing is stored twice and decoding puts them back. The mapping is lossless: `record_batch_to_spans(spans_to_record_batch(x)) == x`, tested for every attribute variant, events, links, unicode, empty segments and nanosecond timestamps.

### Range checksums

Vortex stores no data checksums, so the writer adds them (`integrity.rs`). The output sink (`ChecksummingWrite`) records a CRC32 for every buffer the Vortex writer emits, i.e. for each data segment of each column chunk, and the table is stored in the file as the metadata segment `lmql.checksums` (Vortex deferred metadata, written after the data): magic `LCK1`, entry count, then `(offset u64, len u32, crc32 u32)` per range, little endian. The footer, layout tree and metadata segments themselves are outside the table; Vortex validates their structure (flatbuffers) when opening, and a corrupt table fails to decode.

Every read verifies the bytes it uses:
- full decodes (`Segment::deserialize`, `verify`, `migrate`, in-memory scans) check the whole file against the table;
- ranged scans (`ObjectStorageReadAt` with a `RangeVerifier`) widen each request to whole checksummed ranges and check each one before Vortex sees it. Reads made while opening the file, before the table is known, are recorded and checked once it is installed (ranges only partly read then are fetched whole and checked).

A mismatch is reported as `SegmentCorrupted` naming the segment, the same as a failed full decode. Files written before range checksums have no table; they still get the structural checks and the content checksum on full decode. Widening costs little: ranges are the writer's own buffers, which are the units Vortex reads anyway.

### File metadata

A Vortex metadata segment under the key `lmql.segment` holds JSON (`SegmentFileMetadata`): `format_version` (2), `format_minor` (1 = integer ids), `segment_id`, `created_at`, `span_count`, `min/max_timestamp`, `projects`, `checksum` (semantic: trace id, span id, name, project, millisecond timestamps; identical definition in v1 and v2 so manifests stay valid across migration), `content_checksum` (sha256 over a canonical encoding of every field), and column stats (span-name counts, service names, error count, duration range). It can be read without decoding span data (`Segment::read_file_metadata`).

## 3. Reads and pushdown

`SegmentReader::scan(source, projection, filter)` returns a stream of Arrow record batches.

- **v2**: opens the file through `ObjectStorageReadAt` (a `VortexReadAt` over any `ObjectStorage` using `get_range`), so only the tail (footer, at least ~64 KiB) and the needed column chunks are fetched. The projection becomes a Vortex `select`, the `ScanFilter` a Vortex filter expression (built for the file's id layout), which Vortex evaluates against its zone maps and the data. `SegmentSource::for_entry` uses the manifest's `size_bytes` as the object size, so no `HEAD` is sent; if the open fails with that size (a writer that recorded a different length) it retries once with the size from storage, and it checks the file's row count against the manifest's span count.
- **v1**: fetches and decodes the whole object, filters rows, then projects, producing the same batches.
- **Decoder panics**: some corrupt inputs make Vortex decoders panic. Opening and every batch of a streaming scan run inside `catch_unwind`; a panic becomes a corruption error naming the segment, so a bad file fails one query instead of a worker thread.

### Pushed predicates

The query engine (`SpanScanOperator`) derives a `ScanPushdown` from the leading `where` stages (`Planner::extract_scan_pushdown`) and shows it in `EXPLAIN` as `pushdown=[...]`, e.g. `pushdown=[start_time>=2026-12-01T00:00:00Z, start_time<=2026-12-02T00:00:00Z, service in (checkout), status_code in (2), columns=core]`. The pushed filter only narrows to a *superset* of the result: the query's own `where` still runs, so a predicate that cannot be pushed exactly is pushed in a weaker form or not at all.

| Predicate | Pushed as |
|---|---|
| `span.start_time`, `span.end_time` with `>`, `>=`, `<`, `<=`, `==`, `between` (timestamps, `ago()`, `now()`) | inclusive nanosecond range; strict bounds become `±1 ns` |
| `span.duration` with the same operators (durations or integers) | `duration_ns` range |
| `span.status` `==`/`!=`/`in`/`not in` with `"ok"`, `"unset"`, `"error"`; `starts_with(span.status, "error")` | set of status codes (`!=` becomes the complement; an error with a message renders as `"error: <msg>"`, so equality with a specific error text pushes only `error`) |
| service: `span.service`, `span.service_name`, `span.resource.service.name`, `span.resource.service_name`, `span.resource.attributes["service.name"]` with `==`/`in` | `service_name` set |
| `span.name`, `span.attributes["gen_ai.request.model"]`/`["gen_ai.response.model"]` (and the dotted/`gen_ai_*` spellings) with `==`/`in` | string sets |
| token counts `gen_ai.usage.input_tokens`/`output_tokens` with comparisons or `between` | range, passing rows where the column is null (the value may then be a non-integer attribute the `where` still sees) |
| `span.trace_id == "<32 hex>"` / `in (...)` | `(trace_id_hi, trace_id_lo)` pairs; invalid hex pushes nothing |
| `span.kind` `==`/`!=`/`in`/`not in`/`not (==)` | set of OTLP kind numbers (`kind` column) |
| `contains`, `starts_with`, `ends_with` on `name`, `project`, the service spellings and the GenAI model attributes | Vortex `LIKE` on the column (`%`, `_` and `\` escaped) |
| `matches` / `regex_match` on the same fields | `LIKE` translated from the regex (`predicate::regex_to_like`): literals, escaped punctuation, `.`, `.*`, `.+`, `^`, `$` exactly; the pattern is cut at the first other construct with a trailing `%` (a superset); alternation, flags or a pattern with no literal push nothing to Vortex. An invalid regex matches nothing |
| any other `span.attributes.<key>` with `==` (string, integer, float, bool literal), `in (...)`, or the string functions/regex above | `list_contains(list_transform(attributes, a -> a.key == k AND <value test on a.s / a.i / a.f / a.b>), true)` on the attribute list; integer and float literals test both `i` and `f` within the engine's float-equality tolerance; keys with a dedicated column (e.g. `error.message`) also test the column |
| `or` (any nesting with `and`) | a group of alternatives, each pushed on its own; pushed only if every alternative pushes some row predicate (otherwise the `or` keeps every row) |
| `and` | intersection |

Upper time bounds such as `start_time < now()` are exact because a query evaluates `now()` once: the planner pins it (`LogicalPlan.now`) and execution reuses it.

### Segment pruning

Before opening any file the scan drops segments that cannot match:

1. **Manifest stats.** Manifest format v3 stores per-entry stats (`EntryStats`): start-time max, end-time min, duration range, status codes and span kinds present (bit masks), up to 64 distinct services, names and request/response models, and up to 64 distinct attribute keys (a full set is dropped when it would exceed 64, meaning "unknown"). `ScanFilter::may_match_entry` checks them together with the segment's time bounds and project: string patterns and regexes are evaluated against the distinct values (and the entry's projects), attribute predicates need their key in the segment, and an `or` group keeps the segment if any alternative may match. Entries written before a stat existed lack it and are not pruned by it.
2. **Trace index.** For trace-id predicates the scan asks the trace index for the segments holding those traces. The index records which segments it covers (`indexed_segments`); segments it does not cover (written before indexing, or by a writer without an index hook) are always kept, so a partial index never hides rows. A backfill (`lmql_index::backfill_trace_index`: each maintenance cycle indexes up to `trace_backfill_batch` uncovered hot segments; `lmql storage backfill-trace-index [--max-segments N] [--dry-run]` on demand) reads uncovered segments' trace ids through a projected scan and marks them covered.

`EXPLAIN ANALYZE` reports both (`segments pruned: N by stats, M by trace index`).

### Equivalence tests

`crates/lmql-query/tests/pushdown_equivalence.rs` runs 20 general queries, 65 queries aimed at each pushed predicate (time bounds of every kind, status and kind including negation, every service spelling, names, models, token ranges, trace ids, `or` groups including nested and mixed ones, `contains`/`starts_with`/`ends_with`/regex on columns and attributes, attribute equality for string, integer, float and bool values and `in`) and 9 queries that return no rows, over a store with v2 integer-id, v2 legacy-binary-id, v1 and archived segments, with pushdown on and off, and requires identical rows. Further tests there check that stats and the trace index actually prune segments (including kind, string-pattern, attribute and `or` predicates), that `EXPLAIN` shows the pushed predicates, that an `or` with an unpushable alternative is not pushed, and that trace lookups stay correct after compaction and migration. In `lmql-storage`, `segment_reader` tests compare the Vortex scan with `ScanFilter::matches` for every predicate (exactly, or as a superset for regexes without an exact `LIKE` form).

### Projection

Column projection to the core columns (no attributes/events/links/media) is used only when the query has a `select` or `summarize`, uses only `where/select/limit/sort/summarize/having`, has no CTEs, `let`, joins or set operations, and references only core `span.*` fields (`*` or bare `span` disable it). Only the leading `where` stages before any reshaping stage are pushed, and joins disable pushdown.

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
- **Manifest**: format v2 adds a tier per segment and nanosecond bounds; format v3 adds per-entry stats (§3). v1 and v2 manifests are still read (v1: every segment hot, max bound widened by 999,999 ns; v1/v2: no stats) and are rewritten as v3 on the next commit.
- **Concurrent writers**: manifest commits are optimistic. A new manifest version is created with a conditional put (`ObjectStorage::put_if_absent`: S3 `If-None-Match`, an atomic hard link on the local filesystem); the loser of a race reloads the latest manifest and reapplies its edit (`commit_edit` takes a closure), and an edit whose inputs are gone (e.g. two compactors merging the same segments) fails with a conflict instead of resurrecting them. `CURRENT` is only a hint; readers probe forward from it.
- **Maintenance schedule and leases**: the server runs compaction (with its index hook), index-journal recovery, retention (when a policy file is configured), blob GC and trace-index backfill on a schedule (`[maintenance]` in the config: `enabled`, `interval` (default 5m), `lease_ttl`, `lease_wait`, `retention_policy`, `blob_gc`, `blob_gc_grace_hours`, `trace_backfill_batch`). Each cycle and each on-demand operation holds the `maintenance` lease (`lease.rs`): numbered lease objects under `_leases/maintenance/` created with `put_if_absent`, renewed every third of the TTL, with a clock-skew allowance, so only one process in a deployment runs maintenance at a time. `lmql storage <verify|migrate|retention apply|delete-project|gc-blobs|repair-indexes|backfill-trace-index|compact>` sends the operation to the server's admin API (`POST /admin/storage/maintenance`, same authentication as the rest of the API) when one is reachable (`--server`, `LMQL_SERVER`), and opens the stores directly only when no server holds the index lock (`--offline` forces this; a mutating command fails with a clear error while another process holds the lock).
- **Indexes and lifecycle commits**: compaction, migration, retention and project deletion change the manifest through an index journal (`lifecycle::JournaledCommit`). Before the manifest commit a journal object `_journal/index/{id}.json` lists the segments being added and removed, and the trace, partition, duration and text indexes are updated for the added segments; after the commit the removed segments are dropped from the indexes, the indexes are flushed and the journal is deleted. The indexes therefore always cover at least the manifest (a stale index entry costs one extra segment open, a missing one would hide rows). After a crash, `recover_index_journal` compares each leftover journal with the manifest: if the commit happened it finishes the index cleanup, otherwise it removes the index entries of the segments that were never committed. The storage compactor runs recovery at the start of each run (journals younger than 15 minutes are left to a possibly running writer); `lmql storage repair-indexes` runs it on demand.
- **Out of scope**: WAL records, manifests and sled index entries stay rkyv.

## 6. Dependencies and MSRV

- `vortex = "=0.96.0"` (features `files`, `tokio`, `zstd`, `object_store`; default features off). Pinned exactly because the 0.x API changes frequently.
- `arrow`/`parquet` 53 -> 60.1 and `object_store` 0.11 -> 0.14, to match vortex 0.96 (`object_store` 0.14 moved most methods to `ObjectStoreExt`).
- MSRV 1.75 -> **1.95** (vortex 0.96 declares `rust-version = "1.95"`). Built and tested with rustc 1.97.
- `zstd-safe` updated in `Cargo.lock` (7.2.1 did not build against the `zstd-sys` that vortex pulls in).

## 7. Media and retention

Media conventions (`media.rs`): a span declares media with the string attribute `lmql.media`, a JSON array of `{direction, modality?, mime, size_bytes?, sha256?, blob_key?, width?, height?, duration_ms?, data_base64?}`. Ingest (local and distributed pipelines) moves inline `data_base64` payloads above 64 KiB (configurable) into the blob store (`blobs.rs`: `put_blob` is content addressed and idempotent per project; `get_blob` verifies the hash and falls back to the archive location) and rewrites the entry with `blob_key`, `sha256` and `size_bytes`. Segments never contain media bytes above the threshold.

Retention (`retention.rs`): `RetentionPolicy {hot_days, archive_days, delete_after_days}` with a default and per-project overrides (`lmql storage retention apply [--dry-run] [--policy file.json] [--hot-days N] ...`). Expired hot segments are copied to `archive/<key>` (optionally with a storage class such as `GLACIER_IR`), marked `tier = archive` in one manifest commit, then the hot copy is deleted. Expired segments are deleted. Retention commits go through the index journal (§5), so index entries of deleted segments are removed. Blobs referenced by those segments follow: deleted when no remaining segment of the project references them, archived when only archived segments do. Scans skip archived segments unless the execution context sets `include_archive`. `lmql storage delete-project <p> [--dry-run]` removes the project's segments in both tiers, manifest entries, everything under its segment and blob prefixes, and its trace/partition/duration/text index entries; legacy segments shared with other projects are rewritten without it.

**Pins for unflushed spans.** Before ingest uploads a blob, it writes a pin `_pins/{blob_key}/{trace_id}{span_id}`; the flusher deletes the span's pins after the segment holding it is committed to the manifest (and ingest deletes them if the WAL append fails). GC never deletes a pinned blob, however old it is, so a span held in a WAL across restarts or on another replica keeps its blob. GC lists pins before reloading the manifest and marking, and deletes each candidate through `delete_blob_unless_pinned`: it re-checks the pin and age, copies the blob to `_gc/trash/`, deletes it, checks the pin again and restores the blob if a pin appeared in between. Trash is purged after the grace period.

**Blob garbage collection** (`retention::gc_blobs`, `lmql storage gc-blobs [--dry-run] [--grace-hours N] [--project P] [--json]`, and at the end of every `retention apply`): a per-project mark-and-sweep. Mark collects the blob keys referenced by every live segment of the project, hot and archived (manifest stats record whether a segment has media references, so segments without any are not opened). Sweep deletes every object under the project's hot and archived blob prefixes that is not referenced and was last modified more than the grace period ago (default 24 h, `--blob-gc-grace-hours` on `retention apply`, `blob_gc_grace_hours` in the policy file). Blob directories of projects with no live segment are swept too. The grace period protects blobs uploaded for spans that are still in the WAL or a flush buffer; because blobs are content addressed, a later upload of the same bytes may find the blob already present, so `put_blob` rewrites an existing blob whose copy is older than one hour (`BLOB_REFRESH_AGE`), which keeps any blob a pending span refers to younger than the grace period (the grace must be at least that age). Objects whose age the backend cannot report are never deleted (local filesystem: mtime; S3: `Last-Modified`; in-memory: tracked). Every deletion appears in the report as a `DeleteBlob` audit entry.

## 8. Known gaps

- **FixedSizeBinary**: Vortex 0.96 has no FixedSizeBinary Arrow import. Ids are integers (§2); `media.sha256` is still stored as Binary and cast back on read.
- **Legacy-binary id files**: files written before integer ids get every pushed predicate (trace ids as a Binary equality), but their id columns keep the larger Binary encoding until compaction merges them.
- **Pushdown coverage**: negations other than `!=`/`not in` on status and kind, `!=` and range comparisons on arbitrary attributes, case-insensitive matching, and string functions on fields without a column (e.g. `status_message`) are not pushed; the query's `where` handles them. Regexes with alternation, classes or flags push only segment pruning (exact, from the distinct-value stats) and no Vortex filter. Attribute predicates are evaluated by Vortex on the attribute list column (no zone-map pruning inside a file) and prune whole segments only by key presence; no per-segment promotion of frequently queried keys to dedicated columns was needed for correctness and was not built. Manifest stats are capped at 64 distinct values per field.
- **Range checksums**: files written before this change carry no checksum table and are checked only structurally on projected scans. The footer and metadata segments are not covered by the table.
- **Index maintenance**: the server holds the sled indexes, so the CLI routes maintenance through its admin API; with no server running it opens them directly. When `--data-dir` names a different directory than the reachable server serves, the CLI opens that directory directly (and fails if another process holds its lock).
- **Blob GC** still relies on object modification times for blobs without pins (a backend that cannot report them is never collected). Pins are written by the ingest pipelines in this repository; another writer that uploads blobs without pins is protected only by the grace period.
- **File tables**: `where` on rows from `parquet(...)`/`vortex(...)`/`csv(...)` sources returns no rows (pre-existing limitation of file-table field resolution, unchanged here).
