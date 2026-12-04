//! MinIO container configuration for benchmarks
//!
//! Provides configuration and helpers for connecting to MinIO
//! during benchmark runs.

use lmql_storage::{S3Backend, S3Config};
use std::sync::Arc;

/// MinIO configuration for benchmarks
#[derive(Clone, Debug)]
pub struct MinioConfig {
    /// MinIO endpoint URL
    pub endpoint: String,
    /// Bucket name
    pub bucket: String,
    /// Access key
    pub access_key: String,
    /// Secret key
    pub secret_key: String,
}

impl Default for MinioConfig {
    fn default() -> Self {
        Self {
            endpoint: "http://localhost:9000".to_string(),
            bucket: "lmql-bench".to_string(),
            access_key: "lmql-bench".to_string(),
            secret_key: "lmql-bench-secret".to_string(),
        }
    }
}

impl MinioConfig {
    /// Create from environment variables
    ///
    /// Uses:
    /// - LMQL_S3_ENDPOINT (default: http://localhost:9000)
    /// - LMQL_S3_BUCKET (default: lmql-bench)
    /// - LMQL_S3_ACCESS_KEY (default: lmql-bench)
    /// - LMQL_S3_SECRET_KEY (default: lmql-bench-secret)
    pub fn from_env() -> Self {
        Self {
            endpoint: std::env::var("LMQL_S3_ENDPOINT")
                .unwrap_or_else(|_| "http://localhost:9000".to_string()),
            bucket: std::env::var("LMQL_S3_BUCKET").unwrap_or_else(|_| "lmql-bench".to_string()),
            access_key: std::env::var("LMQL_S3_ACCESS_KEY")
                .unwrap_or_else(|_| "lmql-bench".to_string()),
            secret_key: std::env::var("LMQL_S3_SECRET_KEY")
                .unwrap_or_else(|_| "lmql-bench-secret".to_string()),
        }
    }

    /// Create an S3Backend from this configuration
    pub fn create_backend(&self) -> lmql_core::Result<S3Backend> {
        let config = S3Config::minio(
            &self.endpoint,
            &self.bucket,
            &self.access_key,
            &self.secret_key,
        );
        S3Backend::new(config)
    }

    /// Create an S3Config from this MinIO config
    pub fn to_s3_config(&self) -> S3Config {
        S3Config::minio(
            &self.endpoint,
            &self.bucket,
            &self.access_key,
            &self.secret_key,
        )
    }

    /// Check if MinIO is available at the configured endpoint
    pub async fn is_available(&self) -> bool {
        // Try to create a backend and make a simple request
        match self.create_backend() {
            Ok(backend) => {
                use lmql_storage::ObjectStorage;
                // Try to list objects (should work even if bucket is empty)
                backend.list("").await.is_ok()
            }
            Err(_) => false,
        }
    }
}

/// Create an Arc-wrapped S3Backend for benchmarks
pub fn create_s3_storage() -> lmql_core::Result<Arc<dyn lmql_storage::ObjectStorage>> {
    let config = MinioConfig::from_env();
    let backend = config.create_backend()?;
    Ok(Arc::new(backend))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_minio_config_default() {
        let config = MinioConfig::default();
        assert_eq!(config.endpoint, "http://localhost:9000");
        assert_eq!(config.bucket, "lmql-bench");
    }

    #[test]
    fn test_create_backend() {
        let config = MinioConfig::default();
        // Should succeed (doesn't actually connect)
        let result = config.create_backend();
        assert!(result.is_ok());
    }
}
