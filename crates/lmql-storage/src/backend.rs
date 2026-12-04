//! Object storage backend abstraction

use async_trait::async_trait;
use bytes::Bytes;
use lmql_core::{Error, Result};
use std::path::{Path, PathBuf};
use tokio::fs;
use tracing::instrument;

/// Object storage abstraction
#[async_trait]
pub trait ObjectStorage: Send + Sync {
    /// Put an object
    async fn put(&self, key: &str, data: Bytes) -> Result<()>;

    /// Get an object
    async fn get(&self, key: &str) -> Result<Bytes>;

    /// Delete an object
    async fn delete(&self, key: &str) -> Result<()>;

    /// List objects with prefix
    async fn list(&self, prefix: &str) -> Result<Vec<String>>;

    /// Check if object exists
    async fn exists(&self, key: &str) -> Result<bool>;
}

/// Local filesystem backend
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
}

#[async_trait]
impl ObjectStorage for LocalFsBackend {
    #[instrument(skip(self, data), fields(key = %key, size = data.len()))]
    async fn put(&self, key: &str, data: Bytes) -> Result<()> {
        let path = self.key_to_path(key);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).await?;
        }
        fs::write(&path, &data).await?;
        tracing::debug!("wrote {} bytes to {}", data.len(), path.display());
        Ok(())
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

    #[instrument(skip(self), fields(prefix = %prefix))]
    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let mut results = Vec::new();

        // For prefix like "test/", we need to look in the "test" directory
        // For prefix like "test/file", we look in "test" directory for files starting with "file"
        let prefix_path = self.key_to_path(prefix);
        let (search_dir, file_prefix) = if prefix.ends_with('/') || prefix_path.is_dir() {
            // Prefix is a directory path
            (prefix_path.clone(), String::new())
        } else {
            // Prefix is a partial file path
            let parent = prefix_path.parent().unwrap_or(&self.root).to_path_buf();
            let file_part = prefix_path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            (parent, file_part)
        };

        if !search_dir.exists() {
            return Ok(results);
        }

        let mut entries = fs::read_dir(&search_dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            if let Ok(relative) = path.strip_prefix(&self.root) {
                let key = relative.to_string_lossy().to_string();
                // Check if this key starts with the original prefix
                if key.starts_with(prefix)
                    || (file_prefix.is_empty() && key.starts_with(prefix.trim_end_matches('/')))
                {
                    results.push(key);
                }
            }
        }

        Ok(results)
    }

    #[instrument(skip(self), fields(key = %key))]
    async fn exists(&self, key: &str) -> Result<bool> {
        let path = self.key_to_path(key);
        Ok(path.exists())
    }
}

/// In-memory backend for testing
#[derive(Default)]
pub struct MemoryBackend {
    data: std::sync::RwLock<std::collections::HashMap<String, Bytes>>,
}

impl MemoryBackend {
    /// Create a new in-memory backend
    pub fn new() -> Self {
        Self {
            data: std::sync::RwLock::new(std::collections::HashMap::new()),
        }
    }
}

#[async_trait]
impl ObjectStorage for MemoryBackend {
    async fn put(&self, key: &str, data: Bytes) -> Result<()> {
        self.data.write().unwrap().insert(key.to_string(), data);
        Ok(())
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
}
