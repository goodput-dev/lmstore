//! Per-range checksums of v2 segment files.
//!
//! Vortex files carry no data checksums. The segment writer records a CRC32
//! of every buffer it writes up to the footer (the file magic and each data
//! segment: column chunks, zone maps, dictionaries) in a metadata segment
//! [`CHECKSUMS_METADATA_KEY`]. Readers verify every byte range they fetch
//! against it: a projected or filtered scan that touches only some columns
//! still verifies everything it reads, and corruption surfaces as
//! [`Error::SegmentCorrupted`], as in a full decode.
//!
//! The footer and metadata region after the last data buffer is not in the
//! table (it is written after the table); Vortex validates its structure
//! when the file is opened, the reader checks the row count against the
//! manifest, and full decodes check the content checksum.

use bytes::Bytes;
use lmql_core::{Error, Result};
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock};

/// Vortex metadata segment holding the checksum table.
pub const CHECKSUMS_METADATA_KEY: &str = "lmql.checksums";

const TABLE_MAGIC: &[u8; 4] = b"LCK1";
const ENTRY_LEN: usize = 16;

/// One checksummed byte range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChecksumEntry {
    pub offset: u64,
    pub len: u32,
    pub crc32: u32,
}

impl ChecksumEntry {
    pub fn range(&self) -> Range<u64> {
        self.offset..self.offset + self.len as u64
    }
}

/// Checksums of consecutive byte ranges, sorted by offset, non-overlapping.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChecksumTable {
    pub entries: Vec<ChecksumEntry>,
}

impl ChecksumTable {
    pub fn push(&mut self, offset: u64, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        self.entries.push(ChecksumEntry {
            offset,
            len: data.len() as u32,
            crc32: crc32fast::hash(data),
        });
    }

    /// End of the last checksummed range.
    pub fn end(&self) -> u64 {
        self.entries
            .last()
            .map(|e| e.offset + e.len as u64)
            .unwrap_or(0)
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + self.entries.len() * ENTRY_LEN);
        out.extend_from_slice(TABLE_MAGIC);
        out.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        for e in &self.entries {
            out.extend_from_slice(&e.offset.to_le_bytes());
            out.extend_from_slice(&e.len.to_le_bytes());
            out.extend_from_slice(&e.crc32.to_le_bytes());
        }
        out
    }

    pub fn decode(data: &[u8]) -> Result<Self> {
        let bad = |why: &str| Error::Serialization(format!("checksum table: {}", why));
        if data.len() < 8 || &data[..4] != TABLE_MAGIC {
            return Err(bad("bad header"));
        }
        let count = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
        if data.len() != 8 + count * ENTRY_LEN {
            return Err(bad("bad length"));
        }
        let mut entries = Vec::with_capacity(count);
        let mut previous_end = 0u64;
        for chunk in data[8..].chunks_exact(ENTRY_LEN) {
            let entry = ChecksumEntry {
                offset: u64::from_le_bytes(chunk[0..8].try_into().unwrap()),
                len: u32::from_le_bytes(chunk[8..12].try_into().unwrap()),
                crc32: u32::from_le_bytes(chunk[12..16].try_into().unwrap()),
            };
            if entry.offset < previous_end {
                return Err(bad("ranges overlap or are unsorted"));
            }
            previous_end = entry.offset + entry.len as u64;
            entries.push(entry);
        }
        Ok(Self { entries })
    }

    /// Entries overlapping `range`.
    pub fn overlapping(&self, range: &Range<u64>) -> &[ChecksumEntry] {
        let start = self
            .entries
            .partition_point(|e| e.offset + e.len as u64 <= range.start);
        let end = self.entries.partition_point(|e| e.offset < range.end);
        &self.entries[start..end.max(start)]
    }

    /// `range` widened to whole checksummed ranges at both ends.
    pub fn widen(&self, range: Range<u64>) -> Range<u64> {
        match self.overlapping(&range) {
            [] => range,
            entries => {
                let first = entries[0].offset.min(range.start);
                let last = entries[entries.len() - 1];
                first..(last.offset + last.len as u64).max(range.end)
            }
        }
    }

    /// Verify every entry that lies entirely within `data`, which holds the
    /// bytes at `data_offset..`. Returns the number of entries checked.
    pub fn verify_within(
        &self,
        data_offset: u64,
        data: &[u8],
    ) -> std::result::Result<usize, String> {
        let span = data_offset..data_offset + data.len() as u64;
        let mut checked = 0;
        for e in self.overlapping(&span) {
            let r = e.range();
            if r.start < span.start || r.end > span.end {
                continue;
            }
            let slice = &data[(r.start - data_offset) as usize..(r.end - data_offset) as usize];
            if crc32fast::hash(slice) != e.crc32 {
                return Err(format!(
                    "checksum mismatch in bytes {}..{} (crc32 expected {:08x}, got {:08x})",
                    r.start,
                    r.end,
                    e.crc32,
                    crc32fast::hash(slice)
                ));
            }
            checked += 1;
        }
        Ok(checked)
    }

    /// Verify a whole file held in memory.
    pub fn verify_file(&self, data: &[u8]) -> std::result::Result<(), String> {
        if self.end() > data.len() as u64 {
            return Err(format!(
                "checksummed ranges end at {} but the file has {} bytes",
                self.end(),
                data.len()
            ));
        }
        let checked = self.verify_within(0, data)?;
        debug_assert_eq!(checked, self.entries.len());
        Ok(())
    }
}

/// A `VortexWrite` sink that keeps the file in memory and records the
/// checksum of every buffer written, publishing the table through the
/// write's deferred metadata (read once the data is written, just before the
/// footer).
pub struct ChecksummingWrite {
    pub out: Vec<u8>,
    table: ChecksumTable,
    deferred: vortex::file::DeferredMetadata,
}

impl ChecksummingWrite {
    pub fn new(deferred: vortex::file::DeferredMetadata) -> Self {
        Self {
            out: Vec::new(),
            table: ChecksumTable::default(),
            deferred,
        }
    }
}

impl vortex::io::VortexWrite for ChecksummingWrite {
    fn write_all<B: vortex::io::IoBuf>(
        &mut self,
        buffer: B,
    ) -> impl std::future::Future<Output = std::io::Result<B>> + Send {
        let data = buffer.as_slice();
        if !data.is_empty() {
            self.table.push(self.out.len() as u64, data);
            self.out.extend_from_slice(data);
            // Republished after every buffer: the write takes the deferred
            // metadata once the data is complete, and ignores later updates
            // (the footer's own buffers).
            self.deferred.insert(
                CHECKSUMS_METADATA_KEY,
                vortex::buffer::ByteBuffer::copy_from(self.table.encode()),
            );
        }
        std::future::ready(Ok(buffer))
    }

    fn flush(&mut self) -> impl std::future::Future<Output = std::io::Result<()>> + Send {
        std::future::ready(Ok(()))
    }

    fn shutdown(&mut self) -> impl std::future::Future<Output = std::io::Result<()>> + Send {
        std::future::ready(Ok(()))
    }
}

/// Verification state shared by the ranged reader of one file.
///
/// Until the table is known (it is in the file's footer region, read while
/// the file is opened), fetched ranges are kept; [`Self::install`] then
/// verifies them, so nothing read before is used unchecked.
#[derive(Default)]
pub struct RangeVerifier {
    table: OnceLock<Option<ChecksumTable>>,
    early_reads: Mutex<Vec<(u64, Bytes)>>,
}

impl RangeVerifier {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The table, once installed (`Some(None)`: the file has none).
    pub fn table(&self) -> Option<&Option<ChecksumTable>> {
        self.table.get()
    }

    /// Remember a read made before the table was installed.
    pub fn record_early(&self, offset: u64, data: Bytes) {
        if self.table.get().is_none() {
            self.early_reads.lock().unwrap().push((offset, data));
        }
    }

    /// Install the table and return the ranges of earlier reads that still
    /// need checking because they cover checksummed ranges only partly
    /// (the caller fetches and verifies those whole ranges). Fully covered
    /// ranges are verified here.
    pub fn install(
        &self,
        table: Option<ChecksumTable>,
    ) -> std::result::Result<Vec<Range<u64>>, String> {
        let _ = self.table.set(table);
        let early = std::mem::take(&mut *self.early_reads.lock().unwrap());
        let Some(Some(table)) = self.table.get() else {
            return Ok(Vec::new());
        };
        let mut partial = Vec::new();
        for (offset, data) in early {
            let span = offset..offset + data.len() as u64;
            table.verify_within(offset, &data)?;
            for e in table.overlapping(&span) {
                let r = e.range();
                if r.start < span.start || r.end > span.end {
                    partial.push(r);
                }
            }
        }
        partial.sort_by_key(|r| r.start);
        partial.dedup();
        Ok(partial)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> (ChecksumTable, Vec<u8>) {
        let data: Vec<u8> = (0..1000u32).map(|i| (i * 7 % 251) as u8).collect();
        let mut t = ChecksumTable::default();
        for r in [0..4usize, 4..100, 100..400, 400..900] {
            t.push(r.start as u64, &data[r]);
        }
        (t, data)
    }

    #[test]
    fn encode_decode_round_trip() {
        let (t, _) = table();
        assert_eq!(ChecksumTable::decode(&t.encode()).unwrap(), t);
        assert!(ChecksumTable::decode(b"nope").is_err());
    }

    #[test]
    fn widen_and_verify() {
        let (t, mut data) = table();
        assert_eq!(t.widen(150..160), 100..400);
        assert_eq!(t.widen(50..450), 4..900);
        assert_eq!(t.widen(950..990), 950..990);
        assert!(t.verify_file(&data).is_ok());
        assert_eq!(t.verify_within(100, &data[100..900]).unwrap(), 2);
        data[200] ^= 1;
        let err = t.verify_file(&data).unwrap_err();
        assert!(err.contains("100..400"), "{}", err);
        // Ranges not containing the flipped byte still verify.
        assert_eq!(t.verify_within(400, &data[400..900]).unwrap(), 1);
    }

    #[test]
    fn early_reads_are_verified_on_install() {
        let (t, data) = table();
        let v = RangeVerifier::new();
        v.record_early(50, Bytes::copy_from_slice(&data[50..900]));
        let partial = v.install(Some(t.clone())).unwrap();
        assert_eq!(partial, vec![4..100]);

        let v = RangeVerifier::new();
        let mut bad = data[400..900].to_vec();
        bad[10] ^= 0xff;
        v.record_early(400, Bytes::from(bad));
        assert!(v.install(Some(t)).is_err());
    }
}
