//! Object storage backend abstraction

use async_trait::async_trait;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use lmql_core::{Error, Result};
use std::ops::Range;
use std::path::{Path, PathBuf};
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tracing::instrument;

/// Object storage abstraction
#[async_trait]
pub trait ObjectStorage: Send + Sync {
    /// Put an object
    async fn put(&self, key: &str, data: Bytes) -> Result<()>;

    /// Create an object only if no object exists under `key`.
    ///
    /// Returns `Ok(true)` when this call created the object and `Ok(false)`
    /// when an object already existed (and was left untouched). The check and
    /// the write are one atomic step, also across processes and hosts: it is
    /// the primitive behind manifest commits and maintenance leases. Backends
    /// that cannot do this atomically must return an error, never emulate it.
    async fn put_if_absent(&self, key: &str, data: Bytes) -> Result<bool> {
        let _ = (key, data);
        Err(Error::ObjectStorageError {
            message: "conditional writes (create-if-absent) are not supported by this backend"
                .into(),
        })
    }

    /// Get an object
    async fn get(&self, key: &str) -> Result<Bytes>;

    /// Delete an object
    async fn delete(&self, key: &str) -> Result<()>;

    /// List objects with prefix
    async fn list(&self, prefix: &str) -> Result<Vec<String>>;

    /// Check if object exists
    async fn exists(&self, key: &str) -> Result<bool>;

    /// Read a byte range of an object.
    ///
    /// Columnar (v2) segment reads use this to fetch only the footer and the
    /// column chunks a query needs. The default implementation reads the
    /// whole object; every built-in backend overrides it with a real ranged read.
    async fn get_range(&self, key: &str, range: Range<u64>) -> Result<Bytes> {
        let data = self.get(key).await?;
        slice_range(key, &data, range)
    }

    /// Size of an object in bytes.
    async fn size(&self, key: &str) -> Result<u64> {
        Ok(self.get(key).await?.len() as u64)
    }

    /// When the object was last written, if the backend records it.
    ///
    /// Blob garbage collection uses it for its grace period; objects whose
    /// age is unknown (`None`) are never collected.
    async fn last_modified(&self, key: &str) -> Result<Option<DateTime<Utc>>> {
        let _ = key;
        Ok(None)
    }

    /// Copy an object to a new key.
    async fn copy(&self, src: &str, dst: &str) -> Result<()> {
        let data = self.get(src).await?;
        self.put(dst, data).await
    }

    /// Put an object with an optional storage class (e.g. `GLACIER_IR`).
    ///
    /// Backends without storage classes ignore the class.
    async fn put_with_class(
        &self,
        key: &str,
        data: Bytes,
        storage_class: Option<&str>,
    ) -> Result<()> {
        let _ = storage_class;
        self.put(key, data).await
    }

    /// Copy an object with an optional storage class for the destination.
    async fn copy_with_class(
        &self,
        src: &str,
        dst: &str,
        storage_class: Option<&str>,
    ) -> Result<()> {
        match storage_class {
            None => self.copy(src, dst).await,
            Some(class) => {
                let data = self.get(src).await?;
                self.put_with_class(dst, data, Some(class)).await
            }
        }
    }
}

/// Slice `range` out of a whole object, with bounds checking.
pub(crate) fn slice_range(key: &str, data: &Bytes, range: Range<u64>) -> Result<Bytes> {
    if range.start > range.end || range.end > data.len() as u64 {
        return Err(Error::ObjectStorageError {
            message: format!(
                "range {:?} out of bounds for {} ({} bytes)",
                range,
                key,
                data.len()
            ),
        });
    }
    Ok(data.slice(range.start as usize..range.end as usize))
}

fn not_found(key: &str, e: std::io::Error) -> Error {
    if e.kind() == std::io::ErrorKind::NotFound {
        Error::SegmentNotFound {
            segment_id: key.to_string(),
        }
    } else {
        Error::IoError(e)
    }
}

/// Directory (under the root) for temporary files of atomic writes. It is
/// not part of the key space: `list` skips it.
const LOCAL_TMP_DIR: &str = ".lmql-tmp";

/// Local filesystem backend
///
/// Writes are atomic: data goes to a temporary file that is then renamed
/// (`put`) or hard-linked (`put_if_absent`, which fails if the target
/// exists) into place, so readers never see a partial object.
pub struct LocalFsBackend {
    root: PathBuf,
}

impl LocalFsBackend {
    /// Create a new local filesystem backend
    pub async fn new(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(&root).await?;
        Ok(Self { root })
    }

    fn key_to_path(&self, key: &str) -> PathBuf {
        self.root.join(key)
    }

    /// Write `data` to a fresh temporary file on the same filesystem, so it
    /// can be published atomically with `rename` or `hard_link`.
    async fn write_temp(&self, data: &[u8]) -> Result<PathBuf> {
        let dir = self.root.join(LOCAL_TMP_DIR);
        fs::create_dir_all(&dir).await?;
        let tmp = dir.join(uuid::Uuid::new_v4().to_string());
        let mut file = fs::File::create(&tmp).await?;
        tokio::io::AsyncWriteExt::write_all(&mut file, data).await?;
        file.sync_all().await?;
        Ok(tmp)
    }
}

#[async_trait]
impl ObjectStorage for LocalFsBackend {
    async fn last_modified(&self, key: &str) -> Result<Option<DateTime<Utc>>> {
        let meta = fs::metadata(self.key_to_path(key))
            .await
            .map_err(|e| not_found(key, e))?;
        Ok(meta.modified().ok().map(DateTime::<Utc>::from))
    }

    #[instrument(skip(self, data), fields(key = %key, size = data.len()))]
    async fn put(&self, key: &str, data: Bytes) -> Result<()> {
        let path = self.key_to_path(key);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).await?;
        }
        let tmp = self.write_temp(&data).await?;
        if let Err(e) = fs::rename(&tmp, &path).await {
            let _ = fs::remove_file(&tmp).await;
            return Err(e.into());
        }
        tracing::debug!("wrote {} bytes to {}", data.len(), path.display());
        Ok(())
    }

    async fn put_if_absent(&self, key: &str, data: Bytes) -> Result<bool> {
        let path = self.key_to_path(key);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).await?;
        }
        let tmp = self.write_temp(&data).await?;
        // link(2) fails with EEXIST if the target exists: an atomic
        // create-if-absent that also publishes complete contents.
        let linked = fs::hard_link(&tmp, &path).await;
        let _ = fs::remove_file(&tmp).await;
        match linked {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    #[instrument(skip(self), fields(key = %key))]
    async fn get(&self, key: &str) -> Result<Bytes> {
        let path = self.key_to_path(key);
        let data = fs::read(&path).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Error::SegmentNotFound {
                    segment_id: key.to_string(),
                }
            } else {
                Error::IoError(e)
            }
        })?;
        Ok(Bytes::from(data))
    }

    #[instrument(skip(self), fields(key = %key))]
    async fn delete(&self, key: &str) -> Result<()> {
        let path = self.key_to_path(key);
        fs::remove_file(&path).await?;
        Ok(())
    }

    /// List object keys starting with `prefix`, recursively (object-store
    /// semantics: directories are not keys).
    #[instrument(skip(self), fields(prefix = %prefix))]
    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let mut results = Vec::new();

        // Start at the deepest directory that can contain matching keys:
        // "a/b/" -> a/b, "a/b/fi" -> a/b, "" -> root.
        let dir_part = match prefix.rfind('/') {
            Some(i) => &prefix[..i],
            None => "",
        };
        let start = if dir_part.is_empty() {
            self.root.clone()
        } else {
            self.key_to_path(dir_part)
        };
        if !start.is_dir() {
            return Ok(results);
        }

        let mut stack = vec![start];
        while let Some(dir) = stack.pop() {
            let mut entries = match fs::read_dir(&dir).await {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            while let Some(entry) = entries.next_entry().await? {
                let path = entry.path();
                let Ok(relative) = path.strip_prefix(&self.root) else {
                    continue;
                };
                let key = relative
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                if key == LOCAL_TMP_DIR {
                    continue;
                }
                if entry.file_type().await?.is_dir() {
                    // Descend only into directories that can hold matches.
                    let dir_key = format!("{}/", key);
                    if dir_key.starts_with(prefix) || prefix.starts_with(&dir_key) {
                        stack.push(path);
                    }
                } else if key.starts_with(prefix) {
                    results.push(key);
                }
            }
        }

        results.sort();
        Ok(results)
    }

    #[instrument(skip(self), fields(key = %key))]
    async fn exists(&self, key: &str) -> Result<bool> {
        let path = self.key_to_path(key);
        Ok(path.exists())
    }

    #[instrument(skip(self), fields(key = %key, start = range.start, end = range.end))]
    async fn get_range(&self, key: &str, range: Range<u64>) -> Result<Bytes> {
        let path = self.key_to_path(key);
        let mut file = fs::File::open(&path).await.map_err(|e| not_found(key, e))?;
        let len = file.metadata().await?.len();
        if range.start > range.end || range.end > len {
            return Err(Error::ObjectStorageError {
                message: format!(
                    "range {:?} out of bounds for {} ({} bytes)",
                    range, key, len
                ),
            });
        }
        file.seek(std::io::SeekFrom::Start(range.start)).await?;
        let mut buf = vec![0u8; (range.end - range.start) as usize];
        file.read_exact(&mut buf).await?;
        Ok(Bytes::from(buf))
    }

    async fn size(&self, key: &str) -> Result<u64> {
        let path = self.key_to_path(key);
        Ok(fs::metadata(&path)
            .await
            .map_err(|e| not_found(key, e))?
            .len())
    }

    async fn copy(&self, src: &str, dst: &str) -> Result<()> {
        let dst_path = self.key_to_path(dst);
        if let Some(parent) = dst_path.parent() {
            fs::create_dir_all(parent).await?;
        }
        fs::copy(self.key_to_path(src), &dst_path)
            .await
            .map_err(|e| not_found(src, e))?;
        Ok(())
    }
}

/// In-memory backend for testing
#[derive(Default)]
pub struct MemoryBackend {
    data: std::sync::RwLock<std::collections::HashMap<String, Bytes>>,
    modified: std::sync::RwLock<std::collections::HashMap<String, DateTime<Utc>>>,
}

impl MemoryBackend {
    /// Create a new in-memory backend
    pub fn new() -> Self {
        Self {
            data: std::sync::RwLock::new(std::collections::HashMap::new()),
            modified: std::sync::RwLock::new(std::collections::HashMap::new()),
        }
    }

    /// Override an object's modification time (tests of age-based logic).
    pub fn set_last_modified(&self, key: &str, at: DateTime<Utc>) {
        self.modified.write().unwrap().insert(key.to_string(), at);
    }

    fn touch(&self, key: &str) {
        self.modified
            .write()
            .unwrap()
            .insert(key.to_string(), Utc::now());
    }
}

#[async_trait]
impl ObjectStorage for MemoryBackend {
    async fn put(&self, key: &str, data: Bytes) -> Result<()> {
        self.data.write().unwrap().insert(key.to_string(), data);
        self.touch(key);
        Ok(())
    }

    async fn put_if_absent(&self, key: &str, data: Bytes) -> Result<bool> {
        let mut map = self.data.write().unwrap();
        if map.contains_key(key) {
            return Ok(false);
        }
        map.insert(key.to_string(), data);
        drop(map);
        self.touch(key);
        Ok(true)
    }

    async fn last_modified(&self, key: &str) -> Result<Option<DateTime<Utc>>> {
        if !self.data.read().unwrap().contains_key(key) {
            return Err(Error::SegmentNotFound {
                segment_id: key.to_string(),
            });
        }
        Ok(self.modified.read().unwrap().get(key).copied())
    }

    async fn get(&self, key: &str) -> Result<Bytes> {
        self.data
            .read()
            .unwrap()
            .get(key)
            .cloned()
            .ok_or_else(|| Error::SegmentNotFound {
                segment_id: key.to_string(),
            })
    }

    async fn delete(&self, key: &str) -> Result<()> {
        self.data.write().unwrap().remove(key);
        self.modified.write().unwrap().remove(key);
        Ok(())
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        Ok(self
            .data
            .read()
            .unwrap()
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect())
    }

    async fn exists(&self, key: &str) -> Result<bool> {
        Ok(self.data.read().unwrap().contains_key(key))
    }

    async fn get_range(&self, key: &str, range: Range<u64>) -> Result<Bytes> {
        let data = self.get(key).await?;
        slice_range(key, &data, range)
    }

    async fn size(&self, key: &str) -> Result<u64> {
        Ok(self.get(key).await?.len() as u64)
    }

    async fn copy(&self, src: &str, dst: &str) -> Result<()> {
        let data = self.get(src).await?;
        self.data.write().unwrap().insert(dst.to_string(), data);
        self.touch(dst);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn test_local_fs_backend() {
        let temp = TempDir::new().unwrap();
        let backend = LocalFsBackend::new(temp.path()).await.unwrap();

        // Put
        let data = Bytes::from("hello world");
        backend.put("test/file.txt", data.clone()).await.unwrap();

        // Exists
        assert!(backend.exists("test/file.txt").await.unwrap());
        assert!(!backend.exists("nonexistent").await.unwrap());

        // Get
        let retrieved = backend.get("test/file.txt").await.unwrap();
        assert_eq!(retrieved, data);

        // List
        let keys = backend.list("test/").await.unwrap();
        assert_eq!(keys.len(), 1);
        assert!(keys[0].starts_with("test/"));

        // Delete
        backend.delete("test/file.txt").await.unwrap();
        assert!(!backend.exists("test/file.txt").await.unwrap());
    }

    async fn check_ranged_reads(backend: &dyn ObjectStorage) {
        let data = Bytes::from_static(b"0123456789abcdef");
        backend.put("r/obj", data.clone()).await.unwrap();
        assert_eq!(backend.size("r/obj").await.unwrap(), 16);
        assert_eq!(
            &backend.get_range("r/obj", 0..4).await.unwrap()[..],
            b"0123"
        );
        assert_eq!(
            &backend.get_range("r/obj", 10..16).await.unwrap()[..],
            b"abcdef"
        );
        assert!(backend.get_range("r/obj", 4..4).await.unwrap().is_empty());
        assert!(backend.get_range("r/obj", 10..17).await.is_err());
        assert!(matches!(
            backend.size("r/missing").await,
            Err(Error::SegmentNotFound { .. })
        ));
        backend.copy("r/obj", "r2/nested/copy").await.unwrap();
        assert_eq!(backend.get("r2/nested/copy").await.unwrap(), data);
        backend
            .copy_with_class("r/obj", "r3/copy", Some("GLACIER_IR"))
            .await
            .unwrap();
        assert_eq!(backend.get("r3/copy").await.unwrap(), data);
    }

    #[tokio::test]
    async fn test_local_fs_list_is_recursive() {
        let temp = TempDir::new().unwrap();
        let backend = LocalFsBackend::new(temp.path()).await.unwrap();
        for key in [
            "segments/aa/2026/01/02/x.vortex",
            "segments/aa/2026/01/03/y.vortex",
            "segments/bb/2026/01/02/z.vortex",
            "blobs/aa/f00",
            "top.txt",
        ] {
            backend.put(key, Bytes::from_static(b"1")).await.unwrap();
        }
        assert_eq!(
            backend.list("segments/aa/").await.unwrap(),
            vec![
                "segments/aa/2026/01/02/x.vortex",
                "segments/aa/2026/01/03/y.vortex"
            ]
        );
        assert_eq!(backend.list("segments/").await.unwrap().len(), 3);
        assert_eq!(backend.list("segments/a").await.unwrap().len(), 2);
        assert_eq!(backend.list("").await.unwrap().len(), 5);
        assert!(backend.list("missing/").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_ranged_reads_local_fs() {
        let temp = TempDir::new().unwrap();
        let backend = LocalFsBackend::new(temp.path()).await.unwrap();
        check_ranged_reads(&backend).await;
    }

    #[tokio::test]
    async fn test_ranged_reads_memory() {
        check_ranged_reads(&MemoryBackend::new()).await;
    }
}
