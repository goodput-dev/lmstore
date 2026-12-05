//! Trace ID index for fast trace lookup
//!
//! This module provides an index from trace_id to segment locations.
//! Supports both in-memory (HashMap) and persistent (sled) modes.

use lmql_core::{Error, Result, TraceId};
use lmql_storage::wire::{WireTraceLocation, WireTraceLocations};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;

/// Location of a trace within storage
#[derive(Clone, Debug)]
pub struct TraceLocation {
    /// Segment ID containing this trace
    pub segment_id: String,

    /// Time bucket for this trace
    pub time_bucket: u64,

    /// Byte offset within segment (optional optimization)
    pub byte_offset: Option<u64>,
}

impl TraceLocation {
    /// Create a new trace location
    pub fn new(segment_id: impl Into<String>, time_bucket: u64) -> Self {
        Self {
            segment_id: segment_id.into(),
            time_bucket,
            byte_offset: None,
        }
    }

    /// Create with byte offset
    pub fn with_offset(segment_id: impl Into<String>, time_bucket: u64, offset: u64) -> Self {
        Self {
            segment_id: segment_id.into(),
            time_bucket,
            byte_offset: Some(offset),
        }
    }

    /// Convert to wire format
    fn to_wire(&self) -> WireTraceLocation {
        WireTraceLocation {
            segment_id: self.segment_id.clone(),
            time_bucket: self.time_bucket,
            byte_offset: self.byte_offset,
        }
    }

    /// Convert from wire format
    fn from_wire(wire: WireTraceLocation) -> Self {
        Self {
            segment_id: wire.segment_id,
            time_bucket: wire.time_bucket,
            byte_offset: wire.byte_offset,
        }
    }
}

/// Index statistics with atomic counters for lock-free updates
pub struct AtomicIndexStats {
    /// Total lookups performed
    pub lookup_count: AtomicU64,

    /// Cache hits (found in index)
    pub hit_count: AtomicU64,
}

impl Default for AtomicIndexStats {
    fn default() -> Self {
        Self {
            lookup_count: AtomicU64::new(0),
            hit_count: AtomicU64::new(0),
        }
    }
}

/// Snapshot of index statistics for reporting
#[derive(Default, Debug, Clone)]
pub struct IndexStats {
    /// Total entries in the index
    pub entry_count: usize,

    /// Total lookups performed
    pub lookup_count: u64,

    /// Cache hits (found in index)
    pub hit_count: u64,
}

impl IndexStats {
    /// Get the hit ratio
    pub fn hit_ratio(&self) -> f64 {
        if self.lookup_count > 0 {
            self.hit_count as f64 / self.lookup_count as f64
        } else {
            0.0
        }
    }
}

/// Trace ID index
///
/// Maps trace_id -> list of segment locations containing that trace.
/// A trace may span multiple segments if it was ingested across flush boundaries.
pub struct TraceIndex {
    /// In-memory index cache
    cache: RwLock<HashMap<TraceId, Vec<TraceLocation>>>,

    /// Sled database for persistence (None for in-memory only)
    db: Option<sled::Db>,

    /// Index statistics (atomic for lock-free updates)
    stats: AtomicIndexStats,

    /// Whether cache is fully loaded from sled
    cache_loaded: RwLock<bool>,

    /// Segments whose every trace id is in the index (coverage). Lookups
    /// can rule out a segment only if it is covered; uncovered segments
    /// (indexed before coverage was tracked, or never indexed) must be read.
    indexed_segments: RwLock<HashSet<String>>,
}

/// Sled tree holding the covered segment ids.
const INDEXED_SEGMENTS_TREE: &str = "indexed_segments";

fn same_location(a: &TraceLocation, b: &TraceLocation) -> bool {
    a.segment_id == b.segment_id && a.time_bucket == b.time_bucket
}

/// Append `new` to `existing`, skipping locations already present, so that
/// re-indexing a segment (e.g. during repair) is idempotent.
fn merge_locations(
    existing: &mut Vec<TraceLocation>,
    new: impl IntoIterator<Item = TraceLocation>,
) {
    for loc in new {
        if !existing.iter().any(|e| same_location(e, &loc)) {
            existing.push(loc);
        }
    }
}

impl TraceIndex {
    /// Create a new in-memory index (no persistence)
    pub fn new() -> Self {
        Self {
            cache: RwLock::new(HashMap::new()),
            db: None,
            stats: AtomicIndexStats::default(),
            cache_loaded: RwLock::new(true), // No loading needed
            indexed_segments: RwLock::new(HashSet::new()),
        }
    }

    /// Create a persistent index backed by sled (eager loading)
    ///
    /// This loads all entries into cache on startup. For faster startup,
    /// use `with_persistence_lazy()` instead.
    pub fn with_persistence(path: impl AsRef<Path>) -> Result<Self> {
        let db = sled::open(path.as_ref()).map_err(|e| Error::IndexCorrupted {
            reason: format!("failed to open trace index: {}", e),
        })?;

        let index = Self {
            cache: RwLock::new(HashMap::new()),
            db: Some(db),
            stats: AtomicIndexStats::default(),
            cache_loaded: RwLock::new(false),
            indexed_segments: RwLock::new(HashSet::new()),
        };

        // Load existing entries into cache
        index.load_cache()?;
        index.load_indexed_segments()?;

        Ok(index)
    }

    /// Create a persistent index with lazy loading
    ///
    /// Entries are loaded on-demand from sled when looked up.
    /// For faster warmup, call `prefetch_cache()` in a background task.
    pub fn with_persistence_lazy(path: impl AsRef<Path>) -> Result<Self> {
        let db = sled::open(path.as_ref()).map_err(|e| Error::IndexCorrupted {
            reason: format!("failed to open trace index: {}", e),
        })?;

        let index = Self {
            cache: RwLock::new(HashMap::new()),
            db: Some(db),
            stats: AtomicIndexStats::default(),
            cache_loaded: RwLock::new(false), // Will load on-demand
            indexed_segments: RwLock::new(HashSet::new()),
        };
        index.load_indexed_segments()?;
        Ok(index)
    }

    /// Create an in-memory sled-backed index (for testing)
    pub fn in_memory_persistent() -> Result<Self> {
        let db = sled::Config::new()
            .temporary(true)
            .open()
            .map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to create in-memory trace index: {}", e),
            })?;

        Ok(Self {
            cache: RwLock::new(HashMap::new()),
            db: Some(db),
            stats: AtomicIndexStats::default(),
            cache_loaded: RwLock::new(true),
            indexed_segments: RwLock::new(HashSet::new()),
        })
    }

    /// Load all entries from sled into cache
    fn load_cache(&self) -> Result<()> {
        let db = match &self.db {
            Some(db) => db,
            None => return Ok(()),
        };

        let mut cache = self.cache.write().unwrap();

        for result in db.iter() {
            let (key, value) = result.map_err(|e| Error::IndexRecoveryFailed {
                reason: format!("failed to read from trace index: {}", e),
            })?;

            // Parse trace ID from key (16 bytes)
            if key.len() != 16 {
                continue;
            }
            let mut trace_bytes = [0u8; 16];
            trace_bytes.copy_from_slice(&key);
            let trace_id = TraceId::from_bytes(trace_bytes);

            // Parse locations from value using rkyv
            let locations: Vec<TraceLocation> = WireTraceLocations::from_bytes(&value)
                .map(|w| {
                    w.locations
                        .into_iter()
                        .map(TraceLocation::from_wire)
                        .collect()
                })
                .unwrap_or_default();

            if !locations.is_empty() {
                cache.insert(trace_id, locations);
            }
        }

        *self.cache_loaded.write().unwrap() = true;

        Ok(())
    }

    /// Prefetch cache from sled in batches (for background loading)
    ///
    /// This method loads entries in batches, allowing other operations
    /// to interleave. Call this from a background task to warm the cache
    /// without blocking startup.
    ///
    /// Returns the number of entries loaded.
    pub fn prefetch_cache(&self, batch_size: usize) -> Result<usize> {
        let db = match &self.db {
            Some(db) => db,
            None => return Ok(0),
        };

        // Skip if already loaded
        if *self.cache_loaded.read().unwrap() {
            return Ok(0);
        }

        let mut loaded = 0;
        let mut batch: Vec<(TraceId, Vec<TraceLocation>)> = Vec::with_capacity(batch_size);

        for result in db.iter() {
            let (key, value) = result.map_err(|e| Error::IndexRecoveryFailed {
                reason: format!("failed to read from trace index: {}", e),
            })?;

            // Parse trace ID from key (16 bytes)
            if key.len() != 16 {
                continue;
            }
            let mut trace_bytes = [0u8; 16];
            trace_bytes.copy_from_slice(&key);
            let trace_id = TraceId::from_bytes(trace_bytes);

            // Parse locations from value using rkyv
            let locations: Vec<TraceLocation> = WireTraceLocations::from_bytes(&value)
                .map(|w| {
                    w.locations
                        .into_iter()
                        .map(TraceLocation::from_wire)
                        .collect()
                })
                .unwrap_or_default();

            if !locations.is_empty() {
                batch.push((trace_id, locations));
                loaded += 1;

                // Flush batch to cache periodically
                if batch.len() >= batch_size {
                    let mut cache = self.cache.write().unwrap();
                    for (tid, locs) in batch.drain(..) {
                        cache.insert(tid, locs);
                    }
                    // Drop lock to allow other operations
                }
            }
        }

        // Flush remaining batch
        if !batch.is_empty() {
            let mut cache = self.cache.write().unwrap();
            for (tid, locs) in batch {
                cache.insert(tid, locs);
            }
        }

        *self.cache_loaded.write().unwrap() = true;

        Ok(loaded)
    }

    /// Check if cache is fully loaded
    pub fn is_cache_loaded(&self) -> bool {
        *self.cache_loaded.read().unwrap()
    }

    /// Insert a trace location
    pub fn insert(&self, trace_id: TraceId, location: TraceLocation) -> Result<()> {
        // Update cache
        {
            let mut cache = self.cache.write().unwrap();
            merge_locations(cache.entry(trace_id).or_default(), [location.clone()]);
        }

        // Persist to sled if available
        if let Some(db) = &self.db {
            let key = trace_id.as_bytes();

            // Read existing, append, write back
            let mut locations: Vec<TraceLocation> = db
                .get(key)
                .map_err(|e| Error::IndexCorrupted {
                    reason: format!("failed to read trace index: {}", e),
                })?
                .map(|v| {
                    WireTraceLocations::from_bytes(&v)
                        .map(|w| {
                            w.locations
                                .into_iter()
                                .map(TraceLocation::from_wire)
                                .collect()
                        })
                        .unwrap_or_default()
                })
                .unwrap_or_default();

            merge_locations(&mut locations, [location]);

            let wire = WireTraceLocations {
                locations: locations.iter().map(|l| l.to_wire()).collect(),
            };
            let value = wire.to_bytes().map_err(Error::Serialization)?;

            db.insert(key, value).map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to write trace index: {}", e),
            })?;
        }

        Ok(())
    }

    /// Insert multiple locations for a trace
    pub fn insert_batch(&self, trace_id: TraceId, locations: Vec<TraceLocation>) -> Result<()> {
        if locations.is_empty() {
            return Ok(());
        }

        // Update cache
        {
            let mut cache = self.cache.write().unwrap();
            merge_locations(cache.entry(trace_id).or_default(), locations.clone());
        }

        // Persist to sled if available
        if let Some(db) = &self.db {
            let key = trace_id.as_bytes();

            let mut existing: Vec<TraceLocation> = db
                .get(key)
                .map_err(|e| Error::IndexCorrupted {
                    reason: format!("failed to read trace index: {}", e),
                })?
                .map(|v| {
                    WireTraceLocations::from_bytes(&v)
                        .map(|w| {
                            w.locations
                                .into_iter()
                                .map(TraceLocation::from_wire)
                                .collect()
                        })
                        .unwrap_or_default()
                })
                .unwrap_or_default();

            merge_locations(&mut existing, locations);

            let wire = WireTraceLocations {
                locations: existing.iter().map(|l| l.to_wire()).collect(),
            };
            let value = wire.to_bytes().map_err(Error::Serialization)?;

            db.insert(key, value).map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to write trace index: {}", e),
            })?;
        }

        Ok(())
    }

    /// Insert many (trace_id, location) pairs at once
    ///
    /// This is more efficient than individual inserts as it batches cache updates
    /// and can use a single write lock. The input is grouped by trace_id internally.
    pub fn insert_many(&self, entries: Vec<(TraceId, TraceLocation)>) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }

        // Group entries by trace_id for efficient insertion
        let mut grouped: HashMap<TraceId, Vec<TraceLocation>> = HashMap::new();
        for (trace_id, location) in entries {
            grouped.entry(trace_id).or_default().push(location);
        }

        // Update cache in a single write lock acquisition
        {
            let mut cache = self.cache.write().unwrap();
            for (trace_id, locations) in &grouped {
                merge_locations(cache.entry(*trace_id).or_default(), locations.clone());
            }
        }

        // Persist to sled if available (batch write)
        if let Some(db) = &self.db {
            let mut batch = sled::Batch::default();

            for (trace_id, new_locations) in grouped {
                let key = trace_id.as_bytes();

                // Read existing locations
                let mut existing: Vec<TraceLocation> = db
                    .get(key)
                    .map_err(|e| Error::IndexCorrupted {
                        reason: format!("failed to read trace index: {}", e),
                    })?
                    .map(|v| {
                        WireTraceLocations::from_bytes(&v)
                            .map(|w| {
                                w.locations
                                    .into_iter()
                                    .map(TraceLocation::from_wire)
                                    .collect()
                            })
                            .unwrap_or_default()
                    })
                    .unwrap_or_default();

                merge_locations(&mut existing, new_locations);

                let wire = WireTraceLocations {
                    locations: existing.iter().map(|l| l.to_wire()).collect(),
                };
                let value = wire.to_bytes().map_err(Error::Serialization)?;

                batch.insert(key, value);
            }

            // Apply batch atomically
            db.apply_batch(batch).map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to batch write trace index: {}", e),
            })?;
        }

        Ok(())
    }

    fn load_indexed_segments(&self) -> Result<()> {
        let Some(db) = &self.db else {
            return Ok(());
        };
        let tree = db
            .open_tree(INDEXED_SEGMENTS_TREE)
            .map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to open indexed segment set: {}", e),
            })?;
        let mut set = self.indexed_segments.write().unwrap();
        for item in tree.iter() {
            let (key, _) = item.map_err(|e| Error::IndexRecoveryFailed {
                reason: format!("failed to read indexed segment set: {}", e),
            })?;
            set.insert(String::from_utf8_lossy(&key).into_owned());
        }
        Ok(())
    }

    fn set_segment_indexed(&self, segment_id: &str, indexed: bool) -> Result<()> {
        {
            let mut set = self.indexed_segments.write().unwrap();
            if indexed {
                set.insert(segment_id.to_string());
            } else {
                set.remove(segment_id);
            }
        }
        if let Some(db) = &self.db {
            let tree = db
                .open_tree(INDEXED_SEGMENTS_TREE)
                .map_err(|e| Error::IndexCorrupted {
                    reason: format!("failed to open indexed segment set: {}", e),
                })?;
            let result = if indexed {
                tree.insert(segment_id.as_bytes(), &[] as &[u8]).map(|_| ())
            } else {
                tree.remove(segment_id.as_bytes()).map(|_| ())
            };
            result.map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to update indexed segment set: {}", e),
            })?;
        }
        Ok(())
    }

    /// Index every trace of a segment and record the segment as covered.
    ///
    /// Idempotent: re-indexing a segment does not duplicate locations.
    pub fn insert_segment(
        &self,
        segment_id: &str,
        entries: Vec<(TraceId, TraceLocation)>,
    ) -> Result<()> {
        self.insert_many(entries)?;
        self.set_segment_indexed(segment_id, true)
    }

    /// Whether every trace id of `segment_id` is in the index.
    pub fn is_segment_indexed(&self, segment_id: &str) -> bool {
        self.indexed_segments.read().unwrap().contains(segment_id)
    }

    /// Ids of all covered segments.
    pub fn indexed_segment_ids(&self) -> Vec<String> {
        self.indexed_segments
            .read()
            .unwrap()
            .iter()
            .cloned()
            .collect()
    }

    /// Lookup locations for a trace
    pub fn lookup(&self, trace_id: TraceId) -> Result<Option<Vec<TraceLocation>>> {
        // Atomic increment - no lock needed
        self.stats.lookup_count.fetch_add(1, Ordering::Relaxed);

        // Check cache first
        let cache = self.cache.read().unwrap();
        if let Some(locations) = cache.get(&trace_id) {
            self.stats.hit_count.fetch_add(1, Ordering::Relaxed);
            return Ok(Some(locations.clone()));
        }
        drop(cache);

        // Fall back to sled if available and cache not fully loaded
        if let Some(db) = &self.db {
            if !*self.cache_loaded.read().unwrap() {
                let key = trace_id.as_bytes();
                if let Some(value) = db.get(key).map_err(|e| Error::IndexCorrupted {
                    reason: format!("failed to read trace index: {}", e),
                })? {
                    let locations: Vec<TraceLocation> = WireTraceLocations::from_bytes(&value)
                        .map(|w| {
                            w.locations
                                .into_iter()
                                .map(TraceLocation::from_wire)
                                .collect()
                        })
                        .unwrap_or_default();
                    if !locations.is_empty() {
                        self.stats.hit_count.fetch_add(1, Ordering::Relaxed);

                        // Cache the result
                        let mut cache = self.cache.write().unwrap();
                        cache.insert(trace_id, locations.clone());

                        return Ok(Some(locations));
                    }
                }
            }
        }

        Ok(None)
    }

    /// Remove entries for a trace
    pub fn remove(&self, trace_id: TraceId) -> Result<()> {
        // Remove from cache
        {
            let mut cache = self.cache.write().unwrap();
            cache.remove(&trace_id);
        }

        // Remove from sled if available
        if let Some(db) = &self.db {
            db.remove(trace_id.as_bytes())
                .map_err(|e| Error::IndexCorrupted {
                    reason: format!("failed to remove from trace index: {}", e),
                })?;
        }

        Ok(())
    }

    /// Remove all entries for a specific segment
    pub fn remove_segment(&self, segment_id: &str) -> Result<()> {
        // Coverage first: a lookup must never rule a segment out on the basis
        // of a half-removed entry set.
        self.set_segment_indexed(segment_id, false)?;

        // Cache
        {
            let mut cache = self.cache.write().unwrap();
            cache.retain(|_, locations| {
                locations.retain(|l| l.segment_id != segment_id);
                !locations.is_empty()
            });
        }

        // Sled holds every entry, including those not loaded into the cache.
        if let Some(db) = &self.db {
            let mut batch = sled::Batch::default();
            for item in db.iter() {
                let (key, value) = item.map_err(|e| Error::IndexCorrupted {
                    reason: format!("failed to read trace index: {}", e),
                })?;
                if key.len() != 16 {
                    continue;
                }
                let Ok(wire) = WireTraceLocations::from_bytes(&value) else {
                    continue;
                };
                if !wire.locations.iter().any(|l| l.segment_id == segment_id) {
                    continue;
                }
                let kept: Vec<_> = wire
                    .locations
                    .into_iter()
                    .filter(|l| l.segment_id != segment_id)
                    .collect();
                if kept.is_empty() {
                    batch.remove(key);
                } else {
                    let value = WireTraceLocations { locations: kept }
                        .to_bytes()
                        .map_err(Error::Serialization)?;
                    batch.insert(key, value);
                }
            }
            db.apply_batch(batch).map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to update trace index: {}", e),
            })?;
        }

        Ok(())
    }

    /// Get index statistics (snapshot)
    pub fn stats(&self) -> IndexStats {
        IndexStats {
            entry_count: self.cache.read().unwrap().len(),
            lookup_count: self.stats.lookup_count.load(Ordering::Relaxed),
            hit_count: self.stats.hit_count.load(Ordering::Relaxed),
        }
    }

    /// Clear the index
    pub fn clear(&self) -> Result<()> {
        // Clear cache
        {
            let mut cache = self.cache.write().unwrap();
            cache.clear();
        }

        // Clear sled if available
        if let Some(db) = &self.db {
            db.clear().map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to clear trace index: {}", e),
            })?;
            if let Ok(tree) = db.open_tree(INDEXED_SEGMENTS_TREE) {
                tree.clear().map_err(|e| Error::IndexCorrupted {
                    reason: format!("failed to clear indexed segment set: {}", e),
                })?;
            }
        }
        self.indexed_segments.write().unwrap().clear();

        Ok(())
    }

    /// Flush writes to disk
    pub fn flush(&self) -> Result<()> {
        if let Some(db) = &self.db {
            db.flush().map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to flush trace index: {}", e),
            })?;
        }
        Ok(())
    }

    /// Get number of entries
    pub fn len(&self) -> usize {
        self.cache.read().unwrap().len()
    }

    /// Check if index is empty
    pub fn is_empty(&self) -> bool {
        self.cache.read().unwrap().is_empty()
    }

    /// Check if persistence is enabled
    pub fn is_persistent(&self) -> bool {
        self.db.is_some()
    }
}

impl Default for TraceIndex {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_trace_index_in_memory() {
        let index = TraceIndex::new();
        let trace_id = TraceId::new();

        // Insert
        let location = TraceLocation::new("segment-1", 100);
        index.insert(trace_id, location.clone()).unwrap();

        // Lookup
        let result = index.lookup(trace_id).unwrap();
        assert!(result.is_some());
        assert_eq!(result.unwrap().len(), 1);

        // Stats
        let stats = index.stats();
        assert_eq!(stats.entry_count, 1);
        assert_eq!(stats.lookup_count, 1);
        assert_eq!(stats.hit_ratio(), 1.0);

        // Remove
        index.remove(trace_id).unwrap();
        assert!(index.lookup(trace_id).unwrap().is_none());
    }

    #[test]
    fn test_trace_index_persistent() {
        let temp = TempDir::new().unwrap();
        let trace_id = TraceId::new();

        // Create index, insert, and drop
        {
            let index = TraceIndex::with_persistence(temp.path().join("trace_index")).unwrap();
            index
                .insert(trace_id, TraceLocation::new("segment-1", 100))
                .unwrap();
            index.flush().unwrap();
        }

        // Reopen and verify
        {
            let index = TraceIndex::with_persistence(temp.path().join("trace_index")).unwrap();
            let result = index.lookup(trace_id).unwrap();
            assert!(result.is_some());
            assert_eq!(result.unwrap().len(), 1);
        }
    }

    #[test]
    fn test_multiple_segments() {
        let index = TraceIndex::new();
        let trace_id = TraceId::new();

        // Same trace in multiple segments
        index
            .insert(trace_id, TraceLocation::new("segment-1", 100))
            .unwrap();
        index
            .insert(trace_id, TraceLocation::new("segment-2", 100))
            .unwrap();

        let result = index.lookup(trace_id).unwrap().unwrap();
        assert_eq!(result.len(), 2);
    }

    #[test]
    fn test_remove_segment() {
        let index = TraceIndex::new();
        let trace_id = TraceId::new();

        index
            .insert(trace_id, TraceLocation::new("segment-1", 100))
            .unwrap();
        index
            .insert(trace_id, TraceLocation::new("segment-2", 100))
            .unwrap();

        index.remove_segment("segment-1").unwrap();

        let result = index.lookup(trace_id).unwrap().unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].segment_id, "segment-2");
    }

    #[test]
    fn test_insert_batch() {
        let index = TraceIndex::new();
        let trace_id = TraceId::new();

        let locations = vec![
            TraceLocation::new("segment-1", 100),
            TraceLocation::new("segment-2", 101),
            TraceLocation::new("segment-3", 102),
        ];

        index.insert_batch(trace_id, locations).unwrap();

        let result = index.lookup(trace_id).unwrap().unwrap();
        assert_eq!(result.len(), 3);
    }

    #[test]
    fn test_persistent_remove_segment() {
        let temp = TempDir::new().unwrap();
        let trace_id = TraceId::new();

        let index = TraceIndex::with_persistence(temp.path().join("trace_index")).unwrap();

        index
            .insert(trace_id, TraceLocation::new("segment-1", 100))
            .unwrap();
        index
            .insert(trace_id, TraceLocation::new("segment-2", 100))
            .unwrap();

        index.remove_segment("segment-1").unwrap();
        index.flush().unwrap();

        // Verify after flush
        let result = index.lookup(trace_id).unwrap().unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].segment_id, "segment-2");
    }

    #[test]
    fn test_lazy_loading() {
        let temp = TempDir::new().unwrap();
        let trace_id1 = TraceId::new();
        let trace_id2 = TraceId::new();

        // Create index with eager loading, insert data, and drop
        {
            let index = TraceIndex::with_persistence(temp.path().join("trace_index")).unwrap();
            index
                .insert(trace_id1, TraceLocation::new("segment-1", 100))
                .unwrap();
            index
                .insert(trace_id2, TraceLocation::new("segment-2", 200))
                .unwrap();
            index.flush().unwrap();
        }

        // Reopen with lazy loading
        {
            let index = TraceIndex::with_persistence_lazy(temp.path().join("trace_index")).unwrap();

            // Cache should not be loaded yet
            assert!(!index.is_cache_loaded());
            assert_eq!(index.len(), 0); // Cache is empty

            // Lookup should work (lazy load from sled)
            let result = index.lookup(trace_id1).unwrap();
            assert!(result.is_some());
            assert_eq!(result.unwrap().len(), 1);

            // Cache should still not be fully loaded (only loaded on-demand)
            assert!(!index.is_cache_loaded());
            assert_eq!(index.len(), 1); // Only trace_id1 is cached

            // Prefetch the rest
            let loaded = index.prefetch_cache(100).unwrap();
            assert!(loaded >= 1); // At least trace_id2 should be loaded
            assert!(index.is_cache_loaded());
            assert_eq!(index.len(), 2); // Both traces now in cache
        }
    }
}
