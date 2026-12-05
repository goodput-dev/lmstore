//! Streaming, projected and filtered segment scans.
//!
//! [`SegmentReader::scan`] returns a stream of Arrow `RecordBatch`es in the
//! logical span schema ([`crate::columnar::span_schema`]) restricted to the
//! requested columns.
//!
//! - **v2 (Vortex)**: the projection and the [`ScanFilter`] are pushed into the
//!   Vortex scan. Vortex prunes chunks with its zone maps and evaluates the
//!   predicate on the encoded data; only the needed column chunks are fetched
//!   (ranged reads through [`ObjectStorageReadAt`]). Both id layouts
//!   ([`IdLayout`]) are read; the filter is translated for the file's layout.
//! - **v1 (legacy rkyv)**: the whole object is read and decoded, then the same
//!   filter and projection are applied in memory. Results are identical.
//!
//! Before a file is opened, [`ScanFilter::may_match_entry`] prunes whole
//! segments using the manifest entry (time bounds, projects and the
//! [`EntryStats`] sets).

use crate::backend::ObjectStorage;
use crate::columnar::{self, col, IdLayout};
use crate::integrity::{ChecksumTable, RangeVerifier, CHECKSUMS_METADATA_KEY};
use crate::manifest::{EntryStats, SegmentEntry};
pub use crate::predicate::{AttrMatch, AttrPredicate, StringField, StringMatch, StringPattern};
use crate::segment::{catch_decode_panic, Segment, SegmentFormat};
use crate::vortex_io::{self, ObjectStorageReadAt};
use arrow::record_batch::RecordBatch;
use bytes::Bytes;
use futures::stream::{self, BoxStream};
use futures::{FutureExt, StreamExt, TryStreamExt};
use lmql_core::{AttributeValue, Error, Result, Span, SpanStatus, TraceId};
use std::sync::Arc;
use vortex::expr::{
    and, and_collect, col as vcol, eq, gt_eq, is_null, lit, lt_eq, or, or_collect, root, select,
    Expression,
};
use vortex::scalar::Scalar;

/// Inclusive `i64` bounds; either side may be open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct I64Range {
    pub min: Option<i64>,
    pub max: Option<i64>,
}

impl I64Range {
    pub fn is_unbounded(&self) -> bool {
        self.min.is_none() && self.max.is_none()
    }

    pub fn contains(&self, v: i64) -> bool {
        self.min.is_none_or(|m| v >= m) && self.max.is_none_or(|m| v <= m)
    }

    /// Whether `[lo, hi]` may hold a value in range.
    pub fn overlaps(&self, lo: i64, hi: i64) -> bool {
        self.min.is_none_or(|m| hi >= m) && self.max.is_none_or(|m| lo <= m)
    }

    /// Tighten the lower bound (`v` inclusive).
    pub fn at_least(&mut self, v: i64) {
        self.min = Some(self.min.map_or(v, |m| m.max(v)));
    }

    /// Tighten the upper bound (`v` inclusive).
    pub fn at_most(&mut self, v: i64) {
        self.max = Some(self.max.map_or(v, |m| m.min(v)));
    }

    /// Whether no value can satisfy the range.
    pub fn is_empty(&self) -> bool {
        matches!((self.min, self.max), (Some(a), Some(b)) if a > b)
    }
}

/// Intersect an optional `IN` set with another (`None` = unconstrained).
pub fn intersect_set<T: PartialEq + Clone>(current: &mut Option<Vec<T>>, values: &[T]) {
    *current = Some(match current.take() {
        None => {
            let mut out: Vec<T> = Vec::with_capacity(values.len());
            for v in values {
                if !out.contains(v) {
                    out.push(v.clone());
                }
            }
            out
        }
        Some(existing) => existing
            .into_iter()
            .filter(|v| values.contains(v))
            .collect(),
    });
}

/// Row filter pushed into segment scans.
///
/// Every condition is optional; set conditions are AND-ed. Time and duration
/// bounds are inclusive nanoseconds. `Some(vec![])` for a set means no row can
/// match. Token ranges apply to the dedicated integer token columns and let
/// rows without an integer token value through (the attribute may hold
/// another type that the query evaluates itself).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScanFilter {
    pub start_time: I64Range,
    pub end_time: I64Range,
    /// `end_time - start_time` in nanoseconds (the `duration_ns` column).
    pub duration: I64Range,
    pub project: Option<String>,
    /// `service.name` IN.
    pub service_names: Option<Vec<String>>,
    /// OTLP status code IN (0 unset, 1 ok, 2 error).
    pub status_codes: Option<Vec<u8>>,
    /// Span name IN.
    pub names: Option<Vec<String>>,
    /// `gen_ai.request.model` (string) IN.
    pub request_models: Option<Vec<String>>,
    /// `gen_ai.response.model` (string) IN.
    pub response_models: Option<Vec<String>>,
    /// `gen_ai.usage.input_tokens` (integer) range.
    pub input_tokens: I64Range,
    /// `gen_ai.usage.output_tokens` (integer) range.
    pub output_tokens: I64Range,
    /// Trace id IN.
    pub trace_ids: Option<Vec<TraceId>>,
    /// [`crate::media::Modality`] as `u8`.
    pub modality: Option<u8>,
    /// OTLP span kind IN (1 internal, 2 server, 3 client, 4 producer,
    /// 5 consumer).
    pub kinds: Option<Vec<u8>>,
    /// String predicates (`contains`, `starts_with`, `ends_with`, regex) on
    /// columns, AND-ed.
    pub string_matches: Vec<StringMatch>,
    /// Predicates on `span.attributes.<key>`, AND-ed.
    pub attributes: Vec<AttrMatch>,
    /// Disjunctions: each group holds alternatives, one of which must match
    /// (groups are AND-ed with each other and the fields above).
    pub any_of: Vec<Vec<ScanFilter>>,
}

const REQUEST_MODEL_KEY: &str = "gen_ai.request.model";
const RESPONSE_MODEL_KEY: &str = "gen_ai.response.model";
const INPUT_TOKENS_KEY: &str = "gen_ai.usage.input_tokens";
const OUTPUT_TOKENS_KEY: &str = "gen_ai.usage.output_tokens";

fn in_set<T: PartialEq>(set: &Option<Vec<T>>, v: Option<&T>) -> bool {
    match set {
        None => true,
        Some(values) => v.is_some_and(|v| values.contains(v)),
    }
}

fn attr_str<'a>(span: &'a Span, key: &str) -> Option<&'a String> {
    match span.attributes.get(key) {
        Some(AttributeValue::String(s)) => Some(s),
        _ => None,
    }
}

fn attr_int(span: &Span, key: &str) -> Option<i64> {
    match span.attributes.get(key) {
        Some(AttributeValue::Int(v)) => Some(*v),
        _ => None,
    }
}

impl ScanFilter {
    /// A filter that keeps every row.
    pub fn all() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Restrict to one project.
    pub fn with_project(mut self, project: impl Into<String>) -> Self {
        self.project = Some(project.into());
        self
    }

    /// Whether the filter provably matches no row at all.
    pub fn is_unsatisfiable(&self) -> bool {
        let empty = |s: Option<usize>| s == Some(0);
        self.start_time.is_empty()
            || self.end_time.is_empty()
            || self.duration.is_empty()
            || self.input_tokens.is_empty()
            || self.output_tokens.is_empty()
            || empty(self.service_names.as_ref().map(Vec::len))
            || empty(self.status_codes.as_ref().map(Vec::len))
            || empty(self.names.as_ref().map(Vec::len))
            || empty(self.request_models.as_ref().map(Vec::len))
            || empty(self.response_models.as_ref().map(Vec::len))
            || empty(self.trace_ids.as_ref().map(Vec::len))
            || empty(self.kinds.as_ref().map(Vec::len))
            || self
                .string_matches
                .iter()
                .any(|m| m.pattern.never_matches())
            || self
                .attributes
                .iter()
                .any(|a| matches!(&a.predicate, AttrPredicate::Pattern(p) if p.never_matches()))
            || self
                .any_of
                .iter()
                .any(|group| group.iter().all(ScanFilter::is_unsatisfiable))
    }

    /// Evaluate the filter on a decoded span (reference semantics; the Vortex
    /// expression returns exactly these rows).
    pub fn matches(&self, span: &Span) -> bool {
        let start = span.start_time.timestamp_nanos_opt().unwrap_or(i64::MIN);
        let end = span.end_time.timestamp_nanos_opt().unwrap_or(i64::MAX);
        if !self.start_time.contains(start)
            || !self.end_time.contains(end)
            || !self.duration.contains(end.saturating_sub(start))
        {
            return false;
        }
        if self.project.as_ref().is_some_and(|p| &span.project != p) {
            return false;
        }
        let service = match span.resource.attributes.get(columnar::SERVICE_NAME_KEY) {
            Some(AttributeValue::String(s)) => Some(s),
            _ => None,
        };
        if !in_set(&self.service_names, service)
            || !in_set(
                &self.status_codes,
                Some(&columnar::status_code(&span.status)),
            )
            || !in_set(&self.names, Some(&span.name))
            || !in_set(&self.request_models, attr_str(span, REQUEST_MODEL_KEY))
            || !in_set(&self.response_models, attr_str(span, RESPONSE_MODEL_KEY))
            || !in_set(&self.trace_ids, Some(&span.context.trace_id))
        {
            return false;
        }
        if attr_int(span, INPUT_TOKENS_KEY).is_some_and(|v| !self.input_tokens.contains(v))
            || attr_int(span, OUTPUT_TOKENS_KEY).is_some_and(|v| !self.output_tokens.contains(v))
        {
            return false;
        }
        if let Some(m) = self.modality {
            let media = crate::media::span_media(span);
            if crate::media::modality_of(&media).as_u8() != m {
                return false;
            }
        }
        if !in_set(&self.kinds, Some(&columnar::kind_to_u8(span.kind))) {
            return false;
        }
        self.string_matches.iter().all(|m| m.matches(span))
            && self.attributes.iter().all(|a| a.matches(span))
            && self
                .any_of
                .iter()
                .all(|group| group.iter().any(|alt| alt.matches(span)))
    }

    /// Whether a segment's time bounds can contain matching rows.
    ///
    /// `min_start` is the smallest start time and `max_end` the largest end
    /// time in the segment.
    pub fn may_overlap(&self, min_start: i64, max_end: i64) -> bool {
        self.start_time.max.is_none_or(|t| min_start <= t)
            && self.end_time.min.is_none_or(|t| max_end >= t)
    }

    /// Segment-level pruning from a manifest entry: `false` means no row of
    /// the segment can match, so the file need not be opened.
    pub fn may_match_entry(&self, entry: &SegmentEntry) -> bool {
        if self.is_unsatisfiable() {
            return false;
        }
        if let Some(p) = &self.project {
            if !entry.projects.iter().any(|e| e == p) {
                return false;
            }
        }
        let ns = |t: &chrono::DateTime<chrono::Utc>| t.timestamp_nanos_opt();
        if let (Some(min_start), Some(max_end)) =
            (ns(&entry.min_timestamp), ns(&entry.max_timestamp))
        {
            if !self.may_overlap(min_start, max_end) {
                return false;
            }
        }
        if self
            .string_matches
            .iter()
            .any(|m| m.field == StringField::Project && !m.may_match_values(&entry.projects))
        {
            return false;
        }
        if let Some(stats) = &entry.stats {
            if !self.may_match_stats(stats) {
                return false;
            }
        }
        self.any_of
            .iter()
            .all(|group| group.iter().any(|alt| alt.may_match_entry(entry)))
    }

    fn may_match_stats(&self, stats: &EntryStats) -> bool {
        fn disjoint(filter: &Option<Vec<String>>, present: &Option<Vec<String>>) -> bool {
            match (filter, present) {
                (Some(want), Some(have)) => !want.iter().any(|w| have.contains(w)),
                _ => false,
            }
        }
        if stats
            .start_time_max_ns
            .is_some_and(|t| self.start_time.min.is_some_and(|m| t < m))
            || stats
                .end_time_min_ns
                .is_some_and(|t| self.end_time.max.is_some_and(|m| t > m))
        {
            return false;
        }
        if let (Some(lo), Some(hi)) = (stats.duration_min_ns, stats.duration_max_ns) {
            if !self.duration.overlaps(lo, hi) {
                return false;
            }
        }
        if let (Some(codes), Some(mask)) = (&self.status_codes, stats.status_mask) {
            if !codes.iter().any(|c| *c < 8 && mask & (1 << c) != 0) {
                return false;
            }
        }
        if let (Some(kinds), Some(mask)) = (&self.kinds, stats.kind_mask) {
            if !kinds.iter().any(|k| *k < 8 && mask & (1 << k) != 0) {
                return false;
            }
        }
        for m in &self.string_matches {
            let values = match m.field {
                StringField::Name => &stats.names,
                StringField::Service => &stats.services,
                StringField::RequestModel => &stats.request_models,
                StringField::ResponseModel => &stats.response_models,
                StringField::Project => continue,
            };
            if values.as_ref().is_some_and(|v| !m.may_match_values(v)) {
                return false;
            }
        }
        if let Some(keys) = &stats.attribute_keys {
            if self.attributes.iter().any(|a| !keys.contains(&a.key)) {
                return false;
            }
        }
        !(disjoint(&self.service_names, &stats.services)
            || disjoint(&self.names, &stats.names)
            || disjoint(&self.request_models, &stats.request_models)
            || disjoint(&self.response_models, &stats.response_models))
    }

    /// The equivalent Vortex filter expression for a file with `layout`
    /// (None when the filter is empty).
    pub fn to_vortex_expr(&self, layout: IdLayout) -> Option<Expression> {
        let ts = |ns: i64| {
            lit(Scalar::extension::<vortex::extension::datetime::Timestamp>(
                vortex::extension::datetime::TimestampOptions {
                    unit: vortex::extension::datetime::TimeUnit::Nanoseconds,
                    tz: Some(Arc::from("UTC")),
                },
                Scalar::from(ns),
            ))
        };
        let str_in = |column: &str, values: &[String]| -> Expression {
            or_collect(values.iter().map(|v| eq(vcol(column), lit(v.as_str()))))
                .unwrap_or_else(|| lit(false))
        };
        let mut parts: Vec<Expression> = Vec::new();
        for (column, range) in [
            (col::START_TIME_NS, &self.start_time),
            (col::END_TIME_NS, &self.end_time),
        ] {
            if let Some(t) = range.min {
                parts.push(gt_eq(vcol(column), ts(t)));
            }
            if let Some(t) = range.max {
                parts.push(lt_eq(vcol(column), ts(t)));
            }
        }
        if let Some(d) = self.duration.min {
            parts.push(gt_eq(vcol(col::DURATION_NS), lit(d)));
        }
        if let Some(d) = self.duration.max {
            parts.push(lt_eq(vcol(col::DURATION_NS), lit(d)));
        }
        if let Some(p) = &self.project {
            parts.push(eq(vcol(col::PROJECT), lit(p.as_str())));
        }
        if let Some(s) = &self.service_names {
            parts.push(str_in(col::SERVICE_NAME, s));
        }
        if let Some(codes) = &self.status_codes {
            parts.push(
                or_collect(codes.iter().map(|c| eq(vcol(col::STATUS_CODE), lit(*c))))
                    .unwrap_or_else(|| lit(false)),
            );
        }
        if let Some(n) = &self.names {
            parts.push(str_in(col::NAME, n));
        }
        if let Some(m) = &self.request_models {
            parts.push(str_in(col::GEN_AI_REQUEST_MODEL, m));
        }
        if let Some(m) = &self.response_models {
            parts.push(str_in(col::GEN_AI_RESPONSE_MODEL, m));
        }
        for (column, range) in [
            (col::GEN_AI_INPUT_TOKENS, &self.input_tokens),
            (col::GEN_AI_OUTPUT_TOKENS, &self.output_tokens),
        ] {
            if range.is_unbounded() {
                continue;
            }
            let mut bounds = Vec::new();
            if let Some(v) = range.min {
                bounds.push(gt_eq(vcol(column), lit(v)));
            }
            if let Some(v) = range.max {
                bounds.push(lt_eq(vcol(column), lit(v)));
            }
            if let Some(b) = and_collect(bounds) {
                parts.push(or(is_null(vcol(column)), b));
            }
        }
        if let Some(ids) = &self.trace_ids {
            let per_id = ids.iter().map(|id| match layout {
                IdLayout::Integer => {
                    let (hi, lo) = columnar::trace_id_to_u64s(id);
                    and(
                        eq(vcol(col::TRACE_ID_HI), lit(hi)),
                        eq(vcol(col::TRACE_ID_LO), lit(lo)),
                    )
                }
                IdLayout::LegacyBinary => eq(
                    vcol(col::LEGACY_TRACE_ID),
                    lit(Scalar::binary(
                        vortex::buffer::ByteBuffer::copy_from(id.as_bytes()),
                        vortex::dtype::Nullability::NonNullable,
                    )),
                ),
            });
            parts.push(or_collect(per_id).unwrap_or_else(|| lit(false)));
        }
        if let Some(m) = self.modality {
            parts.push(eq(vcol(col::MODALITY), lit(m)));
        }
        if let Some(kinds) = &self.kinds {
            parts.push(
                or_collect(kinds.iter().map(|k| eq(vcol(col::KIND), lit(*k))))
                    .unwrap_or_else(|| lit(false)),
            );
        }
        parts.extend(
            self.string_matches
                .iter()
                .filter_map(StringMatch::to_vortex_expr),
        );
        parts.extend(self.attributes.iter().filter_map(AttrMatch::to_vortex_expr));
        for group in &self.any_of {
            // An alternative without an expression keeps every row, and so
            // does the whole group.
            let alternatives: Option<Vec<Expression>> =
                group.iter().map(|alt| alt.to_vortex_expr(layout)).collect();
            if let Some(alternatives) = alternatives {
                parts.push(or_collect(alternatives).unwrap_or_else(|| lit(false)));
            }
        }
        and_collect(parts)
    }

    /// Human-readable list of the pushed predicates (for EXPLAIN).
    pub fn describe(&self) -> Vec<String> {
        fn range(name: &str, r: &I64Range, out: &mut Vec<String>) {
            if let Some(v) = r.min {
                out.push(format!("{}>={}", name, v));
            }
            if let Some(v) = r.max {
                out.push(format!("{}<={}", name, v));
            }
        }
        fn set<T: std::fmt::Display>(name: &str, s: &Option<Vec<T>>, out: &mut Vec<String>) {
            if let Some(values) = s {
                let values: Vec<String> = values.iter().map(|v| v.to_string()).collect();
                out.push(format!("{} in ({})", name, values.join(", ")));
            }
        }
        let mut out = Vec::new();
        range("start_time_ns", &self.start_time, &mut out);
        range("end_time_ns", &self.end_time, &mut out);
        range("duration_ns", &self.duration, &mut out);
        if let Some(p) = &self.project {
            out.push(format!("project={}", p));
        }
        set("service_name", &self.service_names, &mut out);
        set("status_code", &self.status_codes, &mut out);
        set("name", &self.names, &mut out);
        set("gen_ai_request_model", &self.request_models, &mut out);
        set("gen_ai_response_model", &self.response_models, &mut out);
        range("gen_ai_usage_input_tokens", &self.input_tokens, &mut out);
        range("gen_ai_usage_output_tokens", &self.output_tokens, &mut out);
        set("trace_id", &self.trace_ids, &mut out);
        if let Some(m) = self.modality {
            out.push(format!("modality={}", m));
        }
        set("kind", &self.kinds, &mut out);
        out.extend(self.string_matches.iter().map(StringMatch::describe));
        out.extend(self.attributes.iter().map(AttrMatch::describe));
        for group in &self.any_of {
            let alts: Vec<String> = group
                .iter()
                .map(|alt| format!("({})", alt.describe().join(" and ")))
                .collect();
            out.push(format!("any{{{}}}", alts.join(" or ")));
        }
        out
    }
}

/// Where a segment's bytes come from.
#[derive(Clone)]
pub enum SegmentSource {
    /// Bytes already in memory.
    Bytes(Bytes),
    /// An object in storage, read with ranged requests (v2) or whole (v1).
    Object {
        storage: Arc<dyn ObjectStorage>,
        key: String,
        /// Object size if known (e.g. from the manifest); saves a `HEAD`.
        /// A wrong size makes the open fail once and fall back to `HEAD`.
        size: Option<u64>,
        /// Row count the file must hold (from the manifest), checked on open.
        expected_rows: Option<u64>,
    },
}

impl SegmentSource {
    pub fn object(storage: Arc<dyn ObjectStorage>, key: impl Into<String>) -> Self {
        SegmentSource::Object {
            storage,
            key: key.into(),
            size: None,
            expected_rows: None,
        }
    }

    /// Source for a manifest entry: uses the recorded size (no `HEAD`) and
    /// checks the file's row count against the entry.
    pub fn for_entry(storage: Arc<dyn ObjectStorage>, entry: &SegmentEntry) -> Self {
        SegmentSource::Object {
            storage,
            key: entry.storage_key.clone(),
            size: (entry.size_bytes > 0).then_some(entry.size_bytes as u64),
            expected_rows: Some(entry.span_count as u64),
        }
    }
}

/// Column projection: `None` means every column.
pub type Projection<'a> = Option<&'a [&'a str]>;

fn corrupted(key: &str, reason: impl Into<String>) -> Error {
    Error::SegmentCorrupted {
        segment_id: key.to_string(),
        reason: reason.into(),
    }
}

/// Projected, filtered segment scans.
pub struct SegmentReader;

impl SegmentReader {
    /// Scan a segment, returning record batches in the logical span schema
    /// restricted to `projection` (all columns when `None`).
    ///
    /// Decoder panics (possible on corrupted input) surface as
    /// [`Error::SegmentCorrupted`] items instead of unwinding.
    pub async fn scan(
        source: SegmentSource,
        projection: Projection<'_>,
        filter: &ScanFilter,
    ) -> Result<BoxStream<'static, Result<RecordBatch>>> {
        let columns: Vec<String> = match projection {
            Some(cols) => cols.iter().map(|c| c.to_string()).collect(),
            None => columnar::span_schema()
                .fields()
                .iter()
                .map(|f| f.name().clone())
                .collect(),
        };

        let format = match &source {
            SegmentSource::Bytes(b) => SegmentFormat::detect(b),
            SegmentSource::Object { key, .. } => {
                SegmentFormat::from_key(key).unwrap_or(SegmentFormat::V2Vortex)
            }
        };

        match format {
            SegmentFormat::V1Rkyv => {
                let bytes = match source {
                    SegmentSource::Bytes(b) => b,
                    SegmentSource::Object { storage, key, .. } => storage.get(&key).await?,
                };
                let segment = Segment::deserialize(&bytes)?;
                let spans: Vec<Span> = segment
                    .spans
                    .into_iter()
                    .filter(|s| filter.matches(s))
                    .collect();
                let batch = columnar::spans_to_record_batch(&spans)?;
                let col_refs: Vec<&str> = columns.iter().map(|s| s.as_str()).collect();
                let batch =
                    columnar::project_logical(&batch, &col_refs).map_err(|_| Error::Query {
                        reason: format!("unknown span column in {:?}", columns),
                    })?;
                Ok(stream::once(async move { Ok(batch) }).boxed())
            }
            SegmentFormat::V2Vortex => {
                let filter = filter.clone();
                let opened = std::panic::AssertUnwindSafe(Self::scan_v2(source, columns, filter))
                    .catch_unwind()
                    .await;
                let stream = match opened {
                    Ok(result) => result?,
                    Err(panic) => return Err(panic_error(panic)),
                };
                Ok(std::panic::AssertUnwindSafe(stream)
                    .catch_unwind()
                    .map(|item| item.unwrap_or_else(|panic| Err(panic_error(panic))))
                    .boxed())
            }
        }
    }

    async fn open_v2(source: &SegmentSource) -> Result<(vortex::file::VortexFile, String)> {
        use vortex::file::OpenOptionsSessionExt;

        let session = vortex_io::tokio_session();
        let open_err = |key: &str, e| corrupted(key, format!("invalid vortex file: {}", e));
        match source {
            SegmentSource::Bytes(b) => {
                let file = session
                    .open_options()
                    .include_metadata()
                    .open_buffer(vortex::buffer::ByteBuffer::copy_from(b.as_ref()))
                    .map_err(|e| open_err("unknown", e))?;
                crate::segment::verify_range_checksums(&file, b, "unknown")?;
                Ok((file, "unknown".into()))
            }
            SegmentSource::Object {
                storage,
                key,
                size,
                expected_rows,
            } => {
                let open = |size: Option<u64>| {
                    let verifier = RangeVerifier::new();
                    let mut read_at = ObjectStorageReadAt::new(storage.clone(), key.clone())
                        .with_verifier(verifier.clone());
                    if let Some(size) = size {
                        read_at = read_at.with_size(size);
                    }
                    let opening = session
                        .open_options()
                        .include_metadata()
                        .open(Arc::new(read_at));
                    async move { opening.await.map(|file| (file, verifier)) }
                };
                let (file, verifier) = match open(*size).await {
                    Ok(opened) => opened,
                    // A stale or wrong recorded size: ask the store instead.
                    Err(_) if size.is_some() => open(None).await.map_err(|e| open_err(key, e))?,
                    Err(e) => return Err(open_err(key, e)),
                };
                Self::install_checksums(&file, &verifier, storage, key).await?;
                if let Some(expected) = expected_rows {
                    if file.row_count() != *expected {
                        return Err(corrupted(
                            key,
                            format!(
                                "row count mismatch: manifest says {}, file holds {}",
                                expected,
                                file.row_count()
                            ),
                        ));
                    }
                }
                Ok((file, key.clone()))
            }
        }
    }

    /// Install the file's checksum table in the reader and verify what was
    /// read while opening (whole checksummed ranges only partly read then
    /// are fetched and checked now).
    async fn install_checksums(
        file: &vortex::file::VortexFile,
        verifier: &RangeVerifier,
        storage: &Arc<dyn ObjectStorage>,
        key: &str,
    ) -> Result<()> {
        let table = match file.metadata_segment(CHECKSUMS_METADATA_KEY) {
            Some(raw) => Some(
                ChecksumTable::decode(raw.as_slice()).map_err(|e| corrupted(key, e.to_string()))?,
            ),
            None => None,
        };
        let partial = verifier.install(table).map_err(|e| corrupted(key, e))?;
        if let Some(Some(table)) = verifier.table() {
            for range in partial {
                let data = storage.get_range(key, range.clone()).await?;
                table
                    .verify_within(range.start, &data)
                    .map_err(|e| corrupted(key, e))?;
            }
        }
        Ok(())
    }

    async fn scan_v2(
        source: SegmentSource,
        columns: Vec<String>,
        filter: ScanFilter,
    ) -> Result<BoxStream<'static, Result<RecordBatch>>> {
        let (file, key) = Self::open_v2(&source).await?;
        let layout = vortex_io::id_layout(file.dtype());

        let logical: Vec<&str> = columns.iter().map(|s| s.as_str()).collect();
        let physical = layout.physical_columns(&logical);
        if physical.len() != logical.len() && layout == IdLayout::Integer {
            return Err(Error::Query {
                reason: format!("unknown span column in {:?}", columns),
            });
        }
        let physical_refs: Vec<&str> = physical.iter().map(|s| s.as_str()).collect();
        let schema = layout.schema_for(&physical_refs)?;
        let dtype = file.dtype().clone();
        let bind = |e: Expression| {
            e.bind(&dtype)
                .and_then(|e| e.optimize_recursive())
                .map_err(|e| vortex_io::from_vortex_err("binding scan expression", e))
        };

        let projection = bind(select(physical_refs.clone(), root()))?;
        let mut scan = file
            .scan()
            .map_err(|e| vortex_io::from_vortex_err("scan", e))?
            .with_projection(projection);
        if let Some(expr) = filter.to_vortex_expr(layout) {
            scan = scan.with_filter(bind(expr)?);
        }
        let stream = scan
            .into_record_batch_stream(schema)
            .map_err(|e| vortex_io::from_vortex_err("scan", e))?;

        let reshape = layout == IdLayout::LegacyBinary;
        Ok(stream
            .map_err(move |e| corrupted(&key, format!("decode: {}", e)))
            .and_then(move |batch| {
                let columns = columns.clone();
                async move {
                    let batch = columnar::from_storage_batch(&batch)?;
                    if reshape {
                        let refs: Vec<&str> = columns.iter().map(|s| s.as_str()).collect();
                        columnar::project_logical(&batch, &refs)
                    } else {
                        Ok(batch)
                    }
                }
            })
            .boxed())
    }

    /// Scan and decode into spans (partial spans when projected).
    pub async fn scan_spans(
        source: SegmentSource,
        projection: Projection<'_>,
        filter: &ScanFilter,
    ) -> Result<Vec<Span>> {
        let mut stream = Self::scan(source, projection, filter).await?;
        let mut spans = Vec::new();
        while let Some(batch) = stream.next().await {
            let batch = batch?;
            spans.extend(catch_decode_panic(|| {
                columnar::record_batch_to_spans(&batch)
            })?);
        }
        Ok(spans)
    }
}

fn panic_error(panic: Box<dyn std::any::Any + Send>) -> Error {
    let msg = panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
        .unwrap_or_else(|| "unknown panic".to_string());
    corrupted("unknown", format!("decoder panicked: {}", msg))
}

/// Columns needed to rebuild a span for query evaluation without its
/// attribute lists, events, links or media (the "core" projection).
pub const CORE_COLUMNS: &[&str] = &[
    col::TRACE_ID_HI,
    col::TRACE_ID_LO,
    col::SPAN_ID,
    col::PARENT_SPAN_ID,
    col::TRACE_FLAGS,
    col::TRACE_STATE,
    col::PROJECT,
    col::SERVICE_NAME,
    col::NAME,
    col::KIND,
    col::STATUS_CODE,
    col::STATUS_MESSAGE,
    col::START_TIME_NS,
    col::END_TIME_NS,
    col::DURATION_NS,
];

/// Map a status filter value to its OTLP code.
pub fn status_code_of(status: &SpanStatus) -> u8 {
    columnar::status_code(status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{LocalFsBackend, MemoryBackend};
    use chrono::{Duration, TimeZone, Utc};
    use lmql_core::Resource;

    fn spans() -> Vec<Span> {
        let base = Utc.timestamp_nanos(1_700_000_000_000_000_000);
        (0..3000i64)
            .map(|i| {
                let mut s = Span::new(format!("op.{}", i % 5), format!("p{}", i % 2))
                    .with_start_time(base + Duration::milliseconds(i))
                    .with_end_time(base + Duration::milliseconds(i) + Duration::microseconds(i))
                    .with_resource(
                        Resource::new().with_attribute("service.name", format!("svc{}", i % 3)),
                    )
                    .with_attribute("i", i)
                    .with_attribute("payload", "x".repeat(200))
                    .with_attribute("tier", format!("t{}", i % 6))
                    .with_attribute("ratio", i as f64 / 4.0)
                    .with_attribute("flag", i % 3 == 0)
                    .with_kind(match i % 3 {
                        0 => lmql_core::SpanKind::Server,
                        1 => lmql_core::SpanKind::Client,
                        _ => lmql_core::SpanKind::Internal,
                    });
                if i % 7 == 0 {
                    s = s.with_error("e");
                } else if i % 11 == 0 {
                    s.status = lmql_core::SpanStatus::Ok;
                }
                if i % 4 == 0 {
                    s = s
                        .with_attribute(
                            "gen_ai.request.model",
                            if i % 8 == 0 { "gpt-4o" } else { "claude" },
                        )
                        .with_attribute(
                            "gen_ai.response.model",
                            if i % 8 == 0 { "gpt-4o-2024" } else { "claude" },
                        )
                        .with_attribute("gen_ai.usage.input_tokens", i % 1_500)
                        .with_attribute("gen_ai.usage.output_tokens", i % 90);
                } else if i % 13 == 0 {
                    // Non-integer token values stay in the attribute list.
                    s = s.with_attribute("gen_ai.usage.input_tokens", 250.5);
                }
                s
            })
            .collect()
    }

    fn filters(spans: &[Span]) -> Vec<ScanFilter> {
        let base = 1_700_000_000_000_000_000i64;
        let ms = 1_000_000i64;
        let range = |min: Option<i64>, max: Option<i64>| I64Range { min, max };
        vec![
            ScanFilter::default(),
            ScanFilter::default().with_project("p1"),
            ScanFilter {
                start_time: range(Some(base + 1_000 * ms), Some(base + 1_500 * ms)),
                ..Default::default()
            },
            ScanFilter {
                end_time: range(Some(base + 2_990 * ms), None),
                ..Default::default()
            },
            ScanFilter {
                end_time: range(None, Some(base + 10 * ms)),
                start_time: range(Some(base + 3 * ms), None),
                ..Default::default()
            },
            ScanFilter {
                duration: range(Some(1_000 * 1_000), Some(1_200 * 1_000)),
                ..Default::default()
            },
            ScanFilter {
                service_names: Some(vec!["svc2".into()]),
                status_codes: Some(vec![2]),
                ..Default::default()
            },
            ScanFilter {
                service_names: Some(vec!["svc0".into(), "svc1".into()]),
                status_codes: Some(vec![0, 1]),
                ..Default::default()
            },
            ScanFilter {
                names: Some(vec!["op.3".into()]),
                project: Some("p1".into()),
                ..Default::default()
            },
            ScanFilter {
                names: Some(vec!["missing".into()]),
                ..Default::default()
            },
            ScanFilter {
                names: Some(vec![]),
                ..Default::default()
            },
            ScanFilter {
                request_models: Some(vec!["gpt-4o".into()]),
                ..Default::default()
            },
            ScanFilter {
                response_models: Some(vec!["gpt-4o-2024".into(), "claude".into()]),
                input_tokens: range(Some(100), Some(1_000)),
                ..Default::default()
            },
            ScanFilter {
                output_tokens: range(None, Some(50)),
                ..Default::default()
            },
            ScanFilter {
                trace_ids: Some(vec![spans[7].trace_id(), spans[2_000].trace_id()]),
                ..Default::default()
            },
            ScanFilter {
                modality: Some(0),
                ..Default::default()
            },
            // Span kind.
            ScanFilter {
                kinds: Some(vec![2]),
                ..Default::default()
            },
            ScanFilter {
                kinds: Some(vec![1, 3]),
                names: Some(vec!["op.2".into()]),
                ..Default::default()
            },
            // String patterns on columns.
            string(StringField::Name, StringPattern::Contains("p.3".into())),
            string(
                StringField::Service,
                StringPattern::StartsWith("svc1".into()),
            ),
            string(StringField::Name, StringPattern::EndsWith(".4".into())),
            string(StringField::Name, StringPattern::Regex("^op\\.1$".into())),
            string(StringField::Name, StringPattern::Regex("^op\\.1.*$".into())),
            string(
                StringField::ResponseModel,
                StringPattern::Contains("2024".into()),
            ),
            string(
                StringField::RequestModel,
                StringPattern::Regex("^gpt-4o$".into()),
            ),
            string(StringField::Project, StringPattern::StartsWith("p1".into())),
            string(StringField::Name, StringPattern::Contains("%_".into())),
            string(StringField::Name, StringPattern::Regex("(".into())),
            // Attributes.
            attr("tier", AttrPredicate::EqStr("t3".into())),
            attr("i", AttrPredicate::EqInt(42)),
            attr("i", AttrPredicate::EqFloat(42.0)),
            attr("ratio", AttrPredicate::EqFloat(2.5)),
            attr("ratio", AttrPredicate::EqInt(3)),
            attr("flag", AttrPredicate::EqBool(true)),
            attr(
                "tier",
                AttrPredicate::Pattern(StringPattern::StartsWith("t1".into())),
            ),
            attr("tier", AttrPredicate::EqInt(3)),
            attr("gen_ai.usage.input_tokens", AttrPredicate::EqInt(100)),
            attr("gen_ai.usage.input_tokens", AttrPredicate::EqFloat(250.5)),
            attr(
                "gen_ai.request.model",
                AttrPredicate::EqStr("claude".into()),
            ),
            attr("missing", AttrPredicate::EqStr("t3".into())),
            // Disjunctions.
            ScanFilter {
                any_of: vec![vec![
                    ScanFilter {
                        names: Some(vec!["op.1".into()]),
                        ..Default::default()
                    },
                    ScanFilter {
                        service_names: Some(vec!["svc2".into()]),
                        kinds: Some(vec![3]),
                        ..Default::default()
                    },
                ]],
                project: Some("p0".into()),
                ..Default::default()
            },
            ScanFilter {
                any_of: vec![
                    vec![
                        attr("tier", AttrPredicate::EqStr("t1".into())),
                        string(StringField::Name, StringPattern::EndsWith(".0".into())),
                    ],
                    vec![
                        ScanFilter {
                            status_codes: Some(vec![2]),
                            ..Default::default()
                        },
                        ScanFilter {
                            duration: range(Some(2_000_000), None),
                            ..Default::default()
                        },
                    ],
                ],
                ..Default::default()
            },
            // An alternative without constraints keeps every row.
            ScanFilter {
                any_of: vec![vec![
                    ScanFilter::default(),
                    ScanFilter {
                        names: Some(vec!["op.1".into()]),
                        ..Default::default()
                    },
                ]],
                ..Default::default()
            },
            ScanFilter {
                any_of: vec![vec![ScanFilter {
                    names: Some(vec![]),
                    ..Default::default()
                }]],
                ..Default::default()
            },
        ]
    }

    fn string(field: StringField, pattern: StringPattern) -> ScanFilter {
        ScanFilter {
            string_matches: vec![StringMatch::new(field, pattern)],
            ..Default::default()
        }
    }

    fn attr(key: &str, predicate: AttrPredicate) -> ScanFilter {
        ScanFilter {
            attributes: vec![AttrMatch::new(key, predicate)],
            ..Default::default()
        }
    }

    /// A regex without an exact `LIKE` form: the scan keeps a superset of
    /// the matching rows, never fewer.
    #[tokio::test]
    async fn inexact_regex_pushdown_keeps_every_match() {
        let segment = Segment::new(spans());
        let v2 = Bytes::from(segment.serialize().unwrap());
        for filter in [
            string(
                StringField::Name,
                StringPattern::Regex("^op\\.[12]$".into()),
            ),
            attr(
                "tier",
                AttrPredicate::Pattern(StringPattern::Regex("t[0-9]".into())),
            ),
            attr(
                "tier",
                AttrPredicate::Pattern(StringPattern::Regex("^t[12]$".into())),
            ),
            string(StringField::Name, StringPattern::Regex("^op.3".into())),
        ] {
            let expected: Vec<Span> = segment
                .spans
                .iter()
                .filter(|s| filter.matches(s))
                .cloned()
                .collect();
            assert!(!expected.is_empty());
            let got = SegmentReader::scan_spans(SegmentSource::Bytes(v2.clone()), None, &filter)
                .await
                .unwrap();
            assert!(got.len() >= expected.len(), "{:?}", filter);
            let kept: Vec<Span> = got.into_iter().filter(|s| filter.matches(s)).collect();
            assert_eq!(kept, expected, "{:?}", filter);
        }
    }

    /// Manifest statistics prune segments for the new predicates, and only
    /// when no row can match.
    #[test]
    fn entry_stats_prune_kind_string_and_attribute_predicates() {
        let segment = Segment::new(spans());
        let entry = SegmentEntry::for_segment(&segment, "k", 1);
        for filter in filters(&segment.spans) {
            let any = segment.spans.iter().any(|s| filter.matches(s));
            if any {
                assert!(filter.may_match_entry(&entry), "{:?}", filter);
            }
        }
        for (filter, expected) in [
            (
                ScanFilter {
                    kinds: Some(vec![4]),
                    ..Default::default()
                },
                false,
            ),
            (
                string(StringField::Name, StringPattern::Regex("^zzz".into())),
                false,
            ),
            (
                string(StringField::Service, StringPattern::Contains("vc2".into())),
                true,
            ),
            (
                string(StringField::Project, StringPattern::EndsWith("9".into())),
                false,
            ),
            (attr("nope", AttrPredicate::EqInt(1)), false),
            (attr("tier", AttrPredicate::EqInt(1)), true),
            (
                ScanFilter {
                    any_of: vec![vec![
                        attr("nope", AttrPredicate::EqInt(1)),
                        string(StringField::Name, StringPattern::StartsWith("x".into())),
                    ]],
                    ..Default::default()
                },
                false,
            ),
        ] {
            assert_eq!(filter.may_match_entry(&entry), expected, "{:?}", filter);
        }
    }

    #[tokio::test]
    async fn test_pushdown_matches_full_decode() {
        let segment = Segment::new(spans());
        let v2 = Bytes::from(segment.serialize().unwrap());
        let legacy = Bytes::from(segment.serialize_legacy_binary_ids().unwrap());
        let v1 = Bytes::from(segment.serialize_v1().unwrap());
        for filter in filters(&segment.spans) {
            let expected: Vec<Span> = segment
                .spans
                .iter()
                .filter(|s| filter.matches(s))
                .cloned()
                .collect();
            for (label, bytes) in [("v2", &v2), ("v2-legacy-binary", &legacy)] {
                let got =
                    SegmentReader::scan_spans(SegmentSource::Bytes(bytes.clone()), None, &filter)
                        .await
                        .unwrap();
                assert_eq!(got, expected, "{} filter {:?}", label, filter);
            }
            // v1 stores millisecond timestamps: compare with its own decode.
            let v1_spans = Segment::deserialize(&v1).unwrap().spans;
            let expected_v1 = v1_spans.iter().filter(|s| filter.matches(s)).count();
            let got_v1 = SegmentReader::scan_spans(SegmentSource::Bytes(v1.clone()), None, &filter)
                .await
                .unwrap();
            assert_eq!(got_v1.len(), expected_v1, "v1 filter {:?}", filter);
        }
    }

    #[tokio::test]
    async fn test_legacy_binary_ids_projection() {
        let segment = Segment::new(spans());
        let legacy = Bytes::from(segment.serialize_legacy_binary_ids().unwrap());
        let meta = Segment::read_file_metadata(&legacy).unwrap();
        assert_eq!(meta.format_minor, 0);
        assert_eq!(
            Segment::read_file_metadata(&segment.serialize().unwrap())
                .unwrap()
                .format_minor,
            columnar::FORMAT_MINOR_INTEGER_IDS
        );
        let cols = [col::SPAN_ID, col::TRACE_ID_LO, col::NAME, col::TRACE_ID_HI];
        let mut stream = SegmentReader::scan(
            SegmentSource::Bytes(legacy.clone()),
            Some(&cols),
            &ScanFilter::all(),
        )
        .await
        .unwrap();
        let mut got = Vec::new();
        while let Some(batch) = stream.next().await {
            let batch = batch.unwrap();
            let names: Vec<_> = batch
                .schema()
                .fields()
                .iter()
                .map(|f| f.name().clone())
                .collect();
            assert_eq!(names, cols);
            got.extend(columnar::record_batch_to_spans(&batch).unwrap());
        }
        assert_eq!(got.len(), segment.spans.len());
        for (a, b) in got.iter().zip(&segment.spans) {
            assert_eq!(a.context.trace_id, b.context.trace_id);
            assert_eq!(a.context.span_id, b.context.span_id);
            assert_eq!(a.name, b.name);
        }
        // Full decode of the legacy layout is lossless.
        assert_eq!(Segment::deserialize(&legacy).unwrap().spans, segment.spans);
    }

    #[tokio::test]
    async fn test_entry_pruning_is_conservative() {
        let segment = Segment::new(spans());
        let entry = SegmentEntry::for_segment(&segment, "k", 0);
        for filter in filters(&segment.spans) {
            let any = segment.spans.iter().any(|s| filter.matches(s));
            if any {
                assert!(
                    filter.may_match_entry(&entry),
                    "pruned a matching segment: {:?}",
                    filter
                );
            }
        }
        let none = ScanFilter {
            names: Some(vec!["missing".into()]),
            ..Default::default()
        };
        assert!(!none.may_match_entry(&entry));
        let none = ScanFilter {
            start_time: I64Range {
                min: Some(2_000_000_000_000_000_000),
                max: None,
            },
            ..Default::default()
        };
        assert!(!none.may_match_entry(&entry));
    }

    #[tokio::test]
    async fn test_corrupt_stream_is_an_error_not_a_panic() {
        let segment = Segment::new(spans());
        let mut bytes = segment.serialize().unwrap();
        // Flip bytes in the middle of the data region.
        let mid = bytes.len() / 3;
        for b in &mut bytes[mid..mid + 64] {
            *b ^= 0xA5;
        }
        let result = SegmentReader::scan_spans(
            SegmentSource::Bytes(Bytes::from(bytes)),
            None,
            &ScanFilter::all(),
        )
        .await;
        // Either an error or (if the flip hit padding) the original rows, never a panic.
        if let Ok(spans) = result {
            assert_eq!(spans.len(), segment.spans.len());
        }
    }

    /// Corrupt each checksummed range of a file in turn and run a projected,
    /// filtered scan through ranged reads: it must either fail with a
    /// corruption error or (when it did not read that range) return exactly
    /// the original rows. Some corruptions must be caught by the projected
    /// scan and some must not affect it at all.
    #[tokio::test]
    async fn projected_scans_verify_the_ranges_they_read() {
        use crate::integrity::{ChecksumTable, CHECKSUMS_METADATA_KEY};
        use vortex::file::OpenOptionsSessionExt;

        let segment = Segment::new(spans());
        let bytes = segment.serialize().unwrap();
        let file = vortex_io::blocking_session()
            .open_options()
            .include_metadata()
            .open_buffer(vortex::buffer::ByteBuffer::copy_from(bytes.as_slice()))
            .unwrap();
        let table = ChecksumTable::decode(
            file.metadata_segment(CHECKSUMS_METADATA_KEY)
                .unwrap()
                .as_slice(),
        )
        .unwrap();
        assert!(table.entries.len() > 10, "{} ranges", table.entries.len());
        table.verify_file(&bytes).unwrap();

        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let key = "segments/x/corrupt.vortex";
        let projection: &[&str] = &[col::NAME, col::START_TIME_NS];
        let filter = ScanFilter {
            names: Some(vec!["op.1".into()]),
            ..Default::default()
        };
        let scan = |data: Vec<u8>| {
            let storage = storage.clone();
            let filter = filter.clone();
            async move {
                storage.put(key, Bytes::from(data)).await.unwrap();
                SegmentReader::scan_spans(
                    SegmentSource::object(storage.clone(), key),
                    Some(projection),
                    &filter,
                )
                .await
            }
        };
        let expected: Vec<(String, i64)> = scan(bytes.clone())
            .await
            .unwrap()
            .iter()
            .map(|s| (s.name.clone(), s.start_time.timestamp_nanos_opt().unwrap()))
            .collect();
        assert_eq!(expected.len(), 600);

        let (mut detected, mut unaffected) = (0, 0);
        for entry in &table.entries {
            let mut corrupt = bytes.clone();
            corrupt[(entry.offset + entry.len as u64 / 2) as usize] ^= 0x5A;
            match scan(corrupt).await {
                Err(Error::SegmentCorrupted { reason, .. }) => {
                    assert!(
                        reason.contains("checksum mismatch") || reason.contains("invalid vortex"),
                        "{}",
                        reason
                    );
                    detected += 1;
                }
                Err(e) => panic!("corruption surfaced as a non-corruption error: {}", e),
                Ok(spans) => {
                    let got: Vec<(String, i64)> = spans
                        .iter()
                        .map(|s| (s.name.clone(), s.start_time.timestamp_nanos_opt().unwrap()))
                        .collect();
                    assert_eq!(
                        got, expected,
                        "silently wrong rows after corrupting {:?}",
                        entry
                    );
                    unaffected += 1;
                }
            }
        }
        assert!(detected > 0, "no corruption detected");
        assert!(
            unaffected > 0,
            "every range was read: the scan was not partial"
        );
    }

    #[tokio::test]
    async fn test_manifest_size_and_row_count() {
        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let segment = Segment::new(spans());
        let data = segment.serialize().unwrap();
        let key = segment.metadata.storage_key();
        storage.put(&key, Bytes::from(data.clone())).await.unwrap();
        let entry = SegmentEntry::for_segment(&segment, key.clone(), data.len());
        let got = SegmentReader::scan_spans(
            SegmentSource::for_entry(storage.clone(), &entry),
            Some(CORE_COLUMNS),
            &ScanFilter::all(),
        )
        .await
        .unwrap();
        assert_eq!(got.len(), segment.spans.len());

        // A wrong recorded size falls back to asking the store.
        let mut wrong = entry.clone();
        wrong.size_bytes = 17;
        let got = SegmentReader::scan_spans(
            SegmentSource::for_entry(storage.clone(), &wrong),
            Some(CORE_COLUMNS),
            &ScanFilter::all(),
        )
        .await
        .unwrap();
        assert_eq!(got.len(), segment.spans.len());

        // A row count that disagrees with the manifest is corruption.
        let mut wrong = entry.clone();
        wrong.span_count += 1;
        let err = SegmentReader::scan(
            SegmentSource::for_entry(storage, &wrong),
            None,
            &ScanFilter::all(),
        )
        .await
        .err()
        .unwrap();
        assert!(matches!(err, Error::SegmentCorrupted { .. }), "{:?}", err);
    }

    #[tokio::test]
    async fn test_projection() {
        let segment = Segment::new(spans());
        let v2 = Bytes::from(segment.serialize().unwrap());
        let mut stream = SegmentReader::scan(
            SegmentSource::Bytes(v2),
            Some(&[col::NAME, col::START_TIME_NS]),
            &ScanFilter::default(),
        )
        .await
        .unwrap();
        let mut rows = 0;
        while let Some(batch) = stream.next().await {
            let batch = batch.unwrap();
            assert_eq!(batch.num_columns(), 2);
            assert_eq!(batch.schema().field(0).name(), col::NAME);
            rows += batch.num_rows();
        }
        assert_eq!(rows, 3000);
    }

    /// Spans with incompressible payloads so the file is much larger than
    /// Vortex's 64 KiB initial tail read.
    fn big_spans() -> Vec<Span> {
        let mut x: u64 = 0x9E3779B97F4A7C15;
        spans()
            .into_iter()
            .map(|s| {
                let payload: String = (0..8)
                    .map(|_| {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        format!("{:016x}", x)
                    })
                    .collect();
                s.with_attribute("payload", payload)
            })
            .collect()
    }

    async fn check_ranged(storage: Arc<dyn ObjectStorage>) {
        let segment = Segment::new(big_spans());
        let bytes = segment.serialize().unwrap();
        let total = bytes.len() as u64;
        let key = segment.metadata.storage_key();
        storage.put(&key, Bytes::from(bytes)).await.unwrap();

        // Projected scan through the adapter: fetches far less than the file.
        let read_at = ObjectStorageReadAt::new(storage.clone(), key.clone())
            .with_coalesce_config(vortex::io::CoalesceConfig::new(0, 64 * 1024));
        let stats = read_at.stats();
        assert!(total > 256 * 1024, "test file too small: {}", total);
        let session = vortex_io::tokio_session();
        use vortex::file::OpenOptionsSessionExt;
        // Small initial (tail) read so the test file is much larger than it.
        let file = session
            .open_options()
            .with_initial_read_size(4 * 1024)
            .open(Arc::new(read_at))
            .await
            .unwrap();
        let projection = select(vec![col::NAME], root())
            .bind(file.dtype())
            .unwrap()
            .optimize_recursive()
            .unwrap();
        let schema = columnar::storage_schema_for(&[col::NAME]).unwrap();
        let batches: Vec<_> = file
            .scan()
            .unwrap()
            .with_projection(projection)
            .into_record_batch_stream(schema)
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(batches.iter().map(|b| b.num_rows()).sum::<usize>(), 3000);
        assert!(stats.requests() >= 1);
        assert!(
            stats.bytes() < total / 2,
            "projected scan read {} of {} bytes",
            stats.bytes(),
            total
        );

        // Full scan through SegmentReader returns everything.
        let got = SegmentReader::scan_spans(
            SegmentSource::object(storage.clone(), key),
            None,
            &ScanFilter::default(),
        )
        .await
        .unwrap();
        assert_eq!(got, segment.spans);
    }

    #[tokio::test]
    async fn test_ranged_reads_memory_backend() {
        check_ranged(Arc::new(MemoryBackend::new())).await;
    }

    #[tokio::test]
    async fn test_ranged_reads_local_backend() {
        let dir = tempfile::TempDir::new().unwrap();
        check_ranged(Arc::new(LocalFsBackend::new(dir.path()).await.unwrap())).await;
    }

    #[tokio::test]
    async fn test_ranged_reads_s3_backend_in_memory_store() {
        let s3 = crate::s3::S3Backend::from_store(Arc::new(object_store::memory::InMemory::new()));
        check_ranged(Arc::new(s3)).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_scan_v1_object() {
        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let segment = Segment::new(spans());
        let key = segment.metadata.legacy_storage_key();
        storage
            .put(&key, Bytes::from(segment.serialize_v1().unwrap()))
            .await
            .unwrap();
        let got = SegmentReader::scan_spans(
            SegmentSource::object(storage, key),
            Some(CORE_COLUMNS),
            &ScanFilter::default().with_project("p0"),
        )
        .await
        .unwrap();
        assert_eq!(got.len(), 1500);
        assert!(got
            .iter()
            .all(|s| s.project == "p0" && s.attributes.is_empty()));
    }
}
