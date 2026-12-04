//! S3 storage backend
//!
//! Provides S3-compatible object storage using the `object_store` crate.
//! Works with AWS S3, MinIO, and other S3-compatible services.

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use lmql_core::{Error, Result};
use object_store::{aws::AmazonS3Builder, path::Path, ObjectStore, ObjectStoreExt, PutPayload};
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
            .map_err(|e| Error::IoError(std::io::Error::new(std::io::ErrorKind::Other, e)))?;

        tracing::debug!("wrote to s3://{}", key);
        Ok(())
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
                Error::IoError(std::io::Error::new(std::io::ErrorKind::Other, e))
            }
        })?;

        let bytes = result
            .bytes()
            .await
            .map_err(|e| Error::IoError(std::io::Error::new(std::io::ErrorKind::Other, e)))?;

        tracing::debug!("read {} bytes from s3://{}", bytes.len(), key);
        Ok(bytes)
    }

    #[instrument(skip(self), fields(key = %key))]
    async fn delete(&self, key: &str) -> Result<()> {
        let path = Path::from(key);

        self.store
            .delete(&path)
            .await
            .map_err(|e| Error::IoError(std::io::Error::new(std::io::ErrorKind::Other, e)))?;

        tracing::debug!("deleted s3://{}", key);
        Ok(())
    }

    #[instrument(skip(self), fields(prefix = %prefix))]
    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let path = Path::from(prefix);
        let mut stream = self.store.list(Some(&path));
        let mut results = Vec::new();

        while let Some(item) = stream.next().await {
            let meta = item
                .map_err(|e| Error::IoError(std::io::Error::new(std::io::ErrorKind::Other, e)))?;
            results.push(meta.location.to_string());
        }

        tracing::debug!("listed {} objects with prefix {}", results.len(), prefix);
        Ok(results)
    }

    #[instrument(skip(self), fields(key = %key))]
    async fn exists(&self, key: &str) -> Result<bool> {
        let path = Path::from(key);

        match self.store.head(&path).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(e) => Err(Error::IoError(std::io::Error::new(
                std::io::ErrorKind::Other,
                e,
            ))),
        }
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
}
