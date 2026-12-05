//! S3 storage backend
//!
//! Provides S3-compatible object storage using the `object_store` crate.
//! Works with AWS S3, MinIO, and other S3-compatible services.

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use lmql_core::{Error, Result};
use object_store::{
    aws::AmazonS3Builder, path::Path, Attribute, Attributes, ObjectStore, ObjectStoreExt,
    PutOptions, PutPayload,
};
use std::ops::Range;
use std::sync::Arc;
use tracing::instrument;

/// S3 storage configuration
#[derive(Clone, Debug)]
pub struct S3Config {
    /// S3 bucket name
    pub bucket: String,
    /// AWS region (e.g., "us-east-1")
    pub region: String,
    /// Custom endpoint URL (for MinIO, LocalStack, etc.)
    pub endpoint: Option<String>,
    /// AWS access key ID (optional, can use environment/IAM)
    pub access_key_id: Option<String>,
    /// AWS secret access key (optional, can use environment/IAM)
    pub secret_access_key: Option<String>,
    /// Allow HTTP connections (required for local MinIO without TLS)
    pub allow_http: bool,
}

impl Default for S3Config {
    fn default() -> Self {
        Self {
            bucket: "lmql".to_string(),
            region: "us-east-1".to_string(),
            endpoint: None,
            access_key_id: None,
            secret_access_key: None,
            allow_http: false,
        }
    }
}

impl S3Config {
    /// Create config from environment variables
    ///
    /// Environment variables:
    /// - LMQL_S3_BUCKET: Bucket name (default: "lmql")
    /// - LMQL_S3_REGION: AWS region (default: "us-east-1")
    /// - LMQL_S3_ENDPOINT: Custom endpoint URL
    /// - LMQL_S3_ACCESS_KEY: Access key ID
    /// - LMQL_S3_SECRET_KEY: Secret access key
    /// - LMQL_S3_ALLOW_HTTP: Allow HTTP (default: false)
    pub fn from_env() -> Self {
        Self {
            bucket: std::env::var("LMQL_S3_BUCKET").unwrap_or_else(|_| "lmql".to_string()),
            region: std::env::var("LMQL_S3_REGION").unwrap_or_else(|_| "us-east-1".to_string()),
            endpoint: std::env::var("LMQL_S3_ENDPOINT").ok(),
            access_key_id: std::env::var("LMQL_S3_ACCESS_KEY").ok(),
            secret_access_key: std::env::var("LMQL_S3_SECRET_KEY").ok(),
            allow_http: std::env::var("LMQL_S3_ALLOW_HTTP")
                .map(|v| v == "true" || v == "1")
                .unwrap_or(false),
        }
    }

    /// Create config for MinIO
    pub fn minio(endpoint: &str, bucket: &str, access_key: &str, secret_key: &str) -> Self {
        Self {
            bucket: bucket.to_string(),
            region: "us-east-1".to_string(),
            endpoint: Some(endpoint.to_string()),
            access_key_id: Some(access_key.to_string()),
            secret_access_key: Some(secret_key.to_string()),
            allow_http: true,
        }
    }
}

/// S3 storage backend
pub struct S3Backend {
    store: Arc<dyn ObjectStore>,
}

impl S3Backend {
    /// Create a new S3 backend with the given configuration
    pub fn new(config: S3Config) -> Result<Self> {
        let mut builder = AmazonS3Builder::new()
            .with_bucket_name(&config.bucket)
            .with_region(&config.region);

        if let Some(endpoint) = &config.endpoint {
            builder = builder.with_endpoint(endpoint);
        }

        if config.allow_http {
            builder = builder.with_allow_http(true);
        }

        if let Some(key) = &config.access_key_id {
            builder = builder.with_access_key_id(key);
        }

        if let Some(secret) = &config.secret_access_key {
            builder = builder.with_secret_access_key(secret);
        }

        // For MinIO and other S3-compatible services
        if config.endpoint.is_some() {
            builder = builder.with_virtual_hosted_style_request(false);
        }

        let store = builder
            .build()
            .map_err(|e| Error::Config(format!("Failed to create S3 backend: {}", e)))?;

        Ok(Self {
            store: Arc::new(store),
        })
    }

    /// Wrap an existing `object_store` implementation.
    ///
    /// Used by tests to exercise the S3 code paths against
    /// `object_store::memory::InMemory`.
    pub fn from_store(store: Arc<dyn ObjectStore>) -> Self {
        Self { store }
    }

    /// Keep every key under `prefix` (several stores, or test runs, in
    /// one bucket).
    pub fn with_prefix(self, prefix: &str) -> Self {
        Self {
            store: Arc::new(object_store::prefix::PrefixStore::new(
                self.store,
                prefix.to_string(),
            )),
        }
    }

    /// Create from environment variables
    pub fn from_env() -> Result<Self> {
        Self::new(S3Config::from_env())
    }

    /// Create for MinIO (convenience method for testing)
    pub fn minio(endpoint: &str, bucket: &str, access_key: &str, secret_key: &str) -> Result<Self> {
        Self::new(S3Config::minio(endpoint, bucket, access_key, secret_key))
    }
}

#[async_trait]
impl super::ObjectStorage for S3Backend {
    #[instrument(skip(self, data), fields(key = %key, size = data.len()))]
    async fn put(&self, key: &str, data: Bytes) -> Result<()> {
        let path = Path::from(key);
        let payload = PutPayload::from_bytes(data);

        self.store
            .put(&path, payload)
            .await
            .map_err(|e| Error::IoError(std::io::Error::other(e)))?;

        tracing::debug!("wrote to s3://{}", key);
        Ok(())
    }

    /// `PutMode::Create` (`If-None-Match: *`), supported by AWS S3, MinIO
    /// and R2.
    async fn put_if_absent(&self, key: &str, data: Bytes) -> Result<bool> {
        let opts = PutOptions {
            mode: object_store::PutMode::Create,
            ..Default::default()
        };
        match self
            .store
            .put_opts(&Path::from(key), PutPayload::from_bytes(data), opts)
            .await
        {
            Ok(_) => Ok(true),
            Err(object_store::Error::AlreadyExists { .. })
            | Err(object_store::Error::Precondition { .. }) => Ok(false),
            Err(e) => Err(Error::IoError(std::io::Error::other(e))),
        }
    }

    #[instrument(skip(self), fields(key = %key))]
    async fn get(&self, key: &str) -> Result<Bytes> {
        let path = Path::from(key);

        let result = self.store.get(&path).await.map_err(|e| {
            if matches!(e, object_store::Error::NotFound { .. }) {
                Error::SegmentNotFound {
                    segment_id: key.to_string(),
                }
            } else {
                Error::IoError(std::io::Error::other(e))
            }
        })?;

        let bytes = result
            .bytes()
            .await
            .map_err(|e| Error::IoError(std::io::Error::other(e)))?;

        tracing::debug!("read {} bytes from s3://{}", bytes.len(), key);
        Ok(bytes)
    }

    #[instrument(skip(self), fields(key = %key))]
    async fn delete(&self, key: &str) -> Result<()> {
        let path = Path::from(key);

        self.store
            .delete(&path)
            .await
            .map_err(|e| Error::IoError(std::io::Error::other(e)))?;

        tracing::debug!("deleted s3://{}", key);
        Ok(())
    }

    #[instrument(skip(self), fields(prefix = %prefix))]
    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let path = Path::from(prefix);
        let mut stream = self.store.list(Some(&path));
        let mut results = Vec::new();

        while let Some(item) = stream.next().await {
            let meta = item.map_err(|e| Error::IoError(std::io::Error::other(e)))?;
            results.push(meta.location.to_string());
        }

        tracing::debug!("listed {} objects with prefix {}", results.len(), prefix);
        Ok(results)
    }

    #[instrument(skip(self), fields(key = %key, start = range.start, end = range.end))]
    async fn get_range(&self, key: &str, range: Range<u64>) -> Result<Bytes> {
        let path = Path::from(key);
        if range.start == range.end {
            return Ok(Bytes::new());
        }
        self.store
            .get_range(&path, range)
            .await
            .map_err(|e| map_err(key, e))
    }

    #[instrument(skip(self), fields(key = %key))]
    async fn size(&self, key: &str) -> Result<u64> {
        let path = Path::from(key);
        let meta = self.store.head(&path).await.map_err(|e| map_err(key, e))?;
        Ok(meta.size)
    }

    async fn last_modified(&self, key: &str) -> Result<Option<chrono::DateTime<chrono::Utc>>> {
        let path = Path::from(key);
        let meta = self.store.head(&path).await.map_err(|e| map_err(key, e))?;
        Ok(Some(meta.last_modified))
    }

    #[instrument(skip(self), fields(src = %src, dst = %dst))]
    async fn copy(&self, src: &str, dst: &str) -> Result<()> {
        self.store
            .copy(&Path::from(src), &Path::from(dst))
            .await
            .map_err(|e| map_err(src, e))
    }

    #[instrument(skip(self, data), fields(key = %key, size = data.len()))]
    async fn put_with_class(
        &self,
        key: &str,
        data: Bytes,
        storage_class: Option<&str>,
    ) -> Result<()> {
        let Some(class) = storage_class else {
            return self.put(key, data).await;
        };
        let mut attributes = Attributes::new();
        attributes.insert(Attribute::StorageClass, class.to_string().into());
        let opts = PutOptions {
            attributes,
            ..Default::default()
        };
        self.store
            .put_opts(&Path::from(key), PutPayload::from_bytes(data), opts)
            .await
            .map_err(|e| map_err(key, e))?;
        Ok(())
    }

    #[instrument(skip(self), fields(key = %key))]
    async fn exists(&self, key: &str) -> Result<bool> {
        let path = Path::from(key);

        match self.store.head(&path).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(e) => Err(Error::IoError(std::io::Error::other(e))),
        }
    }
}

fn map_err(key: &str, e: object_store::Error) -> Error {
    if matches!(e, object_store::Error::NotFound { .. }) {
        Error::SegmentNotFound {
            segment_id: key.to_string(),
        }
    } else {
        Error::IoError(std::io::Error::other(e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_s3_config_default() {
        let config = S3Config::default();
        assert_eq!(config.bucket, "lmql");
        assert_eq!(config.region, "us-east-1");
        assert!(config.endpoint.is_none());
        assert!(!config.allow_http);
    }

    #[test]
    fn test_s3_config_minio() {
        let config = S3Config::minio("http://localhost:9000", "test-bucket", "access", "secret");
        assert_eq!(config.bucket, "test-bucket");
        assert_eq!(config.endpoint, Some("http://localhost:9000".to_string()));
        assert_eq!(config.access_key_id, Some("access".to_string()));
        assert_eq!(config.secret_access_key, Some("secret".to_string()));
        assert!(config.allow_http);
    }

    #[test]
    fn test_s3_backend_creation() {
        // This should succeed with valid config (doesn't actually connect)
        let config = S3Config::minio("http://localhost:9000", "test", "key", "secret");
        let backend = S3Backend::new(config);
        assert!(backend.is_ok());
    }

    #[tokio::test]
    async fn test_s3_backend_ranged_reads_in_memory_store() {
        use crate::ObjectStorage;
        let backend = S3Backend::from_store(Arc::new(object_store::memory::InMemory::new()));
        let data = Bytes::from_static(b"0123456789abcdef");
        backend.put("r/obj", data.clone()).await.unwrap();
        assert_eq!(backend.size("r/obj").await.unwrap(), 16);
        assert_eq!(&backend.get_range("r/obj", 2..5).await.unwrap()[..], b"234");
        assert!(backend.get_range("r/obj", 3..3).await.unwrap().is_empty());
        assert!(matches!(
            backend.size("r/missing").await,
            Err(Error::SegmentNotFound { .. })
        ));
        backend.copy("r/obj", "r/copy").await.unwrap();
        assert_eq!(backend.get("r/copy").await.unwrap(), data);
        backend
            .copy_with_class("r/obj", "archive/r/obj", Some("GLACIER_IR"))
            .await
            .unwrap();
        assert_eq!(backend.get("archive/r/obj").await.unwrap(), data);
    }

    /// Runs against a real S3/MinIO endpoint when `LMQL_TEST_S3_ENDPOINT` is set
    /// (plus `LMQL_TEST_S3_BUCKET`, `LMQL_TEST_S3_ACCESS_KEY`, `LMQL_TEST_S3_SECRET_KEY`).
    #[tokio::test]
    #[ignore = "requires MinIO/S3 (set LMQL_TEST_S3_ENDPOINT)"]
    async fn test_s3_backend_ranged_reads_minio() {
        use crate::ObjectStorage;
        let Ok(endpoint) = std::env::var("LMQL_TEST_S3_ENDPOINT") else {
            return;
        };
        let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
        let backend = S3Backend::minio(
            &endpoint,
            &env("LMQL_TEST_S3_BUCKET", "lmql-test"),
            &env("LMQL_TEST_S3_ACCESS_KEY", "minioadmin"),
            &env("LMQL_TEST_S3_SECRET_KEY", "minioadmin"),
        )
        .unwrap();
        let key = format!("ranged-test/{}", uuid::Uuid::new_v4());
        backend
            .put(&key, Bytes::from_static(b"0123456789"))
            .await
            .unwrap();
        assert_eq!(backend.size(&key).await.unwrap(), 10);
        assert_eq!(&backend.get_range(&key, 7..10).await.unwrap()[..], b"789");
        backend.delete(&key).await.unwrap();
    }
}
