//! Benchmark harness for end-to-end testing
//!
//! Provides utilities to set up and tear down benchmark environments.

use crate::datagen::{GeneratorConfig, SpanGenerator};
use crate::minio::MinioConfig;
use lmql_core::Config;
use lmql_index::{PartitionIndex, TimeBucket, TraceIndex};
use lmql_ingest::{IngestPipeline, Wal};
use lmql_query::exec::{ExecutionContext, QueryExecutor};
use lmql_storage::{MemoryBackend, ObjectStorage};
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;

/// Benchmark harness for setting up test environments
pub struct BenchmarkHarness {
    /// Temporary directory for local data (WAL, indexes)
    temp_dir: TempDir,
    /// Object storage backend
    storage: Arc<dyn ObjectStorage>,
    /// Whether using S3 (vs memory)
    is_s3: bool,
}

impl BenchmarkHarness {
    /// Create a new harness with in-memory storage
    pub async fn with_memory() -> lmql_core::Result<Self> {
        let temp_dir = TempDir::new()?;
        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());

        Ok(Self {
            temp_dir,
            storage,
            is_s3: false,
        })
    }

    /// Create a new harness with S3/MinIO storage
    pub async fn with_s3(config: MinioConfig) -> lmql_core::Result<Self> {
        let temp_dir = TempDir::new()?;
        let backend = config.create_backend()?;
        let storage: Arc<dyn ObjectStorage> = Arc::new(backend);

        Ok(Self {
            temp_dir,
            storage,
            is_s3: true,
        })
    }

    /// Create harness from environment (uses S3 if available, otherwise memory)
    pub async fn from_env() -> lmql_core::Result<Self> {
        let minio_config = MinioConfig::from_env();
        if minio_config.is_available().await {
            Self::with_s3(minio_config).await
        } else {
            Self::with_memory().await
        }
    }

    /// Get the object storage backend
    pub fn storage(&self) -> Arc<dyn ObjectStorage> {
        self.storage.clone()
    }

    /// Get the temporary directory path
    pub fn data_dir(&self) -> PathBuf {
        self.temp_dir.path().to_path_buf()
    }

    /// Check if using S3 storage
    pub fn is_s3(&self) -> bool {
        self.is_s3
    }

    /// Create an ingest pipeline
    pub async fn create_pipeline(&self) -> lmql_core::Result<IngestPipeline> {
        let config = Arc::new(self.create_config());

        // Create trace index (in-memory)
        let trace_index = Arc::new(TraceIndex::new());

        // Create WAL
        let wal_path = self.temp_dir.path().join("wal");
        let wal = Arc::new(Wal::open(&wal_path)?);

        // Create pipeline
        IngestPipeline::new(wal, self.storage.clone(), trace_index, config).await
    }

    /// Create a query executor
    pub async fn create_executor(&self) -> lmql_core::Result<QueryExecutor> {
        // Create trace index (in-memory)
        let trace_index = Arc::new(TraceIndex::new());

        // Create partition index
        let time_bucket = TimeBucket::default();
        let partition_index = Arc::new(PartitionIndex::new(
            self.temp_dir.path().join("partition_index"),
            time_bucket,
        )?);

        // Create execution context with indexes
        let context = ExecutionContext::new(self.storage.clone())
            .with_trace_index(trace_index)
            .with_partition_index(partition_index);

        Ok(QueryExecutor::new(Arc::new(context)))
    }

    /// Generate and ingest test data
    pub async fn ingest_test_data(
        &self,
        pipeline: &mut IngestPipeline,
        config: GeneratorConfig,
    ) -> lmql_core::Result<usize> {
        let mut generator = SpanGenerator::new(config);
        let spans = generator.generate_all();
        let count = spans.len();

        // Ingest in batches
        for batch in spans.chunks(10_000) {
            pipeline.ingest(batch.to_vec()).await?;
        }

        // Flush remaining
        pipeline.flush().await?;

        Ok(count)
    }

    /// Clear all data (for benchmark iterations)
    pub async fn clear(&self) -> lmql_core::Result<()> {
        // For memory backend, create a new instance
        // For S3, we'd need to delete all objects (expensive, skip for now)
        if !self.is_s3 {
            // Memory backend is stateful via Arc, can't easily clear
            // In practice, create a new harness for each benchmark
        }
        Ok(())
    }

    fn create_config(&self) -> Config {
        let mut config = Config::default();
        config.storage.data_dir = self.temp_dir.path().to_path_buf();
        config.ingest.max_batch_size = 10_000;
        config
    }
}

/// Results from a benchmark run
#[derive(Debug, Clone)]
pub struct BenchmarkResult {
    /// Name of the benchmark
    pub name: String,
    /// Number of operations performed
    pub operations: usize,
    /// Total duration in milliseconds
    pub duration_ms: f64,
    /// Operations per second
    pub ops_per_sec: f64,
    /// Additional metrics
    pub metrics: std::collections::HashMap<String, f64>,
}

impl BenchmarkResult {
    /// Create a new result
    pub fn new(name: &str, operations: usize, duration_ms: f64) -> Self {
        let ops_per_sec = if duration_ms > 0.0 {
            (operations as f64 / duration_ms) * 1000.0
        } else {
            0.0
        };

        Self {
            name: name.to_string(),
            operations,
            duration_ms,
            ops_per_sec,
            metrics: std::collections::HashMap::new(),
        }
    }

    /// Add a metric
    pub fn with_metric(mut self, key: &str, value: f64) -> Self {
        self.metrics.insert(key.to_string(), value);
        self
    }

    /// Format as a summary line
    pub fn summary(&self) -> String {
        format!(
            "{}: {} ops in {:.2}ms ({:.2} ops/sec)",
            self.name, self.operations, self.duration_ms, self.ops_per_sec
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_harness_memory() {
        let harness = BenchmarkHarness::with_memory().await.unwrap();
        assert!(!harness.is_s3());
        assert!(harness.data_dir().exists());
    }

    #[tokio::test]
    async fn test_harness_create_pipeline() {
        let harness = BenchmarkHarness::with_memory().await.unwrap();
        let pipeline = harness.create_pipeline().await;
        assert!(pipeline.is_ok());
    }

    #[tokio::test]
    async fn test_harness_create_executor() {
        let harness = BenchmarkHarness::with_memory().await.unwrap();
        let executor = harness.create_executor().await;
        assert!(executor.is_ok());
    }

    #[test]
    fn test_benchmark_result() {
        let result = BenchmarkResult::new("test", 1000, 100.0);
        assert_eq!(result.operations, 1000);
        assert_eq!(result.ops_per_sec, 10000.0);
    }
}
