//! Write-ahead log using sled
//!
//! The WAL provides durability for spans before they are flushed to segments.
//! Uses rkyv for zero-copy serialization.

use lmql_core::{Error, Result, Span};
use lmql_storage::wire::WireSpan;
use rkyv::{Archive, Deserialize as RkyvDeserialize, Serialize as RkyvSerialize};
use sled::Db;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use tracing::instrument;

/// Wire format for WAL entries (rkyv-serializable)
#[derive(Clone, Debug, Archive, RkyvSerialize, RkyvDeserialize)]
#[archive(check_bytes)]
pub struct WireWalEntry {
    pub spans: Vec<WireSpan>,
}

/// Write-ahead log for span durability
pub struct Wal {
    /// Sled database
    db: Db,

    /// Sequence number for ordering
    sequence: AtomicU64,
}

impl Wal {
    /// Open or create a WAL at the given path
    #[instrument(skip_all, fields(path = %path.as_ref().display()))]
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let db = sled::open(path.as_ref()).map_err(|e| Error::WalWriteFailed {
            reason: e.to_string(),
        })?;

        // Recover sequence number
        let sequence = db
            .last()
            .map_err(|e| Error::WalWriteFailed {
                reason: e.to_string(),
            })?
            .map(|(k, _)| {
                let bytes: [u8; 8] = k.as_ref().try_into().unwrap_or([0u8; 8]);
                u64::from_be_bytes(bytes)
            })
            .unwrap_or(0);

        tracing::info!(
            "WAL opened with {} entries, sequence at {}",
            db.len(),
            sequence
        );

        Ok(Self {
            db,
            sequence: AtomicU64::new(sequence),
        })
    }

    /// Append spans to the WAL using rkyv serialization
    #[instrument(skip(self, spans), fields(count = spans.len()))]
    pub fn append(&self, spans: &[Span]) -> Result<u64> {
        let seq = self.sequence.fetch_add(1, Ordering::SeqCst) + 1;
        let key = seq.to_be_bytes();

        // Convert to wire format and serialize with rkyv
        let wire_spans: Vec<WireSpan> = spans.iter().map(WireSpan::from).collect();
        let entry = WireWalEntry { spans: wire_spans };

        let value =
            rkyv::to_bytes::<_, 4096>(&entry).map_err(|e| Error::Serialization(e.to_string()))?;

        self.db
            .insert(key, value.as_slice())
            .map_err(|e| Error::WalWriteFailed {
                reason: e.to_string(),
            })?;

        tracing::debug!("appended {} spans at sequence {}", spans.len(), seq);
        Ok(seq)
    }

    /// Flush the WAL to disk
    pub fn flush(&self) -> Result<()> {
        self.db.flush().map_err(|e| Error::WalWriteFailed {
            reason: e.to_string(),
        })?;
        Ok(())
    }

    /// Read all entries from the WAL (for recovery)
    #[instrument(skip(self))]
    pub fn recover(&self) -> Result<Vec<(u64, Vec<Span>)>> {
        let mut entries = Vec::new();

        for item in self.db.iter() {
            let (key, value) = item.map_err(|e| Error::WalWriteFailed {
                reason: e.to_string(),
            })?;

            let seq = {
                let bytes: [u8; 8] =
                    key.as_ref().try_into().map_err(|_| Error::WalWriteFailed {
                        reason: "invalid key".into(),
                    })?;
                u64::from_be_bytes(bytes)
            };

            let spans = self.deserialize_rkyv(&value)?;
            entries.push((seq, spans));
        }

        tracing::info!("recovered {} WAL entries", entries.len());
        Ok(entries)
    }

    /// Deserialize spans from rkyv bytes
    fn deserialize_rkyv(&self, data: &[u8]) -> Result<Vec<Span>> {
        let archived = rkyv::check_archived_root::<WireWalEntry>(data)
            .map_err(|e| Error::Serialization(e.to_string()))?;

        // Infallible deserialization - unwrap is safe
        let entry: WireWalEntry =
            rkyv::Deserialize::deserialize(archived, &mut rkyv::Infallible).unwrap();

        Ok(entry.spans.into_iter().map(|ws| ws.into_span()).collect())
    }

    /// Truncate entries up to and including the given sequence
    ///
    /// Uses batch deletion for efficiency.
    #[instrument(skip(self), fields(up_to = up_to_seq))]
    pub fn truncate(&self, up_to_seq: u64) -> Result<usize> {
        let mut batch = sled::Batch::default();
        let mut count = 0;

        // Collect all keys to remove in a batch
        for seq in 1..=up_to_seq {
            let key = seq.to_be_bytes();
            // Check if key exists before adding to batch
            if self
                .db
                .contains_key(&key)
                .map_err(|e| Error::WalWriteFailed {
                    reason: e.to_string(),
                })?
            {
                batch.remove(key.as_slice());
                count += 1;
            }
        }

        // Apply batch atomically
        if count > 0 {
            self.db
                .apply_batch(batch)
                .map_err(|e| Error::WalWriteFailed {
                    reason: e.to_string(),
                })?;
        }

        tracing::debug!("truncated {} WAL entries", count);
        Ok(count)
    }

    /// Get the current sequence number
    pub fn sequence(&self) -> u64 {
        self.sequence.load(Ordering::SeqCst)
    }

    /// Get the number of entries in the WAL
    pub fn len(&self) -> usize {
        self.db.len()
    }

    /// Check if WAL is empty
    pub fn is_empty(&self) -> bool {
        self.db.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_wal_append_recover() {
        let temp = TempDir::new().unwrap();
        let wal = Wal::open(temp.path().join("wal")).unwrap();

        // Append
        let spans = vec![Span::new("test.op", "project")];
        let seq = wal.append(&spans).unwrap();
        assert_eq!(seq, 1);

        // Flush
        wal.flush().unwrap();

        // Recover
        let entries = wal.recover().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, 1);
        assert_eq!(entries[0].1.len(), 1);
        assert_eq!(entries[0].1[0].name, "test.op");
    }

    #[test]
    fn test_wal_append_with_attributes() {
        let temp = TempDir::new().unwrap();
        let wal = Wal::open(temp.path().join("wal")).unwrap();

        // Append span with attributes
        let span = Span::new("test.op", "project")
            .with_attribute("http.method", "GET")
            .with_attribute("http.status_code", 200i64);
        let seq = wal.append(&[span]).unwrap();
        assert_eq!(seq, 1);

        // Flush
        wal.flush().unwrap();

        // Recover and verify attributes preserved
        let entries = wal.recover().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].1[0].name, "test.op");
        assert!(entries[0].1[0].attributes.contains_key("http.method"));
    }

    #[test]
    fn test_wal_truncate() {
        let temp = TempDir::new().unwrap();
        let wal = Wal::open(temp.path().join("wal")).unwrap();

        // Append multiple batches
        for _ in 0..5 {
            wal.append(&[Span::new("test", "proj")]).unwrap();
        }
        assert_eq!(wal.len(), 5);

        // Truncate first 3
        let removed = wal.truncate(3).unwrap();
        assert_eq!(removed, 3);
        assert_eq!(wal.len(), 2);
    }

    #[test]
    fn test_wal_recovery_persistence() {
        let temp = TempDir::new().unwrap();
        let wal_path = temp.path().join("wal");

        // Write and close
        {
            let wal = Wal::open(&wal_path).unwrap();
            wal.append(&[Span::new("test1", "proj")]).unwrap();
            wal.append(&[Span::new("test2", "proj")]).unwrap();
            wal.flush().unwrap();
        }

        // Reopen and verify
        {
            let wal = Wal::open(&wal_path).unwrap();
            assert_eq!(wal.sequence(), 2);

            let entries = wal.recover().unwrap();
            assert_eq!(entries.len(), 2);
            assert_eq!(entries[0].1[0].name, "test1");
            assert_eq!(entries[1].1[0].name, "test2");
        }
    }

    #[test]
    fn test_wal_batch_truncate() {
        let temp = TempDir::new().unwrap();
        let wal = Wal::open(temp.path().join("wal")).unwrap();

        // Append many entries to test batch truncation
        for i in 0..100 {
            wal.append(&[Span::new(format!("op{}", i), "proj")])
                .unwrap();
        }
        assert_eq!(wal.len(), 100);

        // Truncate in batch
        let removed = wal.truncate(75).unwrap();
        assert_eq!(removed, 75);
        assert_eq!(wal.len(), 25);

        // Verify remaining entries are correct
        let entries = wal.recover().unwrap();
        assert_eq!(entries.len(), 25);
        // First remaining entry should be sequence 76
        assert_eq!(entries[0].0, 76);
    }
}
