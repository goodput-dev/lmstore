//! Server state management

use lmql_core::Config;
use lmql_index::{PartitionIndex, TimeBucket, TraceIndex};
use lmql_ingest::{IngestPipeline, Wal};
use lmql_query::exec::{ExecutionContext, QueryExecutor};
use lmql_storage::ObjectStorage;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::RwLock;

/// Shared server state containing all resources
pub struct ServerState {
    /// Server configuration
    pub config: Arc<Config>,
    /// Object storage backend
    pub storage: Arc<dyn ObjectStorage>,
    /// Trace index for trace ID lookups
    pub trace_index: Arc<TraceIndex>,
    /// Partition index for time-based queries
    pub partition_index: Arc<PartitionIndex>,
    /// Ingest pipeline for span ingestion
    pub pipeline: Arc<RwLock<IngestPipeline>>,
    /// Query executor
    pub executor: QueryExecutor,
    /// Server start time
    pub start_time: Instant,
}

impl ServerState {
    /// Create a new server state
    pub async fn new(config: Config) -> lmql_core::Result<Self> {
        let config = Arc::new(config);

        // Initialize storage backend
        let storage: Arc<dyn ObjectStorage> = Arc::new(
            lmql_storage::LocalFsBackend::new(&config.storage.data_dir).await?,
        );

        // Initialize indexes
        let index_path = std::path::PathBuf::from(&config.storage.data_dir).join("indexes");
        std::fs::create_dir_all(&index_path).ok();

        let trace_index =
            Arc::new(TraceIndex::with_persistence(index_path.join("trace_index"))?);
        let partition_index = Arc::new(PartitionIndex::new(
            index_path.join("partition_index"),
            TimeBucket::default(),
        )?);

        // Initialize WAL
        let wal_path = std::path::PathBuf::from(&config.storage.data_dir).join("wal");
        let wal = Arc::new(Wal::open(&wal_path)?);

        // Initialize ingest pipeline
        let pipeline = IngestPipeline::new(
            wal,
            storage.clone(),
            trace_index.clone(),
            config.clone(),
        )
        .await?;
        let pipeline = Arc::new(RwLock::new(pipeline));

        // Create execution context for queries
        let exec_ctx = Arc::new(
            ExecutionContext::new(storage.clone())
                .with_trace_index(trace_index.clone())
                .with_partition_index(partition_index.clone()),
        );
        let executor = QueryExecutor::new(exec_ctx);

        Ok(Self {
            config,
            storage,
            trace_index,
            partition_index,
            pipeline,
            executor,
            start_time: Instant::now(),
        })
    }

    /// Get server uptime in seconds
    pub fn uptime_secs(&self) -> u64 {
        self.start_time.elapsed().as_secs()
    }

    /// Flush all indexes to disk
    pub fn flush_indexes(&self) -> lmql_core::Result<()> {
        self.trace_index.flush()?;
        self.partition_index.flush()?;
        Ok(())
    }

    /// Get current segment count from manifest
    pub async fn segment_count(&self) -> lmql_core::Result<usize> {
        let manifest = lmql_storage::ManifestManager::new(self.storage.clone()).await?;
        let current = manifest.current().await;
        Ok(current.segment_count())
    }
}
