//! Server state management

use crate::drain::DrainManager;
use crate::maintenance::MaintenanceService;
use lmql_auth::AuthStore;
use lmql_core::{Config, Error, NodeMode, StorageBackend};
use lmql_index::{PartitionIndex, TimeBucket, TraceIndex};
use lmql_ingest::{
    DistributedHotWal, DistributedIngestPipeline, DistributedPipelineBuilder, IngestPipeline,
    RecordPipelines, Wal, WalCoordinator,
};
use lmql_query::exec::{ExecutionContext, FileSourcePolicy, QueryExecutor};
use lmql_storage::ObjectStorage;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::RwLock;
use tracing::info;

/// Pipeline mode for ingestion
pub enum PipelineMode {
    /// Local mode: sled WAL + batch segments
    Local(Arc<RwLock<IngestPipeline>>),
    /// Distributed mode: S3 WAL + Redis coordination
    Distributed(Arc<RwLock<DistributedIngestPipeline>>),
    /// Read-only mode: access to hot WAL for queries only (query-only nodes)
    ReadOnly(Arc<DistributedHotWal>),
    /// No pipeline: local query-only mode without distributed WAL
    None,
}

/// Pipeline statistics for admin API
#[derive(Debug, Default, Clone)]
pub struct PipelineStats {
    pub spans_received: u64,
    pub spans_valid: u64,
    pub spans_rejected: u64,
    pub segments_created: u64,
    pub bytes_written: u64,
}

impl PipelineMode {
    /// Check if this is distributed mode
    pub fn is_distributed(&self) -> bool {
        matches!(
            self,
            PipelineMode::Distributed(_) | PipelineMode::ReadOnly(_)
        )
    }

    /// Check if this mode supports ingest
    pub fn supports_ingest(&self) -> bool {
        matches!(self, PipelineMode::Local(_) | PipelineMode::Distributed(_))
    }

    /// Get hot WAL if in distributed mode
    pub fn hot_wal(&self) -> Option<Arc<DistributedHotWal>> {
        match self {
            PipelineMode::Distributed(_) => {
                // Hot WAL is wired through ExecutionContext during initialization
                None
            }
            PipelineMode::ReadOnly(hot_wal) => Some(hot_wal.clone()),
            PipelineMode::Local(_) | PipelineMode::None => None,
        }
    }

    /// Get pipeline statistics (async helper for admin API)
    pub async fn stats(&self) -> PipelineStats {
        match self {
            PipelineMode::Local(pipeline) => {
                let pipeline = pipeline.read().await;
                let stats = pipeline.stats();
                PipelineStats {
                    spans_received: stats.spans_received,
                    spans_valid: stats.spans_valid,
                    spans_rejected: stats.spans_rejected,
                    segments_created: stats.segments_created,
                    bytes_written: stats.bytes_written,
                }
            }
            PipelineMode::Distributed(pipeline) => {
                let pipeline = pipeline.read().await;
                let stats = pipeline.stats();
                PipelineStats {
                    spans_received: stats.spans_received,
                    spans_valid: stats.spans_valid,
                    spans_rejected: stats.spans_rejected,
                    segments_created: 0, // Distributed mode uses compaction
                    bytes_written: 0,    // Not tracked in distributed mode
                }
            }
            PipelineMode::ReadOnly(_) | PipelineMode::None => {
                // Query-only modes don't ingest
                PipelineStats::default()
            }
        }
    }
}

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
    /// Ingest pipeline (local or distributed)
    pub pipeline: PipelineMode,
    /// Ingest of events and metrics (None on query-only nodes)
    pub records: Option<Arc<RecordPipelines>>,
    /// Query executor (None for IngestOnly mode)
    pub executor: Option<QueryExecutor>,
    /// Server start time
    pub start_time: Instant,
    /// Drain manager for graceful shutdown
    pub drain_manager: Arc<DrainManager>,
    /// Storage maintenance (schedule and admin operations)
    pub maintenance: Arc<MaintenanceService>,
    /// Users, organizations, projects and stored keys (None when
    /// `auth.accounts` is off)
    pub auth_store: Option<Arc<AuthStore>>,
}

impl ServerState {
    /// Create a new server state based on node mode
    pub async fn new(config: Config) -> lmql_core::Result<Self> {
        let node_mode = config.distributed.node_mode;

        info!(
            mode = ?node_mode,
            distributed = config.distributed.enabled,
            "Initializing server state"
        );

        let mut state = match node_mode {
            NodeMode::Full => Self::init_full_mode(config).await?,
            NodeMode::IngestOnly => Self::init_ingest_only_mode(config).await?,
            NodeMode::QueryOnly => Self::init_query_only_mode(config).await?,
        };
        state.auth_store = Self::open_auth_store(&state.config)?;
        Ok(state)
    }

    /// Open the identity store in `<data_dir>/auth` and create the
    /// configured administrator if missing.
    fn open_auth_store(config: &Config) -> lmql_core::Result<Option<Arc<AuthStore>>> {
        if !config.auth.accounts {
            return Ok(None);
        }
        let path = std::path::PathBuf::from(&config.storage.data_dir).join("auth");
        let store = AuthStore::open(&path).map_err(|e| Error::Config(e.to_string()))?;
        match (&config.auth.admin_email, &config.auth.admin_password) {
            (Some(email), Some(password)) if !email.trim().is_empty() => {
                let (user, created) = store
                    .ensure_admin(email, password)
                    .map_err(|e| Error::Config(format!("auth.admin_email: {}", e)))?;
                if created {
                    info!(email = %user.email, "Created administrator account");
                }
            }
            (Some(email), None)
                if !email.trim().is_empty()
                    && store
                        .user_by_email(email)
                        .map_err(|e| Error::Config(e.to_string()))?
                        .is_none() =>
            {
                return Err(Error::Config(
                    "auth.admin_email is set but auth.admin_password is not \
                     (set LMQL_AUTH_ADMIN_PASSWORD)"
                        .into(),
                ));
            }
            _ => {}
        }
        info!(path = %path.display(), users = store.user_count(), "Identity store opened");
        Ok(Some(Arc::new(store)))
    }

    /// Which local files queries may read with `csv(...)` and the like:
    /// none unless `query.file_source_roots` names directories.
    fn file_source_policy(config: &Config) -> lmql_core::Result<FileSourcePolicy> {
        let policy = FileSourcePolicy::with_roots(&config.query.file_source_roots)?;
        if let FileSourcePolicy::Roots(roots) = &policy {
            info!(roots = ?roots, "File sources enabled for these directories");
        }
        Ok(policy)
    }

    /// Initialize full mode (both ingest and query)
    async fn init_full_mode(config: Config) -> lmql_core::Result<Self> {
        let config = Arc::new(config);

        // Initialize indexes
        let index_path = std::path::PathBuf::from(&config.storage.data_dir).join("indexes");
        std::fs::create_dir_all(&index_path).ok();

        let trace_index = Arc::new(TraceIndex::with_persistence(
            index_path.join("trace_index"),
        )?);
        let partition_index = Arc::new(PartitionIndex::new(
            index_path.join("partition_index"),
            TimeBucket::default(),
        )?);

        // Initialize pipeline based on distributed mode
        let (storage, pipeline, hot_wal): (
            Arc<dyn ObjectStorage>,
            PipelineMode,
            Option<Arc<DistributedHotWal>>,
        ) = if config.distributed.enabled {
            Self::init_distributed_pipeline(&config, trace_index.clone()).await?
        } else {
            Self::init_local_pipeline(&config, trace_index.clone()).await?
        };

        let records = Self::open_records(&config, &storage).await?;

        // Create execution context with optional hot_wal for sub-second queries
        let mut exec_ctx = ExecutionContext::new(storage.clone())
            .with_trace_index(trace_index.clone())
            .with_partition_index(partition_index.clone())
            .with_records(records.clone())
            .with_file_sources(Self::file_source_policy(&config)?);

        if let Some(hw) = hot_wal {
            exec_ctx = exec_ctx.with_hot_wal(hw);
            info!("Hot WAL enabled for sub-second query visibility");
        }

        let executor = QueryExecutor::new(Arc::new(exec_ctx));

        let maintenance = Arc::new(MaintenanceService::new(
            config.clone(),
            storage.clone(),
            trace_index.clone(),
            partition_index.clone(),
        ));
        Ok(Self {
            config,
            maintenance,
            storage,
            trace_index,
            partition_index,
            pipeline,
            records: Some(records),
            executor: Some(executor),
            start_time: Instant::now(),
            drain_manager: Arc::new(DrainManager::new()),
            auth_store: None,
        })
    }

    /// Open the events/metrics ingest buffers (WAL in the data directory,
    /// segments in `storage`).
    async fn open_records(
        config: &Arc<Config>,
        storage: &Arc<dyn ObjectStorage>,
    ) -> lmql_core::Result<Arc<RecordPipelines>> {
        let wal_path = std::path::PathBuf::from(&config.storage.data_dir).join("wal-records");
        Ok(Arc::new(
            RecordPipelines::open(&wal_path, storage.clone()).await?,
        ))
    }

    /// Initialize ingest-only mode (OTLP receiver, no HTTP query API)
    async fn init_ingest_only_mode(config: Config) -> lmql_core::Result<Self> {
        let config = Arc::new(config);

        info!("Initializing ingest-only mode");

        // Initialize indexes
        let index_path = std::path::PathBuf::from(&config.storage.data_dir).join("indexes");
        std::fs::create_dir_all(&index_path).ok();

        let trace_index = Arc::new(TraceIndex::with_persistence(
            index_path.join("trace_index"),
        )?);
        let partition_index = Arc::new(PartitionIndex::new(
            index_path.join("partition_index"),
            TimeBucket::default(),
        )?);

        // Initialize pipeline (required for ingest)
        let (storage, pipeline, _hot_wal): (
            Arc<dyn ObjectStorage>,
            PipelineMode,
            Option<Arc<DistributedHotWal>>,
        ) = if config.distributed.enabled {
            Self::init_distributed_pipeline(&config, trace_index.clone()).await?
        } else {
            Self::init_local_pipeline(&config, trace_index.clone()).await?
        };

        let records = Self::open_records(&config, &storage).await?;

        // No executor needed for ingest-only mode
        let maintenance = Arc::new(MaintenanceService::new(
            config.clone(),
            storage.clone(),
            trace_index.clone(),
            partition_index.clone(),
        ));
        Ok(Self {
            config,
            maintenance,
            storage,
            trace_index,
            partition_index,
            pipeline,
            records: Some(records),
            executor: None,
            start_time: Instant::now(),
            drain_manager: Arc::new(DrainManager::new()),
            auth_store: None,
        })
    }

    /// Initialize query-only mode (HTTP query API, no OTLP receiver)
    async fn init_query_only_mode(config: Config) -> lmql_core::Result<Self> {
        let config = Arc::new(config);

        info!("Initializing query-only mode");

        // Initialize indexes
        let index_path = std::path::PathBuf::from(&config.storage.data_dir).join("indexes");
        std::fs::create_dir_all(&index_path).ok();

        let trace_index = Arc::new(TraceIndex::with_persistence(
            index_path.join("trace_index"),
        )?);
        let partition_index = Arc::new(PartitionIndex::new(
            index_path.join("partition_index"),
            TimeBucket::default(),
        )?);

        // Query-only mode: set up storage and read-only hot WAL (if distributed)
        let (storage, pipeline, hot_wal): (
            Arc<dyn ObjectStorage>,
            PipelineMode,
            Option<Arc<DistributedHotWal>>,
        ) = if config.distributed.enabled {
            Self::init_query_only_distributed(&config).await?
        } else {
            Self::init_query_only_local(&config).await?
        };

        // Create execution context with hot_wal for distributed mode
        let mut exec_ctx = ExecutionContext::new(storage.clone())
            .with_trace_index(trace_index.clone())
            .with_partition_index(partition_index.clone())
            .with_file_sources(Self::file_source_policy(&config)?);

        if let Some(hw) = hot_wal {
            exec_ctx = exec_ctx.with_hot_wal(hw);
            info!("Read-only hot WAL enabled for query-only mode");
        }

        let executor = QueryExecutor::new(Arc::new(exec_ctx));

        let maintenance = Arc::new(MaintenanceService::new(
            config.clone(),
            storage.clone(),
            trace_index.clone(),
            partition_index.clone(),
        ));
        Ok(Self {
            config,
            maintenance,
            storage,
            trace_index,
            partition_index,
            pipeline,
            records: None,
            executor: Some(executor),
            start_time: Instant::now(),
            drain_manager: Arc::new(DrainManager::new()),
            auth_store: None,
        })
    }

    /// Initialize query-only distributed mode (read-only hot WAL access)
    async fn init_query_only_distributed(
        config: &Arc<Config>,
    ) -> lmql_core::Result<(
        Arc<dyn ObjectStorage>,
        PipelineMode,
        Option<Arc<DistributedHotWal>>,
    )> {
        info!(
            redis_url = %config.distributed.redis_url,
            "Initializing query-only distributed mode"
        );

        // Create S3 storage from config
        let storage = Self::create_s3_storage(config)?;

        // Create Redis coordinator
        let coordinator = Arc::new(
            WalCoordinator::new(&config.distributed.redis_url)
                .await
                .map_err(|e| Error::Internal(format!("Failed to connect to Redis: {}", e)))?,
        );

        // Create read-only hot WAL accessor
        let wal_config = lmql_ingest::DistributedWalConfig {
            node_id: config.distributed.node_id.clone(),
            flush_interval: config.distributed.wal_flush_interval,
            max_buffer_size: 0, // Not used for read-only
            hot_window: config.distributed.hot_window,
            wal_prefix: config.distributed.wal_prefix.clone(),
            redis_url: config.distributed.redis_url.clone(),
        };

        let hot_wal =
            Arc::new(DistributedHotWal::read_only(storage.clone(), coordinator, wal_config).await?);

        Ok((
            storage,
            PipelineMode::ReadOnly(hot_wal.clone()),
            Some(hot_wal),
        ))
    }

    /// Initialize query-only local mode (no hot WAL, just segment queries)
    async fn init_query_only_local(
        config: &Arc<Config>,
    ) -> lmql_core::Result<(
        Arc<dyn ObjectStorage>,
        PipelineMode,
        Option<Arc<DistributedHotWal>>,
    )> {
        info!("Initializing query-only local mode");

        let storage = Self::create_local_mode_storage(config).await?;

        Ok((storage, PipelineMode::None, None))
    }

    /// Initialize local pipeline (sled WAL + local storage)
    async fn init_local_pipeline(
        config: &Arc<Config>,
        trace_index: Arc<TraceIndex>,
    ) -> lmql_core::Result<(
        Arc<dyn ObjectStorage>,
        PipelineMode,
        Option<Arc<DistributedHotWal>>,
    )> {
        info!("Initializing local mode pipeline");

        let storage = Self::create_local_mode_storage(config).await?;

        // Initialize WAL
        let wal_path = std::path::PathBuf::from(&config.storage.data_dir).join("wal");
        let wal = Arc::new(Wal::open(&wal_path)?);

        // Initialize ingest pipeline
        let pipeline =
            IngestPipeline::new(wal, storage.clone(), trace_index.clone(), config.clone()).await?;

        Ok((
            storage,
            PipelineMode::Local(Arc::new(RwLock::new(pipeline))),
            None,
        ))
    }

    /// Initialize distributed pipeline (S3 WAL + Redis coordination)
    async fn init_distributed_pipeline(
        config: &Arc<Config>,
        trace_index: Arc<TraceIndex>,
    ) -> lmql_core::Result<(
        Arc<dyn ObjectStorage>,
        PipelineMode,
        Option<Arc<DistributedHotWal>>,
    )> {
        info!(
            redis_url = %config.distributed.redis_url,
            "Initializing distributed mode pipeline"
        );

        // Create S3 storage from config
        let storage = Self::create_s3_storage(config)?;

        // Create Redis coordinator
        let coordinator = Arc::new(
            WalCoordinator::new(&config.distributed.redis_url)
                .await
                .map_err(|e| Error::Internal(format!("Failed to connect to Redis: {}", e)))?,
        );

        // Build distributed pipeline
        let node_id = config
            .distributed
            .node_id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

        let mut pipeline = DistributedPipelineBuilder::new()
            .node_id(&node_id)
            .redis_url(&config.distributed.redis_url)
            .wal_prefix(&config.distributed.wal_prefix)
            .flush_interval(config.distributed.wal_flush_interval)
            .hot_window(config.distributed.hot_window)
            .compaction_enabled(config.distributed.compaction_enabled)
            .compaction_interval(config.distributed.compaction_interval)
            .core_config(config.clone())
            .build(storage.clone(), coordinator, trace_index.clone())
            .await?;

        // Get hot_wal before wrapping in RwLock
        let hot_wal = pipeline.hot_wal();

        // Start background tasks (flush, cleanup, compaction)
        pipeline.start_background_tasks().await;

        info!(
            node_id = %node_id,
            compaction_enabled = config.distributed.compaction_enabled,
            "Distributed pipeline initialized"
        );

        Ok((
            storage,
            PipelineMode::Distributed(Arc::new(RwLock::new(pipeline))),
            Some(hot_wal),
        ))
    }

    /// Segment storage for local (single-node) mode: the data directory for
    /// the `LocalFs` backend, otherwise the configured object store. The WAL
    /// and indexes stay in the data directory either way.
    async fn create_local_mode_storage(
        config: &Arc<Config>,
    ) -> lmql_core::Result<Arc<dyn ObjectStorage>> {
        match &config.storage.backend {
            StorageBackend::LocalFs { .. } => Ok(Arc::new(
                lmql_storage::LocalFsBackend::new(&config.storage.data_dir).await?,
            )),
            StorageBackend::S3 { bucket, .. } => {
                info!(bucket = %bucket, "Using S3 segment storage");
                Self::create_s3_storage(config)
            }
            StorageBackend::Memory => Ok(Arc::new(lmql_storage::MemoryBackend::new())),
        }
    }

    /// Create S3 storage from configuration
    fn create_s3_storage(config: &Arc<Config>) -> lmql_core::Result<Arc<dyn ObjectStorage>> {
        match &config.storage.backend {
            StorageBackend::S3 {
                bucket,
                region,
                endpoint,
                access_key_id,
                secret_access_key,
            } => {
                let s3_config = lmql_storage::S3Config {
                    bucket: bucket.clone(),
                    region: region.clone(),
                    endpoint: endpoint.clone(),
                    access_key_id: access_key_id.clone(),
                    secret_access_key: secret_access_key.clone(),
                    allow_http: endpoint.as_ref().is_some_and(|e| e.starts_with("http://")),
                };
                let backend = lmql_storage::S3Backend::new(s3_config)?;
                Ok(Arc::new(backend))
            }
            StorageBackend::Memory => {
                // Allow memory backend for testing distributed mode
                Ok(Arc::new(lmql_storage::MemoryBackend::new()))
            }
            StorageBackend::LocalFs { .. } => Err(Error::Config(
                "Distributed mode requires S3 or Memory storage backend".into(),
            )),
        }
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

    /// Check if running in distributed mode
    pub fn is_distributed(&self) -> bool {
        self.pipeline.is_distributed()
    }
}
