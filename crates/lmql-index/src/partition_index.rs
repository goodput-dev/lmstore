//! Partition index for mapping time buckets to segments
//!
//! This index enables efficient time-range queries by tracking which
//! segments contain data for each time bucket.

use chrono::{DateTime, TimeZone, Utc};
use lmql_core::{Error, Result};
use lmql_storage::wire::{WirePartitionEntries, WirePartitionEntry};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::RwLock;

use crate::time_bucket::TimeBucket;

/// Entry in the partition index
#[derive(Clone, Debug)]
pub struct PartitionEntry {
    /// Segment ID
    pub segment_id: String,

    /// Minimum timestamp in this segment for this bucket
    pub min_timestamp: DateTime<Utc>,

    /// Maximum timestamp in this segment for this bucket
    pub max_timestamp: DateTime<Utc>,

    /// Number of spans in this segment for this bucket
    pub span_count: usize,
}

impl PartitionEntry {
    /// Convert to wire format
    fn to_wire(&self) -> WirePartitionEntry {
        WirePartitionEntry {
            segment_id: self.segment_id.clone(),
            min_timestamp_ms: self.min_timestamp.timestamp_millis(),
            max_timestamp_ms: self.max_timestamp.timestamp_millis(),
            span_count: self.span_count as u32,
        }
    }

    /// Convert from wire format
    fn from_wire(wire: WirePartitionEntry) -> Self {
        Self {
            segment_id: wire.segment_id,
            min_timestamp: Utc
                .timestamp_millis_opt(wire.min_timestamp_ms)
                .single()
                .unwrap_or_else(Utc::now),
            max_timestamp: Utc
                .timestamp_millis_opt(wire.max_timestamp_ms)
                .single()
                .unwrap_or_else(Utc::now),
            span_count: wire.span_count as usize,
        }
    }
}

/// Partition index mapping time buckets to segments
pub struct PartitionIndex {
    /// Sled database for persistence
    db: sled::Db,

    /// Time bucket configuration
    time_bucket: TimeBucket,

    /// In-memory cache of bucket → segments
    cache: RwLock<HashMap<u64, Vec<PartitionEntry>>>,

    /// Whether cache is fully loaded
    cache_loaded: RwLock<bool>,
}

impl PartitionIndex {
    /// Create a new partition index with persistence
    pub fn new(path: impl AsRef<Path>, time_bucket: TimeBucket) -> Result<Self> {
        let db = sled::open(path.as_ref()).map_err(|e| Error::IndexCorrupted {
            reason: format!("failed to open partition index: {}", e),
        })?;

        Ok(Self {
            db,
            time_bucket,
            cache: RwLock::new(HashMap::new()),
            cache_loaded: RwLock::new(false),
        })
    }

    /// Create an in-memory partition index (for testing)
    pub fn in_memory(time_bucket: TimeBucket) -> Result<Self> {
        let db = sled::Config::new()
            .temporary(true)
            .open()
            .map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to create in-memory partition index: {}", e),
            })?;

        Ok(Self {
            db,
            time_bucket,
            cache: RwLock::new(HashMap::new()),
            cache_loaded: RwLock::new(false),
        })
    }

    /// Add a segment to the index
    pub fn add_segment(
        &self,
        segment_id: &str,
        min_timestamp: DateTime<Utc>,
        max_timestamp: DateTime<Utc>,
        span_count: usize,
    ) -> Result<()> {
        // Determine which buckets this segment spans
        let buckets = self
            .time_bucket
            .buckets_in_range(min_timestamp, max_timestamp);

        for bucket_id in buckets {
            let entry = PartitionEntry {
                segment_id: segment_id.to_string(),
                min_timestamp,
                max_timestamp,
                span_count,
            };

            // Update sled
            self.add_entry_to_bucket(bucket_id, entry.clone())?;

            // Update cache
            let mut cache = self.cache.write().unwrap();
            cache.entry(bucket_id).or_default().push(entry);
        }

        Ok(())
    }

    /// Add an entry to a bucket in sled
    fn add_entry_to_bucket(&self, bucket_id: u64, entry: PartitionEntry) -> Result<()> {
        let key = bucket_id.to_be_bytes();

        // Read existing entries
        let mut entries: Vec<PartitionEntry> = self
            .db
            .get(&key)
            .map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to read partition index: {}", e),
            })?
            .map(|v| {
                WirePartitionEntries::from_bytes(&v)
                    .map(|w| {
                        w.entries
                            .into_iter()
                            .map(PartitionEntry::from_wire)
                            .collect()
                    })
                    .unwrap_or_default()
            })
            .unwrap_or_default();

        // Add new entry (avoid duplicates)
        if !entries.iter().any(|e| e.segment_id == entry.segment_id) {
            entries.push(entry);

            let wire = WirePartitionEntries {
                entries: entries.iter().map(|e| e.to_wire()).collect(),
            };
            let value = wire.to_bytes().map_err(|e| Error::Serialization(e))?;
            self.db
                .insert(key, value)
                .map_err(|e| Error::IndexCorrupted {
                    reason: format!("failed to write partition index: {}", e),
                })?;
        }

        Ok(())
    }

    /// Remove a segment from all buckets
    pub fn remove_segment(&self, segment_id: &str) -> Result<()> {
        // Iterate through all buckets and remove the segment
        for result in self.db.iter() {
            let (key, value) = result.map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to iterate partition index: {}", e),
            })?;

            let mut entries: Vec<PartitionEntry> = WirePartitionEntries::from_bytes(&value)
                .map(|w| {
                    w.entries
                        .into_iter()
                        .map(PartitionEntry::from_wire)
                        .collect()
                })
                .unwrap_or_default();

            let original_len = entries.len();
            entries.retain(|e| e.segment_id != segment_id);

            if entries.len() != original_len {
                if entries.is_empty() {
                    self.db.remove(&key).map_err(|e| Error::IndexCorrupted {
                        reason: format!("failed to remove from partition index: {}", e),
                    })?;
                } else {
                    let wire = WirePartitionEntries {
                        entries: entries.iter().map(|e| e.to_wire()).collect(),
                    };
                    let value = wire.to_bytes().map_err(|e| Error::Serialization(e))?;
                    self.db
                        .insert(key, value)
                        .map_err(|e| Error::IndexCorrupted {
                            reason: format!("failed to write partition index: {}", e),
                        })?;
                }
            }
        }

        // Update cache
        let mut cache = self.cache.write().unwrap();
        for entries in cache.values_mut() {
            entries.retain(|e| e.segment_id != segment_id);
        }

        Ok(())
    }

    /// Get segments that may contain data in a time range
    pub fn segments_for_range(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<Vec<String>> {
        let buckets = self.time_bucket.buckets_in_range(start, end);
        let mut segment_ids = HashSet::new();

        for bucket_id in buckets {
            if let Some(entries) = self.get_bucket_entries(bucket_id)? {
                for entry in entries {
                    // Additional time range filtering
                    if entry.min_timestamp <= end && entry.max_timestamp >= start {
                        segment_ids.insert(entry.segment_id);
                    }
                }
            }
        }

        Ok(segment_ids.into_iter().collect())
    }

    /// Get entries for a specific bucket
    fn get_bucket_entries(&self, bucket_id: u64) -> Result<Option<Vec<PartitionEntry>>> {
        // Try cache first
        {
            let cache = self.cache.read().unwrap();
            if let Some(entries) = cache.get(&bucket_id) {
                return Ok(Some(entries.clone()));
            }
        }

        // Fall back to sled
        let key = bucket_id.to_be_bytes();
        let entries: Option<Vec<PartitionEntry>> = self
            .db
            .get(key)
            .map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to read partition index: {}", e),
            })?
            .map(|v| {
                WirePartitionEntries::from_bytes(&v)
                    .map(|w| {
                        w.entries
                            .into_iter()
                            .map(PartitionEntry::from_wire)
                            .collect()
                    })
                    .unwrap_or_default()
            });

        // Cache the result
        if let Some(ref entries) = entries {
            let mut cache = self.cache.write().unwrap();
            cache.insert(bucket_id, entries.clone());
        }

        Ok(entries)
    }

    /// Load all entries into cache
    pub fn load_cache(&self) -> Result<()> {
        let mut cache = self.cache.write().unwrap();
        cache.clear();

        for result in self.db.iter() {
            let (key, value) = result.map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to iterate partition index: {}", e),
            })?;

            let bucket_id =
                u64::from_be_bytes(key.as_ref().try_into().map_err(|_| Error::IndexCorrupted {
                    reason: "invalid bucket key".to_string(),
                })?);

            let entries: Vec<PartitionEntry> = WirePartitionEntries::from_bytes(&value)
                .map(|w| {
                    w.entries
                        .into_iter()
                        .map(PartitionEntry::from_wire)
                        .collect()
                })
                .unwrap_or_default();
            cache.insert(bucket_id, entries);
        }

        *self.cache_loaded.write().unwrap() = true;
        Ok(())
    }

    /// Prefetch cache in batches (for background loading)
    ///
    /// Similar to load_cache but processes in batches to allow interleaving.
    /// Returns the number of buckets loaded.
    pub fn prefetch_cache(&self, batch_size: usize) -> Result<usize> {
        // Skip if already loaded
        if *self.cache_loaded.read().unwrap() {
            return Ok(0);
        }

        let mut loaded = 0;
        let mut batch: Vec<(u64, Vec<PartitionEntry>)> = Vec::with_capacity(batch_size);

        for result in self.db.iter() {
            let (key, value) = result.map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to iterate partition index: {}", e),
            })?;

            let bucket_id =
                u64::from_be_bytes(key.as_ref().try_into().map_err(|_| Error::IndexCorrupted {
                    reason: "invalid bucket key".to_string(),
                })?);

            let entries: Vec<PartitionEntry> = WirePartitionEntries::from_bytes(&value)
                .map(|w| {
                    w.entries
                        .into_iter()
                        .map(PartitionEntry::from_wire)
                        .collect()
                })
                .unwrap_or_default();

            batch.push((bucket_id, entries));
            loaded += 1;

            // Flush batch to cache periodically
            if batch.len() >= batch_size {
                let mut cache = self.cache.write().unwrap();
                for (bid, entries) in batch.drain(..) {
                    cache.insert(bid, entries);
                }
                // Drop lock to allow other operations
            }
        }

        // Flush remaining batch
        if !batch.is_empty() {
            let mut cache = self.cache.write().unwrap();
            for (bid, entries) in batch {
                cache.insert(bid, entries);
            }
        }

        *self.cache_loaded.write().unwrap() = true;
        Ok(loaded)
    }

    /// Check if cache is fully loaded
    pub fn is_cache_loaded(&self) -> bool {
        *self.cache_loaded.read().unwrap()
    }

    /// Flush writes to disk
    pub fn flush(&self) -> Result<()> {
        self.db.flush().map_err(|e| Error::IndexCorrupted {
            reason: format!("failed to flush partition index: {}", e),
        })?;
        Ok(())
    }

    /// Get the time bucket configuration
    pub fn time_bucket(&self) -> &TimeBucket {
        &self.time_bucket
    }

    /// Get total number of buckets with entries
    pub fn bucket_count(&self) -> usize {
        self.db.len()
    }

    /// Get all unique segment IDs in the index
    pub fn all_segment_ids(&self) -> Result<Vec<String>> {
        let mut segment_ids = HashSet::new();

        for result in self.db.iter() {
            let (_, value) = result.map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to iterate partition index: {}", e),
            })?;

            let entries: Vec<PartitionEntry> = WirePartitionEntries::from_bytes(&value)
                .map(|w| {
                    w.entries
                        .into_iter()
                        .map(PartitionEntry::from_wire)
                        .collect()
                })
                .unwrap_or_default();
            for entry in entries {
                segment_ids.insert(entry.segment_id);
            }
        }

        Ok(segment_ids.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn test_partition_index() -> PartitionIndex {
        PartitionIndex::in_memory(TimeBucket::default()).unwrap()
    }

    #[test]
    fn test_add_and_lookup() {
        let index = test_partition_index();
        let now = Utc::now();

        index
            .add_segment("segment-1", now, now + chrono::Duration::hours(1), 100)
            .unwrap();

        let segments = index
            .segments_for_range(now, now + chrono::Duration::hours(1))
            .unwrap();
        assert_eq!(segments.len(), 1);
        assert!(segments.contains(&"segment-1".to_string()));
    }

    #[test]
    fn test_multiple_segments_same_bucket() {
        let index = test_partition_index();
        let now = Utc::now();

        index
            .add_segment("segment-1", now, now + chrono::Duration::hours(1), 100)
            .unwrap();
        index
            .add_segment("segment-2", now, now + chrono::Duration::hours(2), 200)
            .unwrap();

        let segments = index
            .segments_for_range(now, now + chrono::Duration::hours(1))
            .unwrap();
        assert_eq!(segments.len(), 2);
    }

    #[test]
    fn test_segment_spanning_buckets() {
        let index = PartitionIndex::in_memory(TimeBucket::new(Duration::from_secs(3600))).unwrap();
        let now = Utc::now();

        // Segment spans 3 hourly buckets
        index
            .add_segment("segment-1", now, now + chrono::Duration::hours(3), 100)
            .unwrap();

        // Query middle bucket should find it
        let segments = index
            .segments_for_range(
                now + chrono::Duration::hours(1),
                now + chrono::Duration::hours(2),
            )
            .unwrap();
        assert_eq!(segments.len(), 1);
    }

    #[test]
    fn test_remove_segment() {
        let index = test_partition_index();
        let now = Utc::now();

        index
            .add_segment("segment-1", now, now + chrono::Duration::hours(1), 100)
            .unwrap();
        index
            .add_segment("segment-2", now, now + chrono::Duration::hours(1), 100)
            .unwrap();

        index.remove_segment("segment-1").unwrap();

        let segments = index
            .segments_for_range(now, now + chrono::Duration::hours(1))
            .unwrap();
        assert_eq!(segments.len(), 1);
        assert!(segments.contains(&"segment-2".to_string()));
    }

    #[test]
    fn test_time_filtering() {
        let index = PartitionIndex::in_memory(TimeBucket::new(Duration::from_secs(3600))).unwrap();
        let now = Utc::now();

        // Segment from hour 1 to hour 2
        index
            .add_segment(
                "segment-1",
                now + chrono::Duration::hours(1),
                now + chrono::Duration::hours(2),
                100,
            )
            .unwrap();

        // Query hour 0 should not find it
        let segments = index
            .segments_for_range(now, now + chrono::Duration::minutes(30))
            .unwrap();
        assert_eq!(segments.len(), 0);

        // Query hour 1-2 should find it
        let segments = index
            .segments_for_range(
                now + chrono::Duration::hours(1),
                now + chrono::Duration::hours(2),
            )
            .unwrap();
        assert_eq!(segments.len(), 1);
    }
}
