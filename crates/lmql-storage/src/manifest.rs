//! Manifest for atomic segment commits
//!
//! The manifest tracks all committed segments and provides atomic commit semantics.
//! Storage layout:
//! - `manifests/v{version:010}.manifest` - versioned manifest files (rkyv format)
//! - `manifests/CURRENT` - pointer to latest version
//!
//! Features:
//! - Copy-on-write segments using Arc for efficient cloning
//! - Secondary indexes for O(1) project and time-range lookups

use chrono::{DateTime, TimeZone, Utc};
use lmql_core::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use crate::backend::ObjectStorage;
use crate::segment::SegmentId;
use crate::wire::{
    WireManifest, WireManifestV2, WireManifestV3, WireManifestV4, WireSegmentEntry,
    WireSegmentEntryV2, WireSegmentEntryV3, WireSegmentEntryV4,
};

/// Manifest file format version written by this build.
///
/// v4 adds the footer checksum ([`SegmentEntry::footer_checksum`]) and
/// attribute value statistics ([`EntryStats::attribute_values`]).
/// v3 added per-segment pruning statistics ([`EntryStats`]).
/// v2 added a storage tier per segment and nanosecond time bounds.
/// v1, v2 and v3 manifests are still read (v1 segments are in the hot tier;
/// v1/v2 entries have no statistics and are never pruned by them; v1-v3
/// entries have no footer checksum until `lmstore storage migrate --checksums`
/// records one).
pub const MANIFEST_FORMAT_VERSION: u32 = 4;

/// Manifest format v3 (read; written only by fixtures).
pub const MANIFEST_FORMAT_VERSION_V3: u32 = 3;

/// Manifest format v2 (read; written only by fixtures).
pub const MANIFEST_FORMAT_VERSION_V2: u32 = 2;

/// Largest distinct-value set kept in [`EntryStats`]; larger sets are
/// recorded as unknown (`None`) so manifests stay small.
pub const ENTRY_STATS_MAX_VALUES: usize = 64;

/// Per-segment statistics kept in the manifest so that scans can skip a
/// segment without opening its file. `None` always means "unknown" (no
/// pruning on that statistic).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryStats {
    /// Largest span start time (ns). The smallest is `SegmentEntry::min_timestamp`.
    #[serde(default)]
    pub start_time_max_ns: Option<i64>,
    /// Smallest span end time (ns). The largest is `SegmentEntry::max_timestamp`.
    #[serde(default)]
    pub end_time_min_ns: Option<i64>,
    /// Duration bounds (ns), as in the `duration_ns` column.
    #[serde(default)]
    pub duration_min_ns: Option<i64>,
    #[serde(default)]
    pub duration_max_ns: Option<i64>,
    /// Distinct `service.name` values.
    #[serde(default)]
    pub services: Option<Vec<String>>,
    /// Distinct span names.
    #[serde(default)]
    pub names: Option<Vec<String>>,
    /// Bit `c` is set when some span has OTLP status code `c`.
    #[serde(default)]
    pub status_mask: Option<u8>,
    /// Distinct string `gen_ai.request.model` values.
    #[serde(default)]
    pub request_models: Option<Vec<String>>,
    /// Distinct string `gen_ai.response.model` values.
    #[serde(default)]
    pub response_models: Option<Vec<String>>,
    /// Whether any span references a media blob (blob GC skips segments
    /// known to have none).
    #[serde(default)]
    pub has_blob_refs: Option<bool>,
    /// Bit `k` is set when some span has OTLP span kind `k` (1 internal ..
    /// 5 consumer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_mask: Option<u8>,
    /// Distinct span attribute keys (`None` when more than
    /// [`ENTRY_STATS_MAX_VALUES`] or unknown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribute_keys: Option<Vec<String>>,
    /// Value statistics of the most frequent attribute keys (stored in
    /// their own manifest v4 field, not in the JSON).
    #[serde(skip)]
    pub attribute_values: Vec<crate::attr_stats::AttrValueStats>,
}

impl EntryStats {
    /// Compute the statistics of a set of spans.
    pub fn from_spans(spans: &[lmql_core::Span]) -> Self {
        use lmql_core::AttributeValue;
        use std::collections::BTreeSet;

        fn capped(set: BTreeSet<String>) -> Option<Vec<String>> {
            (set.len() <= ENTRY_STATS_MAX_VALUES).then(|| set.into_iter().collect())
        }
        fn attr_str(span: &lmql_core::Span, key: &str) -> Option<String> {
            match span.attributes.get(key) {
                Some(AttributeValue::String(s)) => Some(s.clone()),
                _ => None,
            }
        }

        let mut stats = EntryStats {
            status_mask: Some(0),
            has_blob_refs: Some(false),
            kind_mask: Some(0),
            ..Default::default()
        };
        let mut attribute_keys = BTreeSet::new();
        let (mut services, mut names, mut req, mut resp) = (
            BTreeSet::new(),
            BTreeSet::new(),
            BTreeSet::new(),
            BTreeSet::new(),
        );
        for span in spans {
            let start = span.start_time.timestamp_nanos_opt().unwrap_or(i64::MIN);
            let end = span.end_time.timestamp_nanos_opt().unwrap_or(i64::MAX);
            let duration = end.saturating_sub(start);
            stats.start_time_max_ns = Some(stats.start_time_max_ns.map_or(start, |t| t.max(start)));
            stats.end_time_min_ns = Some(stats.end_time_min_ns.map_or(end, |t| t.min(end)));
            stats.duration_min_ns =
                Some(stats.duration_min_ns.map_or(duration, |d| d.min(duration)));
            stats.duration_max_ns =
                Some(stats.duration_max_ns.map_or(duration, |d| d.max(duration)));
            if let Some(AttributeValue::String(svc)) = span
                .resource
                .attributes
                .get(crate::columnar::SERVICE_NAME_KEY)
            {
                services.insert(svc.clone());
            }
            names.insert(span.name.clone());
            if let Some(m) = attr_str(span, "gen_ai.request.model") {
                req.insert(m);
            }
            if let Some(m) = attr_str(span, "gen_ai.response.model") {
                resp.insert(m);
            }
            let code = crate::columnar::status_code(&span.status);
            stats.status_mask = stats.status_mask.map(|m| m | (1 << code));
            let kind = crate::columnar::kind_to_u8(span.kind);
            stats.kind_mask = stats.kind_mask.map(|m| m | (1 << kind));
            if attribute_keys.len() <= ENTRY_STATS_MAX_VALUES {
                attribute_keys.extend(span.attributes.keys().cloned());
            }
            if stats.has_blob_refs == Some(false)
                && crate::media::span_media(span)
                    .iter()
                    .any(|m| m.blob_key.is_some())
            {
                stats.has_blob_refs = Some(true);
            }
        }
        stats.services = capped(services);
        stats.names = capped(names);
        stats.attribute_keys = capped(attribute_keys);
        stats.request_models = capped(req);
        stats.response_models = capped(resp);
        stats.attribute_values = crate::attr_stats::collect(spans);
        stats
    }

    fn to_json(stats: &Option<EntryStats>) -> String {
        stats
            .as_ref()
            .and_then(|s| serde_json::to_string(s).ok())
            .unwrap_or_default()
    }

    fn from_json(json: &str) -> Option<EntryStats> {
        if json.is_empty() {
            None
        } else {
            serde_json::from_str(json).ok()
        }
    }
}

/// Legacy manifest format version (read-only).
pub const LEGACY_MANIFEST_FORMAT_VERSION: u32 = 1;

/// Storage tier of a segment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StorageTier {
    /// Queried by default.
    #[default]
    Hot,
    /// Moved under `archive/` (optionally a colder storage class); skipped
    /// by scans unless the query opts in with `include_archive`.
    Archive,
}

impl StorageTier {
    pub fn as_u8(self) -> u8 {
        match self {
            StorageTier::Hot => 0,
            StorageTier::Archive => 1,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        if v == 1 {
            StorageTier::Archive
        } else {
            StorageTier::Hot
        }
    }
}

/// Entry for a segment in the manifest
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SegmentEntry {
    /// Segment ID
    pub id: SegmentId,

    /// Storage key for the segment data
    pub storage_key: String,

    /// Segment creation time
    pub created_at: DateTime<Utc>,

    /// Number of spans in the segment
    pub span_count: usize,

    /// Minimum timestamp of spans in segment
    pub min_timestamp: DateTime<Utc>,

    /// Maximum timestamp of spans in segment
    pub max_timestamp: DateTime<Utc>,

    /// Size in bytes
    pub size_bytes: usize,

    /// Projects contained in this segment
    pub projects: Vec<String>,

    /// SHA-256 checksum of segment data
    pub checksum: String,

    /// Storage tier (manifest v2; v1 entries are hot)
    #[serde(default)]
    pub tier: StorageTier,

    /// Pruning statistics (manifest v3; absent for older entries)
    #[serde(default)]
    pub stats: Option<EntryStats>,

    /// Checksum of the file's footer region (manifest v4; absent for v1
    /// files, v2 files without a checksum table and older entries)
    #[serde(default)]
    pub footer_checksum: Option<crate::integrity::FooterChecksum>,
}

impl SegmentEntry {
    /// Build a manifest entry for a segment stored at `storage_key`.
    pub fn for_segment(
        segment: &crate::segment::Segment,
        storage_key: impl Into<String>,
        data: &[u8],
    ) -> Self {
        let mut entry = Self::for_segment_sized(segment, storage_key, data.len());
        entry.footer_checksum = crate::segment::footer_checksum(data);
        entry
    }

    /// An entry from the size alone (no footer checksum); for tests and
    /// callers that no longer hold the bytes.
    pub fn for_segment_sized(
        segment: &crate::segment::Segment,
        storage_key: impl Into<String>,
        size_bytes: usize,
    ) -> Self {
        Self {
            id: segment.metadata.id,
            storage_key: storage_key.into(),
            created_at: segment.metadata.created_at,
            span_count: segment.metadata.span_count,
            min_timestamp: segment.metadata.min_timestamp,
            max_timestamp: segment.metadata.max_timestamp,
            size_bytes,
            projects: segment.metadata.projects.clone(),
            checksum: segment.metadata.checksum.clone(),
            tier: StorageTier::Hot,
            stats: Some(EntryStats::from_spans(&segment.spans)),
            footer_checksum: None,
        }
    }

    /// Whether this entry points at a legacy v1 (`.seg`) segment.
    pub fn is_legacy_format(&self) -> bool {
        self.storage_key.ends_with(".seg")
    }
}

/// Manifest tracking all committed segments
///
/// Uses Copy-on-Write (COW) for efficient cloning and secondary indexes
/// for O(1) lookups by project and time range.
///
/// Note: Uses custom serialize/deserialize methods (rkyv-based), not serde.
#[derive(Clone, Debug)]
pub struct Manifest {
    /// Format version for compatibility
    pub format_version: u32,

    /// Manifest version (monotonically increasing)
    pub version: u64,

    /// Creation timestamp
    pub created_at: DateTime<Utc>,

    /// All committed segments (COW with Arc for efficient cloning)
    segments: Arc<Vec<SegmentEntry>>,

    /// Secondary index: project name -> segment indices
    /// Rebuilt on load, not persisted
    project_index: HashMap<String, Vec<usize>>,

    /// Secondary index: min_timestamp_ms -> segment indices
    /// Uses BTreeMap for efficient range queries
    time_index: BTreeMap<i64, Vec<usize>>,

    /// Project deletions (project -> deletion time, ms). See
    /// [`Manifest::delete_project_spans_before`].
    deleted_projects: Arc<BTreeMap<String, i64>>,

    /// WAL files whose spans are committed (file identity hash -> commit
    /// time, ms). See [`Manifest::record_wal_files`].
    wal_files: Arc<BTreeMap<u64, i64>>,
}

/// How long [`Manifest::record_wal_files`] remembers a committed WAL file.
pub const WAL_FILE_MEMORY: chrono::Duration = chrono::Duration::hours(24);

impl Default for Manifest {
    fn default() -> Self {
        Self::new()
    }
}

impl Manifest {
    /// Create a new empty manifest
    pub fn new() -> Self {
        Self {
            format_version: MANIFEST_FORMAT_VERSION,
            version: 0,
            created_at: Utc::now(),
            segments: Arc::new(Vec::new()),
            project_index: HashMap::new(),
            time_index: BTreeMap::new(),
            deleted_projects: Arc::new(BTreeMap::new()),
            wal_files: Arc::new(BTreeMap::new()),
        }
    }

    /// Record WAL files (by identity hash) as committed in this version, and
    /// forget those committed more than [`WAL_FILE_MEMORY`] ago.
    ///
    /// The WAL compactor commits a file's spans once: segment ids derived
    /// from the file stop a second commit while those segments exist, and
    /// this record stops it after storage compaction merged them away (a
    /// slow compaction on another server that read the file before it was
    /// unregistered).
    pub fn record_wal_files(&mut self, files: &[u64], now: DateTime<Utc>) {
        let now_ms = now.timestamp_millis();
        let cutoff = now_ms - WAL_FILE_MEMORY.num_milliseconds();
        let map = Arc::make_mut(&mut self.wal_files);
        map.retain(|_, at| *at >= cutoff);
        for file in files {
            map.insert(*file, now_ms);
        }
    }

    /// Whether the spans of a WAL file (identity hash) are committed.
    pub fn wal_file_committed(&self, file: u64) -> bool {
        self.wal_files.contains_key(&file)
    }

    /// Record that `project` was deleted at `at`: spans of it written before
    /// then that are still in flight (a WAL file not yet compacted) must not
    /// be committed or shown. Spans written later (the project name used
    /// again) are kept. Recorded in the same commit that removes the
    /// project's segments, so a writer committing in-flight spans sees it
    /// atomically ([`Self::is_deleted_before`]).
    pub fn delete_project_spans_before(&mut self, project: &str, at: DateTime<Utc>) {
        Arc::make_mut(&mut self.deleted_projects)
            .insert(project.to_string(), at.timestamp_millis());
    }

    /// Whether spans of `project` written at `written_at_ms` belong to a
    /// deletion of the project (were written before it).
    pub fn is_deleted_before(&self, project: &str, written_at_ms: i64) -> bool {
        self.deleted_projects
            .get(project)
            .is_some_and(|deleted| written_at_ms <= *deleted)
    }

    /// Project deletions (project, deletion time in ms).
    pub fn deleted_projects(&self) -> &BTreeMap<String, i64> {
        &self.deleted_projects
    }

    /// Get immutable reference to segments
    pub fn segments(&self) -> &[SegmentEntry] {
        &self.segments
    }

    /// Get mutable access to segments (COW - clones only if shared)
    fn segments_mut(&mut self) -> &mut Vec<SegmentEntry> {
        Arc::make_mut(&mut self.segments)
    }

    /// Add a segment and update indexes
    pub fn add_segment(&mut self, entry: SegmentEntry) {
        let idx = self.segments.len();

        // Update project index
        for project in &entry.projects {
            self.project_index
                .entry(project.clone())
                .or_default()
                .push(idx);
        }

        // Update time index
        self.time_index
            .entry(entry.min_timestamp.timestamp_millis())
            .or_default()
            .push(idx);

        // Add segment (COW)
        self.segments_mut().push(entry);
    }

    /// Add multiple segments and update indexes
    pub fn add_segments(&mut self, entries: Vec<SegmentEntry>) {
        for entry in entries {
            self.add_segment(entry);
        }
    }

    /// Mutable access to entries (call [`Manifest::rebuild_indexes`] after
    /// changing projects or timestamps; `commit_edit` does this).
    pub fn entries_mut(&mut self) -> &mut Vec<SegmentEntry> {
        self.segments_mut()
    }

    /// Remove segments by ID and rebuild indexes
    pub fn remove_segments_by_id(&mut self, ids: &[SegmentId]) {
        self.segments_mut().retain(|s| !ids.contains(&s.id));
        self.rebuild_indexes();
    }

    /// Rebuild secondary indexes from segments
    pub fn rebuild_indexes(&mut self) {
        self.project_index.clear();
        self.time_index.clear();

        for (idx, segment) in self.segments.iter().enumerate() {
            // Project index
            for project in &segment.projects {
                self.project_index
                    .entry(project.clone())
                    .or_default()
                    .push(idx);
            }

            // Time index
            self.time_index
                .entry(segment.min_timestamp.timestamp_millis())
                .or_default()
                .push(idx);
        }
    }

    /// Get the storage key for a manifest version
    pub fn version_key(version: u64) -> String {
        format!("manifests/v{:010}.manifest", version)
    }

    /// Get the storage key for the CURRENT pointer
    pub fn current_key() -> String {
        "manifests/CURRENT".to_string()
    }

    /// Get total span count across all segments
    pub fn total_span_count(&self) -> usize {
        self.segments().iter().map(|s| s.span_count).sum()
    }

    /// Get total size in bytes across all segments
    pub fn total_size_bytes(&self) -> usize {
        self.segments().iter().map(|s| s.size_bytes).sum()
    }

    /// Get number of segments
    pub fn segment_count(&self) -> usize {
        self.segments.len()
    }

    /// Find segment entry by ID
    pub fn find_segment(&self, id: SegmentId) -> Option<&SegmentEntry> {
        self.segments.iter().find(|s| s.id == id)
    }

    /// Get segments that may contain data in a time range
    ///
    /// Uses time_index for efficient lookups - O(log n + k) where k is result size
    pub fn segments_in_range(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Vec<&SegmentEntry> {
        let start_ms = start.timestamp_millis();
        let end_ms = end.timestamp_millis();

        // Use time index to find candidate segments
        // We need segments where min_timestamp <= end AND max_timestamp >= start
        let mut seen = std::collections::HashSet::new();
        let mut results = Vec::new();

        // Get all segments with min_timestamp <= end_ms
        for (_, indices) in self.time_index.range(..=end_ms) {
            for &idx in indices {
                if seen.insert(idx) {
                    if let Some(segment) = self.segments.get(idx) {
                        // Final check: max_timestamp >= start
                        if segment.max_timestamp.timestamp_millis() >= start_ms {
                            results.push(segment);
                        }
                    }
                }
            }
        }

        results
    }

    /// Get segments for a specific project - O(1) lookup via index
    pub fn segments_for_project(&self, project: &str) -> Vec<&SegmentEntry> {
        self.project_index
            .get(project)
            .map(|indices| {
                indices
                    .iter()
                    .filter_map(|&idx| self.segments.get(idx))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Serialize manifest to rkyv bytes (always format v4)
    pub fn serialize(&self) -> Result<Vec<u8>> {
        let ns = |t: &DateTime<Utc>| {
            t.timestamp_nanos_opt()
                .unwrap_or_else(|| t.timestamp_millis().saturating_mul(1_000_000))
        };
        let wire = WireManifestV4 {
            format_version: MANIFEST_FORMAT_VERSION,
            version: self.version,
            created_at_ms: self.created_at.timestamp_millis(),
            segments: self
                .segments()
                .iter()
                .map(|s| WireSegmentEntryV4 {
                    id: s.id.to_string(),
                    storage_key: s.storage_key.clone(),
                    created_at_ms: s.created_at.timestamp_millis(),
                    span_count: s.span_count as u64,
                    min_timestamp_ns: ns(&s.min_timestamp),
                    max_timestamp_ns: ns(&s.max_timestamp),
                    size_bytes: s.size_bytes as u64,
                    projects: s.projects.clone(),
                    checksum: s.checksum.clone(),
                    tier: s.tier.as_u8(),
                    stats_json: EntryStats::to_json(&s.stats),
                    footer: s.footer_checksum.map(|f| f.encode()).unwrap_or_default(),
                    attr_stats: s
                        .stats
                        .as_ref()
                        .map(|st| st.attribute_values.iter().map(|a| a.to_wire()).collect())
                        .unwrap_or_default(),
                })
                .collect(),
            deleted_projects: self
                .deleted_projects
                .iter()
                .map(|(project, at)| crate::wire::WireProjectDeletion {
                    project: project.clone(),
                    deleted_at_ms: *at,
                })
                .collect(),
            wal_files: self
                .wal_files
                .iter()
                .map(|(file, at)| crate::wire::WireWalFileRecord {
                    file: *file,
                    committed_at_ms: *at,
                })
                .collect(),
        };
        wire.to_bytes().map_err(Error::Serialization)
    }

    /// Serialize in the v3 layout (tests and fixtures only).
    #[doc(hidden)]
    pub fn serialize_v3(&self) -> Result<Vec<u8>> {
        let ns = |t: &DateTime<Utc>| {
            t.timestamp_nanos_opt()
                .unwrap_or_else(|| t.timestamp_millis().saturating_mul(1_000_000))
        };
        let wire = WireManifestV3 {
            format_version: MANIFEST_FORMAT_VERSION_V3,
            version: self.version,
            created_at_ms: self.created_at.timestamp_millis(),
            segments: self
                .segments()
                .iter()
                .map(|s| WireSegmentEntryV3 {
                    id: s.id.to_string(),
                    storage_key: s.storage_key.clone(),
                    created_at_ms: s.created_at.timestamp_millis(),
                    span_count: s.span_count as u64,
                    min_timestamp_ns: ns(&s.min_timestamp),
                    max_timestamp_ns: ns(&s.max_timestamp),
                    size_bytes: s.size_bytes as u64,
                    projects: s.projects.clone(),
                    checksum: s.checksum.clone(),
                    tier: s.tier.as_u8(),
                    stats_json: EntryStats::to_json(&s.stats),
                })
                .collect(),
        };
        wire.to_bytes().map_err(Error::Serialization)
    }

    /// Serialize in the v2 layout (tests and fixtures only).
    #[doc(hidden)]
    pub fn serialize_v2(&self) -> Result<Vec<u8>> {
        let ns = |t: &DateTime<Utc>| {
            t.timestamp_nanos_opt()
                .unwrap_or_else(|| t.timestamp_millis().saturating_mul(1_000_000))
        };
        let wire_segments: Vec<WireSegmentEntryV2> = self
            .segments()
            .iter()
            .map(|s| WireSegmentEntryV2 {
                id: s.id.to_string(),
                storage_key: s.storage_key.clone(),
                created_at_ms: s.created_at.timestamp_millis(),
                span_count: s.span_count as u32,
                min_timestamp_ns: ns(&s.min_timestamp),
                max_timestamp_ns: ns(&s.max_timestamp),
                size_bytes: s.size_bytes as u64,
                projects: s.projects.clone(),
                checksum: s.checksum.clone(),
                tier: s.tier.as_u8(),
            })
            .collect();

        let wire = WireManifestV2 {
            format_version: MANIFEST_FORMAT_VERSION_V2,
            version: self.version,
            created_at_ms: self.created_at.timestamp_millis(),
            segments: wire_segments,
        };

        wire.to_bytes().map_err(Error::Serialization)
    }

    /// Serialize in the legacy v1 layout (tests and fixtures only).
    #[doc(hidden)]
    pub fn serialize_v1(&self) -> Result<Vec<u8>> {
        let wire = WireManifest {
            format_version: LEGACY_MANIFEST_FORMAT_VERSION,
            version: self.version,
            created_at_ms: self.created_at.timestamp_millis(),
            segments: self
                .segments()
                .iter()
                .map(|s| WireSegmentEntry {
                    id: s.id.to_string(),
                    storage_key: s.storage_key.clone(),
                    created_at_ms: s.created_at.timestamp_millis(),
                    span_count: s.span_count as u32,
                    min_timestamp_ms: s.min_timestamp.timestamp_millis(),
                    max_timestamp_ms: s.max_timestamp.timestamp_millis(),
                    size_bytes: s.size_bytes as u64,
                    projects: s.projects.clone(),
                    checksum: s.checksum.clone(),
                })
                .collect(),
        };
        wire.to_bytes().map_err(Error::Serialization)
    }

    /// Deserialize manifest from rkyv bytes (format v2, or legacy v1)
    pub fn deserialize(data: &[u8]) -> Result<Self> {
        let ms = |v: i64| {
            Utc.timestamp_millis_opt(v)
                .single()
                .unwrap_or_else(Utc::now)
        };
        let parse_id = |id: &str| {
            id.parse::<uuid::Uuid>()
                .map(SegmentId::from_uuid)
                .unwrap_or_else(|_| SegmentId::new())
        };

        if let Ok(wire) = WireManifestV4::from_bytes(data) {
            if wire.format_version == MANIFEST_FORMAT_VERSION {
                let segments: Vec<SegmentEntry> = wire
                    .segments
                    .into_iter()
                    .map(|ws| {
                        let mut stats = EntryStats::from_json(&ws.stats_json);
                        if let Some(st) = stats.as_mut() {
                            st.attribute_values = ws
                                .attr_stats
                                .into_iter()
                                .map(crate::attr_stats::AttrValueStats::from_wire)
                                .collect();
                        }
                        SegmentEntry {
                            id: parse_id(&ws.id),
                            storage_key: ws.storage_key,
                            created_at: ms(ws.created_at_ms),
                            span_count: ws.span_count as usize,
                            min_timestamp: Utc.timestamp_nanos(ws.min_timestamp_ns),
                            max_timestamp: Utc.timestamp_nanos(ws.max_timestamp_ns),
                            size_bytes: ws.size_bytes as usize,
                            projects: ws.projects,
                            checksum: ws.checksum,
                            tier: StorageTier::from_u8(ws.tier),
                            stats,
                            footer_checksum: crate::integrity::FooterChecksum::decode(&ws.footer),
                        }
                    })
                    .collect();
                let mut manifest = Self::from_parts(
                    wire.format_version,
                    wire.version,
                    ms(wire.created_at_ms),
                    segments,
                );
                manifest.deleted_projects = Arc::new(
                    wire.deleted_projects
                        .into_iter()
                        .map(|d| (d.project, d.deleted_at_ms))
                        .collect(),
                );
                manifest.wal_files = Arc::new(
                    wire.wal_files
                        .into_iter()
                        .map(|w| (w.file, w.committed_at_ms))
                        .collect(),
                );
                return Ok(manifest);
            }
        }

        if let Ok(wire) = WireManifestV3::from_bytes(data) {
            if wire.format_version == MANIFEST_FORMAT_VERSION_V3 {
                let segments: Vec<SegmentEntry> = wire
                    .segments
                    .into_iter()
                    .map(|ws| SegmentEntry {
                        id: parse_id(&ws.id),
                        storage_key: ws.storage_key,
                        created_at: ms(ws.created_at_ms),
                        span_count: ws.span_count as usize,
                        min_timestamp: Utc.timestamp_nanos(ws.min_timestamp_ns),
                        max_timestamp: Utc.timestamp_nanos(ws.max_timestamp_ns),
                        size_bytes: ws.size_bytes as usize,
                        projects: ws.projects,
                        checksum: ws.checksum,
                        tier: StorageTier::from_u8(ws.tier),
                        stats: EntryStats::from_json(&ws.stats_json),
                        footer_checksum: None,
                    })
                    .collect();
                return Ok(Self::from_parts(
                    wire.format_version,
                    wire.version,
                    ms(wire.created_at_ms),
                    segments,
                ));
            }
        }

        let (format_version, version, created_at_ms, segments) =
            match WireManifestV2::from_bytes(data) {
                Ok(wire) if wire.format_version == MANIFEST_FORMAT_VERSION_V2 => {
                    let segments: Vec<SegmentEntry> = wire
                        .segments
                        .into_iter()
                        .map(|ws| SegmentEntry {
                            id: parse_id(&ws.id),
                            storage_key: ws.storage_key,
                            created_at: ms(ws.created_at_ms),
                            span_count: ws.span_count as usize,
                            min_timestamp: Utc.timestamp_nanos(ws.min_timestamp_ns),
                            max_timestamp: Utc.timestamp_nanos(ws.max_timestamp_ns),
                            size_bytes: ws.size_bytes as usize,
                            projects: ws.projects,
                            checksum: ws.checksum,
                            tier: StorageTier::from_u8(ws.tier),
                            stats: None,
                            footer_checksum: None,
                        })
                        .collect();
                    (
                        wire.format_version,
                        wire.version,
                        wire.created_at_ms,
                        segments,
                    )
                }
                _ => {
                    let wire = WireManifest::from_bytes(data).map_err(Error::Serialization)?;
                    if wire.format_version != LEGACY_MANIFEST_FORMAT_VERSION {
                        return Err(Error::Serialization(format!(
                            "unsupported manifest version: expected {}, {}, {} or {}, got {}",
                            MANIFEST_FORMAT_VERSION,
                            MANIFEST_FORMAT_VERSION_V3,
                            MANIFEST_FORMAT_VERSION_V2,
                            LEGACY_MANIFEST_FORMAT_VERSION,
                            wire.format_version
                        )));
                    }
                    let segments: Vec<SegmentEntry> = wire
                        .segments
                        .into_iter()
                        .map(|ws| SegmentEntry {
                            id: parse_id(&ws.id),
                            storage_key: ws.storage_key,
                            created_at: ms(ws.created_at_ms),
                            span_count: ws.span_count as usize,
                            min_timestamp: ms(ws.min_timestamp_ms),
                            // v1 stored milliseconds: round the upper bound up so
                            // time pruning never drops sub-millisecond data.
                            max_timestamp: ms(ws.max_timestamp_ms)
                                + chrono::Duration::nanoseconds(999_999),
                            size_bytes: ws.size_bytes as usize,
                            projects: ws.projects,
                            checksum: ws.checksum,
                            tier: StorageTier::Hot,
                            stats: None,
                            footer_checksum: None,
                        })
                        .collect();
                    (
                        wire.format_version,
                        wire.version,
                        wire.created_at_ms,
                        segments,
                    )
                }
            };

        Ok(Self::from_parts(
            format_version,
            version,
            ms(created_at_ms),
            segments,
        ))
    }

    fn from_parts(
        format_version: u32,
        version: u64,
        created_at: DateTime<Utc>,
        segments: Vec<SegmentEntry>,
    ) -> Self {
        let mut manifest = Self {
            format_version,
            version,
            created_at,
            segments: Arc::new(segments),
            project_index: HashMap::new(),
            time_index: BTreeMap::new(),
            deleted_projects: Arc::new(BTreeMap::new()),
            wal_files: Arc::new(BTreeMap::new()),
        };
        // Rebuild secondary indexes after deserialization
        manifest.rebuild_indexes();
        manifest
    }
}

/// Fewest manifest versions `cleanup_old_versions` and
/// [`ManifestManager::prune_versions`] keep.
pub const MIN_KEPT_VERSIONS: usize = 16;

/// Which old manifest versions [`ManifestManager::prune_versions`] keeps.
///
/// Every commit writes a whole new `manifests/v{N}.manifest`, and nothing
/// else ever reads a version older than the newest: readers load the newest
/// version once and work from memory, and writers only need the newest to
/// commit. So old versions are kept only as a safety margin for a reader
/// or a lagging writer that is between finding a version and opening it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestRetention {
    /// Keep at least this many of the newest versions (never fewer than
    /// [`MIN_KEPT_VERSIONS`]).
    pub keep_versions: usize,
    /// Keep every version written less than this long ago, however many.
    pub keep_newer_than: chrono::Duration,
}

impl Default for ManifestRetention {
    fn default() -> Self {
        Self {
            keep_versions: 32,
            keep_newer_than: chrono::Duration::minutes(10),
        }
    }
}

/// What [`ManifestManager::prune_versions`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestPruneReport {
    /// Versions in storage before pruning.
    pub versions_before: usize,
    /// Versions deleted.
    pub deleted: usize,
    /// Oldest and newest version deleted.
    pub deleted_range: Option<(u64, u64)>,
    /// Versions old enough by count but kept because their age was
    /// unknown or within `keep_newer_than`.
    pub kept_for_age: usize,
    /// Deletions that failed (they are retried on the next run).
    pub errors: usize,
}

/// A missing object (backends report it as `SegmentNotFound` or as an I/O
/// "not found").
fn is_not_found(e: &Error) -> bool {
    match e {
        Error::SegmentNotFound { .. } => true,
        Error::IoError(io) => io.kind() == std::io::ErrorKind::NotFound,
        _ => false,
    }
}

/// How often a commit retries after losing the race for a version.
const MAX_COMMIT_ATTEMPTS: usize = 64;

/// Fail with [`Error::Conflict`] unless every id is in the manifest.
pub fn require_present(manifest: &Manifest, ids: &[SegmentId]) -> Result<()> {
    if let Some(missing) = ids.iter().find(|id| manifest.find_segment(**id).is_none()) {
        return Err(Error::Conflict {
            reason: format!("segment {} is no longer in the manifest", missing),
        });
    }
    Ok(())
}

/// Manages manifest operations with atomic commits
pub struct ManifestManager {
    storage: Arc<dyn ObjectStorage>,
    current: tokio::sync::RwLock<Manifest>,
}

impl ManifestManager {
    /// Create a new manifest manager, loading the latest manifest from storage
    pub async fn new(storage: Arc<dyn ObjectStorage>) -> Result<Self> {
        let manifest = Self::load_latest(&*storage).await?;
        Ok(Self {
            storage,
            current: tokio::sync::RwLock::new(manifest),
        })
    }

    /// Load the latest committed manifest from storage.
    ///
    /// A version is committed once its `manifests/v{N}.manifest` object
    /// exists (written with a create-if-absent, see [`Self::try_commit_edit`]);
    /// `CURRENT` is only a hint that may lag behind, so the newest version is
    /// found by probing forward from it.
    async fn load_latest(storage: &dyn ObjectStorage) -> Result<Manifest> {
        let mut version = Self::current_hint(storage).await?;
        while storage.exists(&Manifest::version_key(version + 1)).await? {
            version += 1;
        }
        if version == 0 {
            return Ok(Manifest::new());
        }
        match storage.get(&Manifest::version_key(version)).await {
            Ok(data) => Manifest::deserialize(&data),
            Err(Error::SegmentNotFound { .. }) => {
                // The hinted version was cleaned up: use the newest one left.
                let newest = Self::list_versions_in(storage).await?.into_iter().max();
                match newest {
                    Some(v) => {
                        Manifest::deserialize(&storage.get(&Manifest::version_key(v)).await?)
                    }
                    None => Ok(Manifest::new()),
                }
            }
            Err(e) => Err(e),
        }
    }

    /// The version `CURRENT` points to (0 if none).
    async fn current_hint(storage: &dyn ObjectStorage) -> Result<u64> {
        match storage.get(&Manifest::current_key()).await {
            Ok(current_data) => {
                let version_str = String::from_utf8(current_data.to_vec())
                    .map_err(|e| Error::Serialization(e.to_string()))?;
                version_str
                    .trim()
                    .parse::<u64>()
                    .map_err(|e| Error::Serialization(e.to_string()))
            }
            Err(Error::SegmentNotFound { .. }) => Ok(0),
            Err(e) => Err(e),
        }
    }

    /// Get a read lock on the current manifest
    pub async fn current(&self) -> tokio::sync::RwLockReadGuard<'_, Manifest> {
        self.current.read().await
    }

    /// Commit a new segment atomically.
    pub async fn commit_segment(&self, entry: SegmentEntry) -> Result<u64> {
        self.commit_with(|m| {
            m.add_segment(entry.clone());
            Ok(())
        })
        .await
    }

    /// Commit multiple segments atomically.
    pub async fn commit_segments(&self, entries: Vec<SegmentEntry>) -> Result<u64> {
        if entries.is_empty() {
            return Ok(self.current.read().await.version);
        }
        self.commit_with(|m| {
            m.add_segments(entries.clone());
            Ok(())
        })
        .await
    }

    /// Remove segments from the manifest (for compaction/deletion)
    pub async fn remove_segments(&self, segment_ids: &[SegmentId]) -> Result<u64> {
        if segment_ids.is_empty() {
            return Ok(self.current.read().await.version);
        }
        self.commit_with(|m| {
            m.remove_segments_by_id(segment_ids);
            Ok(())
        })
        .await
    }

    /// Atomic compaction commit: add new segment and remove old ones in a single version
    ///
    /// Fails with [`Error::Conflict`] (committing nothing) if any source
    /// segment is no longer in the manifest, e.g. removed by retention.
    pub async fn commit_compaction(
        &self,
        new_segment: SegmentEntry,
        removed_segment_ids: Vec<SegmentId>,
    ) -> Result<u64> {
        self.commit_with(|m| {
            require_present(m, &removed_segment_ids)?;
            m.remove_segments_by_id(&removed_segment_ids);
            m.add_segment(new_segment.clone());
            Ok(())
        })
        .await
    }

    /// Apply an arbitrary edit atomically as one new manifest version.
    ///
    /// Used by retention (tier changes, removals), project deletion and
    /// migration (replace entries). Returns the new version. The edit may run
    /// more than once: if another writer commits first, it is applied again
    /// to the newer manifest (see [`Self::try_commit_edit`]).
    pub async fn commit_edit<F>(&self, mut edit: F) -> Result<u64>
    where
        F: FnMut(&mut Manifest),
    {
        self.try_commit_edit(|m| {
            edit(m);
            Ok(())
        })
        .await
    }

    /// Like [`Self::commit_edit`], but the edit can refuse (for example
    /// because an entry it depends on was removed concurrently); its error is
    /// returned and nothing is committed.
    ///
    /// Commits are optimistic and safe with any number of writers, in this
    /// process or others: version `N + 1` is created with
    /// [`ObjectStorage::put_if_absent`], so exactly one writer wins it. A
    /// writer that loses reloads the newest manifest and applies its edit
    /// again, so no commit is ever lost or overwritten.
    pub async fn try_commit_edit<F>(&self, mut edit: F) -> Result<u64>
    where
        F: FnMut(&mut Manifest) -> Result<()>,
    {
        self.commit_with(|m| {
            edit(m)?;
            m.rebuild_indexes();
            Ok(())
        })
        .await
    }

    async fn commit_with<F>(&self, mut edit: F) -> Result<u64>
    where
        F: FnMut(&mut Manifest) -> Result<()>,
    {
        let mut manifest = self.current.write().await;
        // A long-lived manager may be far behind other writers; versions that
        // old can already be cleaned up (so creating one would "succeed"), so
        // catch up first. `CURRENT` lags the newest version by at most the
        // commits in flight, far less than the versions cleanup keeps.
        if Self::current_hint(&*self.storage).await? > manifest.version {
            *manifest = Self::load_latest(&*self.storage).await?;
        }
        for _ in 0..MAX_COMMIT_ATTEMPTS {
            let new_version = manifest.version + 1;
            let mut new_manifest = manifest.clone();
            new_manifest.version = new_version;
            new_manifest.created_at = Utc::now();
            edit(&mut new_manifest)?;

            let manifest_data = new_manifest.serialize()?;
            let created = self
                .storage
                .put_if_absent(
                    &Manifest::version_key(new_version),
                    bytes::Bytes::from(manifest_data),
                )
                .await?;
            if created {
                // The version object is the commit point; CURRENT is a hint
                // for readers (they probe forward from it).
                self.storage
                    .put(
                        &Manifest::current_key(),
                        bytes::Bytes::from(new_version.to_string()),
                    )
                    .await?;
                *manifest = new_manifest;
                return Ok(new_version);
            }
            // Another writer committed this version: start from its state.
            *manifest = Self::load_latest(&*self.storage).await?;
        }
        Err(Error::Conflict {
            reason: format!(
                "manifest commit lost {} races in a row to other writers",
                MAX_COMMIT_ATTEMPTS
            ),
        })
    }

    /// Reload the manifest from storage (picks up commits by other processes).
    pub async fn reload(&self) -> Result<()> {
        let latest = Self::load_latest(&*self.storage).await?;
        *self.current.write().await = latest;
        Ok(())
    }

    /// List all manifest versions (for debugging/cleanup)
    pub async fn list_versions(&self) -> Result<Vec<u64>> {
        Self::list_versions_in(&*self.storage).await
    }

    async fn list_versions_in(storage: &dyn ObjectStorage) -> Result<Vec<u64>> {
        let keys = storage.list("manifests/v").await?;
        let mut versions = Vec::new();

        for key in keys {
            if let Some(version_str) = key
                .strip_prefix("manifests/v")
                .and_then(|s| s.strip_suffix(".manifest"))
            {
                if let Ok(version) = version_str.parse::<u64>() {
                    versions.push(version);
                }
            }
        }

        versions.sort();
        Ok(versions)
    }

    /// Delete manifest versions that `retention` doesn't keep.
    ///
    /// Never deletes the newest version, the version `CURRENT` points to or
    /// anything newer, the newest `keep_versions`, or a version written less
    /// than `keep_newer_than` before `now`. A version whose write time the
    /// backend doesn't record is kept. Versions are created in order (each
    /// with a create-if-absent after the previous one exists), so the write
    /// times rise with the version: the newest candidate that is old enough
    /// is found from the top, and it and everything below it are deleted,
    /// oldest first, so an interrupted run leaves a contiguous tail.
    ///
    /// Safe to run from several processes at once (a version already
    /// deleted by another counts as done).
    pub async fn prune_versions(
        &self,
        retention: &ManifestRetention,
        now: DateTime<Utc>,
    ) -> Result<ManifestPruneReport> {
        let versions = self.list_versions().await?;
        let mut report = ManifestPruneReport {
            versions_before: versions.len(),
            ..Default::default()
        };
        let keep = retention.keep_versions.max(MIN_KEPT_VERSIONS);
        if versions.len() <= keep {
            return Ok(report);
        }
        let newest = *versions.last().expect("non-empty");
        let hint = Self::current_hint(&*self.storage).await?;
        let in_memory = self.current.read().await.version;
        // Nothing at or above this is ever deleted. The in-memory version
        // only matters when this manager is behind (it can then catch up).
        let floor = newest.min(hint.max(1)).min(in_memory.max(1));
        let candidates: Vec<u64> = versions[..versions.len() - keep]
            .iter()
            .copied()
            .filter(|v| *v < floor)
            .collect();
        let cutoff = now - retention.keep_newer_than;
        let mut old_enough = None;
        for (i, v) in candidates.iter().enumerate().rev() {
            match self.storage.last_modified(&Manifest::version_key(*v)).await {
                Ok(Some(at)) if at <= cutoff => {
                    old_enough = Some(i);
                    break;
                }
                Ok(_) => report.kept_for_age += 1,
                // Deleted meanwhile by another pruner: whatever is below
                // is older still, so let the deletes below sort it out.
                Err(e) if is_not_found(&e) => {
                    old_enough = Some(i);
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        let Some(last) = old_enough else {
            return Ok(report);
        };
        fn deleted(report: &mut ManifestPruneReport, v: u64) {
            report.deleted += 1;
            report.deleted_range = Some(match report.deleted_range {
                Some((lo, _)) => (lo, v),
                None => (v, v),
            });
        }
        for v in &candidates[..=last] {
            match self.storage.delete(&Manifest::version_key(*v)).await {
                Ok(()) => deleted(&mut report, *v),
                Err(e) if is_not_found(&e) => deleted(&mut report, *v),
                Err(e) => {
                    tracing::warn!(version = v, error = %e, "deleting an old manifest version failed");
                    report.errors += 1;
                }
            }
        }
        Ok(report)
    }

    /// Clean up old manifest versions, keeping only the last N
    ///
    /// At least [`MIN_KEPT_VERSIONS`] are kept whatever `keep_count` says:
    /// commits detect lagging writers through `CURRENT`, which may trail the
    /// newest version by the commits in flight.
    pub async fn cleanup_old_versions(&self, keep_count: usize) -> Result<usize> {
        let keep_count = keep_count.max(MIN_KEPT_VERSIONS);
        let versions = self.list_versions().await?;

        if versions.len() <= keep_count {
            return Ok(0);
        }

        let to_delete = &versions[..versions.len() - keep_count];
        let mut deleted = 0;

        for version in to_delete {
            let key = Manifest::version_key(*version);
            if self.storage.delete(&key).await.is_ok() {
                deleted += 1;
            }
        }

        Ok(deleted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::MemoryBackend;

    fn create_test_entry(id: SegmentId) -> SegmentEntry {
        SegmentEntry {
            id,
            storage_key: format!("segments/test/{}.seg", id),
            created_at: Utc::now(),
            span_count: 100,
            min_timestamp: Utc::now(),
            max_timestamp: Utc::now(),
            size_bytes: 1024,
            projects: vec!["test-project".to_string()],
            checksum: "abc123".to_string(),
            tier: StorageTier::Hot,
            stats: None,
            footer_checksum: None,
        }
    }

    #[test]
    fn test_manifest_v3_stats_roundtrip_and_v2_still_reads() {
        use lmql_core::{Resource, Span};
        let spans = vec![
            Span::new("a", "p")
                .with_resource(Resource::new().with_attribute("service.name", "svc"))
                .with_attribute("gen_ai.request.model", "gpt-4o"),
            Span::new("b", "p").with_error("boom"),
        ];
        let segment = crate::segment::Segment::new(spans);
        let entry = SegmentEntry::for_segment_sized(&segment, "segments/x.vortex", 10);
        let stats = entry.stats.clone().unwrap();
        assert_eq!(stats.services, Some(vec!["svc".to_string()]));
        assert_eq!(stats.names, Some(vec!["a".to_string(), "b".to_string()]));
        assert_eq!(stats.request_models, Some(vec!["gpt-4o".to_string()]));
        assert_eq!(stats.status_mask, Some(0b101));

        let mut m = Manifest::new();
        m.add_segment(entry);
        let back = Manifest::deserialize(&m.serialize().unwrap()).unwrap();
        assert_eq!(back.format_version, MANIFEST_FORMAT_VERSION);
        assert_eq!(back.segments()[0].stats, Some(stats));

        let v2 = Manifest::deserialize(&m.serialize_v2().unwrap()).unwrap();
        assert_eq!(v2.format_version, MANIFEST_FORMAT_VERSION_V2);
        assert_eq!(v2.segments()[0].stats, None);
        assert_eq!(v2.segments()[0].storage_key, "segments/x.vortex");
    }

    #[test]
    fn test_manifest_reads_from_unaligned_bytes() {
        // Object storage responses are byte slices at arbitrary addresses.
        let mut m = Manifest::new();
        let segment = crate::segment::Segment::new(vec![lmql_core::Span::new("op", "p")]);
        let data = segment.serialize().unwrap();
        m.add_segment(SegmentEntry::for_segment(
            &segment,
            "segments/x.vortex",
            &data,
        ));
        let at = Utc.timestamp_millis_opt(1_700_000_000_000).unwrap();
        m.delete_project_spans_before("gone", at);
        let back = Manifest::deserialize(&m.serialize().unwrap()).unwrap();
        assert!(back.is_deleted_before("gone", at.timestamp_millis()));
        assert!(!back.is_deleted_before("gone", at.timestamp_millis() + 1));
        assert!(!back.is_deleted_before("p", 0));
        m.record_wal_files(&[7], Utc::now() - chrono::Duration::hours(25));
        m.record_wal_files(&[9], Utc::now());
        let back = Manifest::deserialize(&m.serialize().unwrap()).unwrap();
        assert!(back.wal_file_committed(9));
        assert!(!back.wal_file_committed(7), "forgotten after a day");
        for bytes in [m.serialize().unwrap(), m.serialize_v3().unwrap()] {
            let mut shifted = vec![0u8; bytes.len() + 1];
            shifted[1..].copy_from_slice(&bytes);
            let back = Manifest::deserialize(&shifted[1..]).unwrap();
            assert_eq!(back.segment_count(), 1);
        }
    }

    #[test]
    fn test_manifest_v4_footer_and_attribute_values_and_v3_still_reads() {
        use lmql_core::Span;
        let spans: Vec<Span> = (0..50)
            .map(|i| {
                Span::new("op", "p")
                    .with_attribute("tier", format!("t{}", i % 3))
                    .with_attribute("n", i as i64)
            })
            .collect();
        let segment = crate::segment::Segment::new(spans);
        let data = segment.serialize().unwrap();
        let entry = SegmentEntry::for_segment(&segment, "segments/x.vortex", &data);
        let footer = entry
            .footer_checksum
            .expect("v2 files get a footer checksum");
        assert_eq!(footer.offset + footer.len, data.len() as u64);
        let stats = entry.stats.clone().unwrap();
        assert!(stats.attribute_values.iter().any(|a| a.key == "tier"));
        assert!(stats
            .attribute_values
            .iter()
            .any(|a| a.key == "n" && a.int_max == 49));

        let mut m = Manifest::new();
        m.add_segment(entry);
        let back = Manifest::deserialize(&m.serialize().unwrap()).unwrap();
        assert_eq!(back.format_version, MANIFEST_FORMAT_VERSION);
        assert_eq!(back.segments()[0].footer_checksum, Some(footer));
        assert_eq!(back.segments()[0].stats, Some(stats.clone()));

        // v3: same statistics minus the value statistics, no footer.
        let v3 = Manifest::deserialize(&m.serialize_v3().unwrap()).unwrap();
        assert_eq!(v3.format_version, MANIFEST_FORMAT_VERSION_V3);
        assert_eq!(v3.segments()[0].footer_checksum, None);
        let v3_stats = v3.segments()[0].stats.clone().unwrap();
        assert!(v3_stats.attribute_values.is_empty());
        assert_eq!(v3_stats.names, stats.names);
    }

    #[test]
    fn test_manifest_v2_roundtrip_with_tier() {
        let mut m = Manifest::new();
        let mut archived = create_test_entry(SegmentId::new());
        archived.tier = StorageTier::Archive;
        archived.min_timestamp = Utc.timestamp_nanos(1_700_000_000_000_000_123);
        m.add_segment(create_test_entry(SegmentId::new()));
        m.add_segment(archived.clone());
        let back = Manifest::deserialize(&m.serialize().unwrap()).unwrap();
        assert_eq!(back.format_version, MANIFEST_FORMAT_VERSION);
        assert_eq!(back.segments()[0].tier, StorageTier::Hot);
        assert_eq!(back.segments()[1].tier, StorageTier::Archive);
        assert_eq!(back.segments()[1].min_timestamp, archived.min_timestamp);
    }

    #[tokio::test]
    async fn test_v1_manifest_still_readable() {
        let storage = Arc::new(MemoryBackend::new());
        let mut m = Manifest::new();
        m.version = 7;
        let entry = create_test_entry(SegmentId::new());
        m.add_segment(entry.clone());
        storage
            .put(
                &Manifest::version_key(7),
                bytes::Bytes::from(m.serialize_v1().unwrap()),
            )
            .await
            .unwrap();
        storage
            .put(&Manifest::current_key(), bytes::Bytes::from("7"))
            .await
            .unwrap();

        let mgr = ManifestManager::new(storage.clone()).await.unwrap();
        {
            let cur = mgr.current().await;
            assert_eq!(cur.format_version, LEGACY_MANIFEST_FORMAT_VERSION);
            assert_eq!(cur.version, 7);
            assert_eq!(cur.segments().len(), 1);
            assert_eq!(cur.segments()[0].id, entry.id);
            assert_eq!(cur.segments()[0].tier, StorageTier::Hot);
        }
        // The next commit upgrades the manifest to v2.
        mgr.commit_edit(|m| m.entries_mut()[0].tier = StorageTier::Archive)
            .await
            .unwrap();
        let mgr2 = ManifestManager::new(storage).await.unwrap();
        let cur = mgr2.current().await;
        assert_eq!(cur.version, 8);
        assert_eq!(cur.segments()[0].tier, StorageTier::Archive);
    }

    #[test]
    fn test_manifest_serialization() {
        let mut manifest = Manifest::new();
        manifest.add_segment(create_test_entry(SegmentId::new()));

        let data = manifest.serialize().unwrap();
        let restored = Manifest::deserialize(&data).unwrap();

        assert_eq!(manifest.version, restored.version);
        assert_eq!(manifest.segment_count(), restored.segment_count());
    }

    #[test]
    fn test_version_key_format() {
        assert_eq!(Manifest::version_key(0), "manifests/v0000000000.manifest");
        assert_eq!(Manifest::version_key(1), "manifests/v0000000001.manifest");
        assert_eq!(
            Manifest::version_key(9999999999),
            "manifests/v9999999999.manifest"
        );
    }

    #[test]
    fn test_segments_in_range() {
        let mut manifest = Manifest::new();

        let now = Utc::now();
        let hour_ago = now - chrono::Duration::hours(1);
        let two_hours_ago = now - chrono::Duration::hours(2);

        let mut entry1 = create_test_entry(SegmentId::new());
        entry1.min_timestamp = two_hours_ago;
        entry1.max_timestamp = hour_ago;
        manifest.add_segment(entry1);

        let mut entry2 = create_test_entry(SegmentId::new());
        entry2.min_timestamp = hour_ago;
        entry2.max_timestamp = now;
        manifest.add_segment(entry2);

        // Query that covers both
        let results = manifest.segments_in_range(two_hours_ago, now);
        assert_eq!(results.len(), 2);

        // Query that covers only the newer segment
        let results = manifest.segments_in_range(now - chrono::Duration::minutes(30), now);
        assert_eq!(results.len(), 1);
    }

    #[tokio::test]
    async fn test_manifest_manager_empty() {
        let storage = Arc::new(MemoryBackend::new());
        let manager = ManifestManager::new(storage).await.unwrap();

        let manifest = manager.current().await;
        assert_eq!(manifest.version, 0);
        assert!(manifest.segments().is_empty());
    }

    /// Several managers (as in several processes) committing at once: every
    /// commit lands, none overwrites another.
    async fn concurrent_writers(storage: Arc<dyn ObjectStorage>) {
        let mut tasks = Vec::new();
        for _ in 0..4 {
            let mgr = Arc::new(ManifestManager::new(storage.clone()).await.unwrap());
            tasks.push(tokio::spawn(async move {
                let mut ids = Vec::new();
                for _ in 0..10 {
                    let id = SegmentId::new();
                    mgr.commit_segment(create_test_entry(id)).await.unwrap();
                    ids.push(id);
                }
                ids
            }));
        }
        let mut all = Vec::new();
        for t in tasks {
            all.extend(t.await.unwrap());
        }
        let reader = ManifestManager::new(storage).await.unwrap();
        let m = reader.current().await;
        assert_eq!(m.version, 40);
        for id in all {
            assert!(m.find_segment(id).is_some(), "commit of {} was lost", id);
        }
    }

    #[tokio::test]
    async fn manifest_commits_from_many_writers_memory() {
        concurrent_writers(Arc::new(MemoryBackend::new())).await;
    }

    #[tokio::test]
    async fn manifest_commits_from_many_writers_local_fs() {
        let dir = tempfile::TempDir::new().unwrap();
        concurrent_writers(Arc::new(
            crate::backend::LocalFsBackend::new(dir.path())
                .await
                .unwrap(),
        ))
        .await;
    }

    #[tokio::test]
    async fn stale_writer_catches_up_after_cleanup() {
        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let stale = ManifestManager::new(storage.clone()).await.unwrap();
        stale
            .commit_segment(create_test_entry(SegmentId::new()))
            .await
            .unwrap();
        let busy = ManifestManager::new(storage.clone()).await.unwrap();
        for _ in 0..40 {
            busy.commit_segment(create_test_entry(SegmentId::new()))
                .await
                .unwrap();
        }
        busy.cleanup_old_versions(1).await.unwrap();
        // Version 2 was cleaned up; the stale writer must not recreate it.
        stale
            .commit_segment(create_test_entry(SegmentId::new()))
            .await
            .unwrap();
        let m = ManifestManager::new(storage).await.unwrap();
        assert_eq!(m.current().await.version, 42);
        assert_eq!(m.current().await.segment_count(), 42);
    }

    /// A store with `n` committed versions, the first `aged` of them
    /// written an hour ago.
    async fn versions(n: usize, aged: u64) -> (Arc<MemoryBackend>, ManifestManager) {
        let backend = Arc::new(MemoryBackend::new());
        let storage: Arc<dyn ObjectStorage> = backend.clone();
        let m = ManifestManager::new(storage).await.unwrap();
        for _ in 0..n {
            m.commit_segment(create_test_entry(SegmentId::new()))
                .await
                .unwrap();
        }
        let hour_ago = Utc::now() - chrono::Duration::hours(1);
        for v in 1..=aged {
            backend.set_last_modified(&Manifest::version_key(v), hour_ago);
        }
        (backend, m)
    }

    #[tokio::test]
    async fn prune_keeps_the_newest_count_and_age() {
        let retention = ManifestRetention {
            keep_versions: 20,
            keep_newer_than: chrono::Duration::minutes(10),
        };
        // 100 versions, all recent: nothing goes (age floor).
        let (_, m) = versions(100, 0).await;
        let r = m.prune_versions(&retention, Utc::now()).await.unwrap();
        assert_eq!(r.deleted, 0);
        assert_eq!(m.list_versions().await.unwrap().len(), 100);

        // The first 70 are an hour old: those go, the 30 recent ones stay
        // (more than keep_versions, because they are within the age floor).
        let (_, m) = versions(100, 70).await;
        let r = m.prune_versions(&retention, Utc::now()).await.unwrap();
        assert_eq!(r.deleted, 70);
        assert_eq!(r.deleted_range, Some((1, 70)));
        assert_eq!(r.errors, 0);
        assert_eq!(
            m.list_versions().await.unwrap(),
            (71..=100).collect::<Vec<_>>()
        );

        // All old: only the newest keep_versions stay.
        let (_, m) = versions(100, 100).await;
        m.prune_versions(&retention, Utc::now()).await.unwrap();
        assert_eq!(
            m.list_versions().await.unwrap(),
            (81..=100).collect::<Vec<_>>()
        );
        // Idempotent.
        let again = m.prune_versions(&retention, Utc::now()).await.unwrap();
        assert_eq!(again.deleted, 0);

        // The store still opens at the newest version with every segment.
        let reopened = ManifestManager::new(m.storage.clone()).await.unwrap();
        assert_eq!(reopened.current().await.version, 100);
        assert_eq!(reopened.current().await.segment_count(), 100);
    }

    #[tokio::test]
    async fn prune_never_goes_below_the_minimum_or_the_current_pointer() {
        let (backend, m) = versions(50, 50).await;
        // keep_versions 0 still keeps MIN_KEPT_VERSIONS.
        let zero = ManifestRetention {
            keep_versions: 0,
            keep_newer_than: chrono::Duration::zero(),
        };
        m.prune_versions(&zero, Utc::now()).await.unwrap();
        assert_eq!(m.list_versions().await.unwrap().len(), MIN_KEPT_VERSIONS);

        // A CURRENT pointer that lags (a writer crashed before updating
        // it) protects the version it names and everything newer.
        let (backend2, m2) = versions(50, 50).await;
        backend2
            .put(&Manifest::current_key(), bytes::Bytes::from("10"))
            .await
            .unwrap();
        let r = m2.prune_versions(&zero, Utc::now()).await.unwrap();
        assert_eq!(r.deleted, 9);
        assert_eq!(m2.list_versions().await.unwrap().first(), Some(&10));
        let _ = backend;
    }

    #[tokio::test]
    async fn prune_keeps_versions_of_unknown_age() {
        // A backend that doesn't record write times keeps everything.
        struct NoTimes(MemoryBackend);
        #[async_trait::async_trait]
        impl ObjectStorage for NoTimes {
            async fn put(&self, k: &str, d: bytes::Bytes) -> Result<()> {
                self.0.put(k, d).await
            }
            async fn put_if_absent(&self, k: &str, d: bytes::Bytes) -> Result<bool> {
                self.0.put_if_absent(k, d).await
            }
            async fn get(&self, k: &str) -> Result<bytes::Bytes> {
                self.0.get(k).await
            }
            async fn delete(&self, k: &str) -> Result<()> {
                self.0.delete(k).await
            }
            async fn list(&self, p: &str) -> Result<Vec<String>> {
                self.0.list(p).await
            }
            async fn exists(&self, k: &str) -> Result<bool> {
                self.0.exists(k).await
            }
        }
        let storage: Arc<dyn ObjectStorage> = Arc::new(NoTimes(MemoryBackend::new()));
        let m = ManifestManager::new(storage).await.unwrap();
        for _ in 0..40 {
            m.commit_segment(create_test_entry(SegmentId::new()))
                .await
                .unwrap();
        }
        let r = m
            .prune_versions(
                &ManifestRetention::default(),
                Utc::now() + chrono::Duration::days(1),
            )
            .await
            .unwrap();
        assert_eq!(r.deleted, 0);
        assert_eq!(r.kept_for_age, 40 - 32);
    }

    #[tokio::test]
    async fn prune_on_local_fs_and_a_lagging_writer_still_commits() {
        let dir = tempfile::tempdir().unwrap();
        let storage: Arc<dyn ObjectStorage> = Arc::new(
            crate::backend::LocalFsBackend::new(dir.path())
                .await
                .unwrap(),
        );
        let stale = ManifestManager::new(storage.clone()).await.unwrap();
        stale
            .commit_segment(create_test_entry(SegmentId::new()))
            .await
            .unwrap();
        let busy = ManifestManager::new(storage.clone()).await.unwrap();
        for _ in 0..60 {
            busy.commit_segment(create_test_entry(SegmentId::new()))
                .await
                .unwrap();
        }
        let retention = ManifestRetention {
            keep_versions: 16,
            keep_newer_than: chrono::Duration::zero(),
        };
        // Run a second later so every file's write time is in the past.
        let later = Utc::now() + chrono::Duration::seconds(1);
        let r = busy.prune_versions(&retention, later).await.unwrap();
        assert_eq!(r.deleted, 61 - 16);
        // A manager that is behind (in memory at v1) deletes nothing.
        let r2 = stale.prune_versions(&retention, later).await.unwrap();
        assert_eq!(r2.deleted, 0);
        // The stale writer (in memory at v1) catches up instead of
        // recreating a deleted version.
        stale
            .commit_segment(create_test_entry(SegmentId::new()))
            .await
            .unwrap();
        let m = ManifestManager::new(storage).await.unwrap();
        assert_eq!(m.current().await.version, 62);
        assert_eq!(m.current().await.segment_count(), 62);
    }

    #[tokio::test]
    async fn compaction_commit_refuses_removed_inputs() {
        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let a = ManifestManager::new(storage.clone()).await.unwrap();
        let id = SegmentId::new();
        a.commit_segment(create_test_entry(id)).await.unwrap();
        let b = ManifestManager::new(storage.clone()).await.unwrap();
        b.remove_segments(&[id]).await.unwrap();
        let err = a
            .commit_compaction(create_test_entry(SegmentId::new()), vec![id])
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Conflict { .. }), "{}", err);
    }

    #[tokio::test]
    async fn test_manifest_commit_segment() {
        let storage = Arc::new(MemoryBackend::new());
        let manager = ManifestManager::new(storage.clone()).await.unwrap();

        let entry = create_test_entry(SegmentId::new());
        let new_version = manager.commit_segment(entry).await.unwrap();

        assert_eq!(new_version, 1);

        let manifest = manager.current().await;
        assert_eq!(manifest.version, 1);
        assert_eq!(manifest.segment_count(), 1);

        // Verify persistence
        let current_data = storage.get(&Manifest::current_key()).await.unwrap();
        let current_version: u64 = String::from_utf8(current_data.to_vec())
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(current_version, 1);
    }

    #[tokio::test]
    async fn test_manifest_recovery() {
        let storage = Arc::new(MemoryBackend::new());

        // Commit some segments
        {
            let manager = ManifestManager::new(storage.clone()).await.unwrap();
            manager
                .commit_segment(create_test_entry(SegmentId::new()))
                .await
                .unwrap();
            manager
                .commit_segment(create_test_entry(SegmentId::new()))
                .await
                .unwrap();
        }

        // Create new manager (simulating restart)
        let manager = ManifestManager::new(storage).await.unwrap();
        let manifest = manager.current().await;

        assert_eq!(manifest.version, 2);
        assert_eq!(manifest.segment_count(), 2);
    }

    #[tokio::test]
    async fn test_manifest_remove_segments() {
        let storage = Arc::new(MemoryBackend::new());
        let manager = ManifestManager::new(storage).await.unwrap();

        let id1 = SegmentId::new();
        let id2 = SegmentId::new();

        manager
            .commit_segment(create_test_entry(id1))
            .await
            .unwrap();
        manager
            .commit_segment(create_test_entry(id2))
            .await
            .unwrap();

        assert_eq!(manager.current().await.segment_count(), 2);

        manager.remove_segments(&[id1]).await.unwrap();

        let manifest = manager.current().await;
        assert_eq!(manifest.segment_count(), 1);
        assert_eq!(manifest.segments()[0].id, id2);
    }

    #[test]
    fn test_project_index() {
        let mut manifest = Manifest::new();

        let mut entry1 = create_test_entry(SegmentId::new());
        entry1.projects = vec!["project-a".to_string(), "project-b".to_string()];
        manifest.add_segment(entry1);

        let mut entry2 = create_test_entry(SegmentId::new());
        entry2.projects = vec!["project-b".to_string(), "project-c".to_string()];
        manifest.add_segment(entry2);

        // Project A: 1 segment
        assert_eq!(manifest.segments_for_project("project-a").len(), 1);

        // Project B: 2 segments
        assert_eq!(manifest.segments_for_project("project-b").len(), 2);

        // Project C: 1 segment
        assert_eq!(manifest.segments_for_project("project-c").len(), 1);

        // Non-existent project: 0 segments
        assert_eq!(manifest.segments_for_project("project-d").len(), 0);
    }
}
