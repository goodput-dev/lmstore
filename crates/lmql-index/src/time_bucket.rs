//! Time bucket utilities for partitioning spans by time
//!
//! Spans are partitioned into fixed-duration time buckets to enable
//! efficient time-range queries. The default bucket size is 6 hours.

use chrono::{DateTime, Duration, TimeZone, Utc};
use std::time::Duration as StdDuration;

/// Time bucket configuration and utilities
#[derive(Clone, Debug)]
pub struct TimeBucket {
    /// Bucket duration in seconds
    granularity_secs: i64,
}

impl Default for TimeBucket {
    fn default() -> Self {
        // Default: 6-hour buckets
        Self::new(StdDuration::from_secs(6 * 3600))
    }
}

impl TimeBucket {
    /// Create a new time bucket with the specified granularity
    pub fn new(granularity: StdDuration) -> Self {
        Self {
            granularity_secs: granularity.as_secs() as i64,
        }
    }

    /// Get the bucket ID for a timestamp
    ///
    /// Bucket ID is the Unix timestamp of the bucket start, divided by granularity.
    /// This produces sequential bucket IDs starting from epoch.
    pub fn bucket_for(&self, timestamp: DateTime<Utc>) -> u64 {
        (timestamp.timestamp() / self.granularity_secs) as u64
    }

    /// Get the start time of a bucket
    pub fn bucket_start(&self, bucket_id: u64) -> DateTime<Utc> {
        let secs = bucket_id as i64 * self.granularity_secs;
        Utc.timestamp_opt(secs, 0).single().unwrap_or_else(Utc::now)
    }

    /// Get the end time of a bucket (exclusive)
    pub fn bucket_end(&self, bucket_id: u64) -> DateTime<Utc> {
        self.bucket_start(bucket_id) + Duration::seconds(self.granularity_secs)
    }

    /// Get all bucket IDs that overlap with a time range
    pub fn buckets_in_range(&self, start: DateTime<Utc>, end: DateTime<Utc>) -> Vec<u64> {
        let start_bucket = self.bucket_for(start);
        let end_bucket = self.bucket_for(end);

        (start_bucket..=end_bucket).collect()
    }

    /// Get the granularity in seconds
    pub fn granularity_secs(&self) -> i64 {
        self.granularity_secs
    }

    /// Get the bucket ID and relative offset within the bucket
    pub fn bucket_and_offset(&self, timestamp: DateTime<Utc>) -> (u64, i64) {
        let bucket_id = self.bucket_for(timestamp);
        let bucket_start = bucket_id as i64 * self.granularity_secs;
        let offset = timestamp.timestamp() - bucket_start;
        (bucket_id, offset)
    }
}

/// A range of time buckets
#[derive(Clone, Debug)]
pub struct BucketRange {
    pub start: u64,
    pub end: u64,
}

impl BucketRange {
    /// Create a new bucket range
    pub fn new(start: u64, end: u64) -> Self {
        Self { start, end }
    }

    /// Check if this range contains a bucket
    pub fn contains(&self, bucket: u64) -> bool {
        bucket >= self.start && bucket <= self.end
    }

    /// Check if this range overlaps with another
    pub fn overlaps(&self, other: &BucketRange) -> bool {
        self.start <= other.end && self.end >= other.start
    }

    /// Get an iterator over bucket IDs in this range
    pub fn iter(&self) -> impl Iterator<Item = u64> {
        self.start..=self.end
    }

    /// Get the number of buckets in this range
    pub fn len(&self) -> usize {
        (self.end - self.start + 1) as usize
    }

    /// Check if the range is empty
    pub fn is_empty(&self) -> bool {
        self.end < self.start
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn test_bucket_for() {
        let tb = TimeBucket::default(); // 6-hour buckets

        // Epoch should be bucket 0
        let epoch = Utc.timestamp_opt(0, 0).unwrap();
        assert_eq!(tb.bucket_for(epoch), 0);

        // 6 hours in = bucket 1
        let six_hours = Utc.timestamp_opt(6 * 3600, 0).unwrap();
        assert_eq!(tb.bucket_for(six_hours), 1);

        // 12 hours in = bucket 2
        let twelve_hours = Utc.timestamp_opt(12 * 3600, 0).unwrap();
        assert_eq!(tb.bucket_for(twelve_hours), 2);
    }

    #[test]
    fn test_bucket_start_end() {
        let tb = TimeBucket::default();

        let start = tb.bucket_start(1);
        let end = tb.bucket_end(1);

        assert_eq!(start.timestamp(), 6 * 3600);
        assert_eq!(end.timestamp(), 12 * 3600);
    }

    #[test]
    fn test_buckets_in_range() {
        let tb = TimeBucket::default();

        // Range spanning 3 buckets
        let start = Utc.timestamp_opt(3 * 3600, 0).unwrap(); // Middle of bucket 0
        let end = Utc.timestamp_opt(15 * 3600, 0).unwrap(); // Middle of bucket 2

        let buckets = tb.buckets_in_range(start, end);
        assert_eq!(buckets, vec![0, 1, 2]);
    }

    #[test]
    fn test_buckets_same_bucket() {
        let tb = TimeBucket::default();

        // Both timestamps in same bucket
        let start = Utc.timestamp_opt(3600, 0).unwrap();
        let end = Utc.timestamp_opt(2 * 3600, 0).unwrap();

        let buckets = tb.buckets_in_range(start, end);
        assert_eq!(buckets, vec![0]);
    }

    #[test]
    fn test_custom_granularity() {
        // 1-hour buckets
        let tb = TimeBucket::new(StdDuration::from_secs(3600));

        let two_hours = Utc.timestamp_opt(2 * 3600, 0).unwrap();
        assert_eq!(tb.bucket_for(two_hours), 2);
    }

    #[test]
    fn test_bucket_and_offset() {
        let tb = TimeBucket::default();

        // 7 hours = bucket 1, offset 1 hour
        let ts = Utc.timestamp_opt(7 * 3600, 0).unwrap();
        let (bucket, offset) = tb.bucket_and_offset(ts);

        assert_eq!(bucket, 1);
        assert_eq!(offset, 3600); // 1 hour offset
    }

    #[test]
    fn test_bucket_range() {
        let range = BucketRange::new(5, 10);

        assert!(range.contains(5));
        assert!(range.contains(7));
        assert!(range.contains(10));
        assert!(!range.contains(4));
        assert!(!range.contains(11));

        assert!(range.overlaps(&BucketRange::new(8, 12)));
        assert!(range.overlaps(&BucketRange::new(3, 6)));
        assert!(!range.overlaps(&BucketRange::new(11, 15)));

        assert_eq!(range.len(), 6);
    }
}
