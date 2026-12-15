//! Execution context for query execution

use lmql_index::{NumericRangeIndex, PartitionIndex, TraceIndex};
use lmql_ingest::{DistributedHotWal, RecordPipelines};
use lmql_storage::ObjectStorage;
use std::collections::HashMap;
use std::sync::Arc;

use crate::catalog::TableRegistry;
use crate::exec::file_access::FileSourcePolicy;

/// The projects a query may read. Set per request by the server from the
/// caller's API key or session; `None` in [`ExecutionContext`] means
/// unrestricted (admin keys, local mode without auth).
///
/// Every span, trace, event and metric scan resolves its project against
/// the scope: a source naming a project outside it fails with
/// `PermissionDenied`, and a source naming none reads the default project.
/// Scoped queries cannot read local files (`from csv(...)` etc.) or
/// registered tables.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectScope {
    allowed: std::collections::BTreeSet<String>,
    default: Option<String>,
}

impl ProjectScope {
    /// A scope over `allowed`, reading `default` when a source names no
    /// project (the only allowed project if there is exactly one).
    pub fn new(
        allowed: impl IntoIterator<Item = String>,
        default: Option<String>,
    ) -> lmql_core::Result<Self> {
        let allowed: std::collections::BTreeSet<String> = allowed.into_iter().collect();
        if let Some(d) = &default {
            if !allowed.contains(d) {
                return Err(lmql_core::Error::PermissionDenied {
                    reason: format!("no access to project {:?}", d),
                });
            }
        }
        let default = default.or_else(|| {
            (allowed.len() == 1)
                .then(|| allowed.iter().next().cloned())
                .flatten()
        });
        Ok(Self { allowed, default })
    }

    /// A scope of exactly one project.
    pub fn single(project: impl Into<String>) -> Self {
        let project = project.into();
        Self {
            allowed: std::iter::once(project.clone()).collect(),
            default: Some(project),
        }
    }

    pub fn allows(&self, project: &str) -> bool {
        self.allowed.contains(project)
    }

    pub fn allowed(&self) -> impl Iterator<Item = &str> {
        self.allowed.iter().map(String::as_str)
    }

    pub fn default_project(&self) -> Option<&str> {
        self.default.as_deref()
    }

    /// The project a source reads: `requested` if allowed, else the
    /// default when nothing was requested.
    pub fn resolve(&self, requested: Option<&str>) -> lmql_core::Result<String> {
        match requested {
            Some(p) if self.allows(p) => Ok(p.to_string()),
            Some(p) => Err(lmql_core::Error::PermissionDenied {
                reason: format!("no access to project {:?}", p),
            }),
            None => self
                .default
                .clone()
                .ok_or_else(|| lmql_core::Error::PermissionDenied {
                    reason: format!(
                        "name a project: you can read {} projects ({}); use \
                         from spans(project = \"...\") or pick a project",
                        self.allowed.len(),
                        self.allowed.iter().cloned().collect::<Vec<_>>().join(", ")
                    ),
                }),
        }
    }
}

/// Execution context providing access to storage and indexes
#[derive(Clone)]
pub struct ExecutionContext {
    /// Object storage for reading segments
    pub storage: Arc<dyn ObjectStorage>,
    /// Trace index for trace_id lookups
    pub trace_index: Option<Arc<TraceIndex>>,
    /// Partition index for time range queries
    pub partition_index: Option<Arc<PartitionIndex>>,
    /// Distributed hot WAL for sub-second visibility (optional)
    pub hot_wal: Option<Arc<DistributedHotWal>>,
    /// Table registry for external tables
    pub table_registry: Arc<TableRegistry>,
    /// Numeric range indexes for latency/duration filtering
    pub numeric_indexes: HashMap<String, Arc<NumericRangeIndex>>,
    /// Push filters and column projection into segment scans (default on).
    /// Turning it off forces full decodes; results are identical.
    pub scan_pushdown: bool,
    /// Include archive-tier segments in scans (default off).
    pub include_archive: bool,
    /// Ingest buffers of events and metrics, so that `events()` and
    /// `metrics()` see records not yet flushed (None: storage only)
    pub records: Option<Arc<RecordPipelines>>,
    /// Projects this query may read (None: unrestricted)
    pub project_scope: Option<ProjectScope>,
    /// Local files that `csv(...)`, `parquet(...)` and `vortex(...)` may
    /// read (default: any; the server restricts it)
    pub file_sources: FileSourcePolicy,
}

impl ExecutionContext {
    /// Create a new execution context
    pub fn new(storage: Arc<dyn ObjectStorage>) -> Self {
        Self {
            storage,
            trace_index: None,
            partition_index: None,
            hot_wal: None,
            table_registry: Arc::new(TableRegistry::new()),
            numeric_indexes: HashMap::new(),
            scan_pushdown: true,
            include_archive: false,
            records: None,
            project_scope: None,
            file_sources: FileSourcePolicy::Unrestricted,
        }
    }

    /// Restrict which local files file sources may read.
    pub fn with_file_sources(mut self, policy: FileSourcePolicy) -> Self {
        self.file_sources = policy;
        self
    }

    /// Restrict queries to the projects of `scope`.
    pub fn with_project_scope(mut self, scope: Option<ProjectScope>) -> Self {
        self.project_scope = scope;
        self
    }

    /// Enable or disable scan pushdown.
    pub fn with_scan_pushdown(mut self, enabled: bool) -> Self {
        self.scan_pushdown = enabled;
        self
    }

    /// Include archive-tier segments in scans.
    pub fn with_include_archive(mut self, include: bool) -> Self {
        self.include_archive = include;
        self
    }

    /// Add a trace index
    pub fn with_trace_index(mut self, trace_index: Arc<TraceIndex>) -> Self {
        self.trace_index = Some(trace_index);
        self
    }

    /// Add a partition index
    pub fn with_partition_index(mut self, partition_index: Arc<PartitionIndex>) -> Self {
        self.partition_index = Some(partition_index);
        self
    }

    /// Add a distributed hot WAL for sub-second visibility
    pub fn with_hot_wal(mut self, hot_wal: Arc<DistributedHotWal>) -> Self {
        self.hot_wal = Some(hot_wal);
        self
    }

    /// Read events and metrics through the ingest buffers
    pub fn with_records(mut self, records: Arc<RecordPipelines>) -> Self {
        self.records = Some(records);
        self
    }

    /// Add a table registry for external tables
    pub fn with_table_registry(mut self, table_registry: Arc<TableRegistry>) -> Self {
        self.table_registry = table_registry;
        self
    }

    /// Add a numeric range index for a field
    pub fn with_numeric_index(
        mut self,
        field_name: impl Into<String>,
        index: Arc<NumericRangeIndex>,
    ) -> Self {
        self.numeric_indexes.insert(field_name.into(), index);
        self
    }

    /// Get a numeric range index by field name
    pub fn numeric_index(&self, field_name: &str) -> Option<&Arc<NumericRangeIndex>> {
        self.numeric_indexes.get(field_name)
    }
}
