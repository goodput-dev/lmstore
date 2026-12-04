//! Numeric range index for segment-level min/max tracking
//!
//! This index enables efficient range queries by tracking the min/max values
//! of numeric fields (like duration_ns) per segment. Segments outside the
//! query range can be skipped entirely.

use lmql_core::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::RwLock;

/// Entry in the numeric range index for a single segment
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NumericIndexEntry {
    /// Segment ID
    pub segment_id: String,
    /// Minimum value in this segment
    pub min_value: i64,
    /// Maximum value in this segment
    pub max_value: i64,
    /// Number of spans with this field in this segment
    pub count: usize,
}

impl NumericIndexEntry {
    /// Create a new entry
    pub fn new(
        segment_id: impl Into<String>,
        min_value: i64,
        max_value: i64,
        count: usize,
    ) -> Self {
        Self {
            segment_id: segment_id.into(),
            min_value,
            max_value,
            count,
        }
    }

    /// Check if this entry's range overlaps with the given range
    pub fn overlaps(&self, min: Option<i64>, max: Option<i64>) -> bool {
        let entry_max = self.max_value;
        let entry_min = self.min_value;

        // Check if ranges overlap
        match (min, max) {
            (Some(query_min), Some(query_max)) => {
                // Overlaps if entry_max >= query_min AND entry_min <= query_max
                entry_max >= query_min && entry_min <= query_max
            }
            (Some(query_min), None) => {
                // Only lower bound: overlaps if entry_max >= query_min
                entry_max >= query_min
            }
            (None, Some(query_max)) => {
                // Only upper bound: overlaps if entry_min <= query_max
                entry_min <= query_max
            }
            (None, None) => true,
        }
    }
}

/// Numeric range index for a specific field
pub struct NumericRangeIndex {
    /// The field name this index covers (e.g., "duration_ns")
    field_name: String,

    /// Sled database for persistence (optional)
    db: Option<sled::Db>,

    /// In-memory cache: segment_id -> entry
    cache: RwLock<HashMap<String, NumericIndexEntry>>,
}

impl NumericRangeIndex {
    /// Create a new persistent numeric range index
    pub fn new(field_name: impl Into<String>, path: impl AsRef<Path>) -> Result<Self> {
        let field = field_name.into();
        let db_path = path.as_ref().join(format!("numeric_index_{}", field));

        let db = sled::open(&db_path).map_err(|e| Error::IndexCorrupted {
            reason: format!("failed to open numeric index for {}: {}", field, e),
        })?;

        let index = Self {
            field_name: field,
            db: Some(db),
            cache: RwLock::new(HashMap::new()),
        };

        // Load existing entries into cache
        index.load_cache()?;

        Ok(index)
    }

    /// Create an in-memory numeric range index (for testing)
    pub fn in_memory(field_name: impl Into<String>) -> Self {
        Self {
            field_name: field_name.into(),
            db: None,
            cache: RwLock::new(HashMap::new()),
        }
    }

    /// Load all entries from sled into cache
    fn load_cache(&self) -> Result<()> {
        if let Some(db) = &self.db {
            let mut cache = self.cache.write().unwrap();
            for result in db.iter() {
                let (_, value) = result.map_err(|e| Error::IndexCorrupted {
                    reason: format!("failed to iterate numeric index: {}", e),
                })?;

                if let Ok(entry) = serde_json::from_slice::<NumericIndexEntry>(&value) {
                    cache.insert(entry.segment_id.clone(), entry);
                }
            }
        }
        Ok(())
    }

    /// Get the field name this index covers
    pub fn field_name(&self) -> &str {
        &self.field_name
    }

    /// Insert or update an entry for a segment
    pub fn insert(
        &self,
        segment_id: impl Into<String>,
        min_value: i64,
        max_value: i64,
        count: usize,
    ) -> Result<()> {
        let entry = NumericIndexEntry::new(segment_id, min_value, max_value, count);
        let seg_id = entry.segment_id.clone();

        // Persist to sled if available
        if let Some(db) = &self.db {
            let bytes = serde_json::to_vec(&entry).map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to serialize numeric entry: {}", e),
            })?;

            db.insert(seg_id.as_bytes(), bytes)
                .map_err(|e| Error::IndexCorrupted {
                    reason: format!("failed to insert numeric entry: {}", e),
                })?;
        }

        // Update cache
        let mut cache = self.cache.write().unwrap();
        cache.insert(seg_id, entry);

        Ok(())
    }

    /// Remove an entry for a segment
    pub fn remove(&self, segment_id: &str) -> Result<()> {
        // Remove from sled if available
        if let Some(db) = &self.db {
            db.remove(segment_id.as_bytes())
                .map_err(|e| Error::IndexCorrupted {
                    reason: format!("failed to remove numeric entry: {}", e),
                })?;
        }

        // Remove from cache
        let mut cache = self.cache.write().unwrap();
        cache.remove(segment_id);

        Ok(())
    }

    /// Get segments that overlap with the given range
    ///
    /// Returns segment IDs that may contain values in the range [min, max].
    /// Either min or max can be None to represent an open-ended range.
    pub fn segments_in_range(&self, min: Option<i64>, max: Option<i64>) -> Vec<String> {
        let cache = self.cache.read().unwrap();
        cache
            .values()
            .filter(|entry| entry.overlaps(min, max))
            .map(|entry| entry.segment_id.clone())
            .collect()
    }

    /// Get all segment IDs in the index
    pub fn all_segments(&self) -> Vec<String> {
        let cache = self.cache.read().unwrap();
        cache.keys().cloned().collect()
    }

    /// Get entry for a specific segment
    pub fn get(&self, segment_id: &str) -> Option<NumericIndexEntry> {
        let cache = self.cache.read().unwrap();
        cache.get(segment_id).cloned()
    }

    /// Get total number of entries
    pub fn len(&self) -> usize {
        let cache = self.cache.read().unwrap();
        cache.len()
    }

    /// Check if index is empty
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Flush to disk (if persistent)
    pub fn flush(&self) -> Result<()> {
        if let Some(db) = &self.db {
            db.flush().map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to flush numeric index: {}", e),
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_entry_overlaps() {
        let entry = NumericIndexEntry::new("seg1", 100, 500, 10);

        // Fully contained
        assert!(entry.overlaps(Some(200), Some(400)));

        // Partial overlap left
        assert!(entry.overlaps(Some(50), Some(200)));

        // Partial overlap right
        assert!(entry.overlaps(Some(400), Some(600)));

        // Fully contains query
        assert!(entry.overlaps(Some(50), Some(600)));

        // No overlap (query below)
        assert!(!entry.overlaps(Some(0), Some(50)));

        // No overlap (query above)
        assert!(!entry.overlaps(Some(600), Some(700)));

        // Open-ended lower
        assert!(entry.overlaps(None, Some(200)));
        assert!(!entry.overlaps(None, Some(50)));

        // Open-ended upper
        assert!(entry.overlaps(Some(400), None));
        assert!(!entry.overlaps(Some(600), None));

        // Fully open
        assert!(entry.overlaps(None, None));
    }

    #[test]
    fn test_in_memory_index() {
        let index = NumericRangeIndex::in_memory("duration_ns");

        // Insert some entries
        index.insert("seg1", 100, 500, 10).unwrap();
        index.insert("seg2", 400, 800, 20).unwrap();
        index.insert("seg3", 1000, 2000, 5).unwrap();

        assert_eq!(index.len(), 3);

        // Query overlapping range
        let mut segments = index.segments_in_range(Some(300), Some(600));
        segments.sort();
        assert_eq!(segments, vec!["seg1", "seg2"]);

        // Query high range
        let segments = index.segments_in_range(Some(1500), None);
        assert_eq!(segments, vec!["seg3"]);

        // Query low range
        let segments = index.segments_in_range(None, Some(200));
        assert_eq!(segments, vec!["seg1"]);

        // Remove entry
        index.remove("seg2").unwrap();
        assert_eq!(index.len(), 2);

        let mut segments = index.segments_in_range(Some(300), Some(600));
        segments.sort();
        assert_eq!(segments, vec!["seg1"]);
    }

    #[test]
    fn test_get_entry() {
        let index = NumericRangeIndex::in_memory("duration_ns");
        index.insert("seg1", 100, 500, 10).unwrap();

        let entry = index.get("seg1").unwrap();
        assert_eq!(entry.min_value, 100);
        assert_eq!(entry.max_value, 500);
        assert_eq!(entry.count, 10);

        assert!(index.get("nonexistent").is_none());
    }
}
