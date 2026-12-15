//! LMQL Configuration

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

/// TLS configuration for HTTPS and gRPC TLS
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct TlsConfig {
    /// Whether TLS is enabled
    pub enabled: bool,
    /// Path to the TLS certificate file (PEM format)
    pub cert_path: PathBuf,
    /// Path to the TLS private key file (PEM format)
    pub key_path: PathBuf,
    /// Optional path to CA certificate for client verification
    pub ca_cert_path: Option<PathBuf>,
    /// Require client certificates (mTLS)
    pub require_client_cert: bool,
}

impl Default for TlsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            cert_path: PathBuf::from("/etc/lmql/certs/server.crt"),
            key_path: PathBuf::from("/etc/lmql/certs/server.key"),
            ca_cert_path: None,
            require_client_cert: false,
        }
    }
}

/// Authentication configuration
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthConfig {
    /// Whether authentication is enabled (defaults to true for production)
    pub enabled: bool,
    /// API keys (can be provided as hashed or plain, will be hashed internally)
    /// Keys prefixed with "sha256:" are treated as pre-hashed
    #[serde(default)]
    pub api_keys: Vec<String>,
    /// Paths that bypass authentication
    #[serde(default = "default_public_paths")]
    pub public_paths: Vec<String>,
    /// Project-scoped ingest keys for OTLP (gRPC and HTTP). A request with
    /// one of these keys is written to the key's project; `x-lmql-project`
    /// and resource attributes cannot override it. Keys in `api_keys` are
    /// admin keys for ingest: they may ingest into any project.
    #[serde(default)]
    pub ingest_keys: Vec<IngestKeyConfig>,
    /// Users, organizations, projects and stored keys (the identity store
    /// in `<data_dir>/auth`). On by default; with it off only the keys
    /// above authenticate.
    #[serde(default = "default_true")]
    pub accounts: bool,
    /// Email of a server administrator to create on start if missing
    /// (with an organization and project named `default`). Needs
    /// `admin_password`. Env: `LMQL_AUTH_ADMIN_EMAIL`.
    #[serde(default)]
    pub admin_email: Option<String>,
    /// Password of `admin_email` (only used when the user is created).
    /// Env: `LMQL_AUTH_ADMIN_PASSWORD`.
    #[serde(default)]
    pub admin_password: Option<String>,
    /// Let anyone create an account (`POST /api/auth/signup`). Each new
    /// user gets their own organization. The first user of an empty store
    /// can always sign up and becomes a server administrator.
    #[serde(default)]
    pub allow_signup: bool,
    /// Lifetime of a UI login session, in hours.
    #[serde(default = "default_session_ttl_hours")]
    pub session_ttl_hours: u64,
}

fn default_session_ttl_hours() -> u64 {
    24 * 7
}

/// A project-scoped ingest key.
///
/// In a config file: `{ project = "team-a", key = "lms_ingest_..." }` or
/// `{ project = "team-a", key_sha256 = "<hex>" }` (the SHA-256 of the key,
/// optionally prefixed `sha256:`, so the file holds no secret). As a string
/// (`LMQL_AUTH_INGEST_KEYS`, `--ingest-key`): `project=key` or
/// `project=sha256:<hex>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "IngestKeyRepr")]
pub struct IngestKeyConfig {
    /// Project everything sent with this key is stored in
    pub project: String,
    /// The key in plain text
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// SHA-256 of the key (hex, optionally prefixed `sha256:`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_sha256: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum IngestKeyRepr {
    Table {
        project: String,
        #[serde(default)]
        key: Option<String>,
        #[serde(default)]
        key_sha256: Option<String>,
    },
    Spec(String),
}

impl IngestKeyConfig {
    /// Parse `project=key` or `project=sha256:<hex>`.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let (project, key) = spec
            .split_once('=')
            .ok_or_else(|| format!("ingest key {:?} is not of the form project=key", spec))?;
        let (key, key_sha256) = match key.trim().strip_prefix("sha256:") {
            Some(hash) => (None, Some(hash.to_string())),
            None => (Some(key.trim().to_string()), None),
        };
        Self::validated(project.trim().to_string(), key, key_sha256)
    }

    fn validated(
        project: String,
        key: Option<String>,
        key_sha256: Option<String>,
    ) -> Result<Self, String> {
        if project.is_empty() {
            return Err("ingest key needs a project".into());
        }
        let key = key.filter(|k| !k.is_empty());
        let key_sha256 = key_sha256
            .map(|h| h.trim_start_matches("sha256:").to_ascii_lowercase())
            .filter(|h| !h.is_empty());
        match (&key, &key_sha256) {
            (Some(_), None) => {}
            (None, Some(h)) if h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()) => {}
            (None, Some(_)) => {
                return Err(format!(
                    "ingest key for project {:?}: key_sha256 must be 64 hex digits",
                    project
                ))
            }
            _ => {
                return Err(format!(
                    "ingest key for project {:?} needs exactly one of key or key_sha256",
                    project
                ))
            }
        }
        Ok(Self {
            project,
            key,
            key_sha256,
        })
    }
}

impl TryFrom<IngestKeyRepr> for IngestKeyConfig {
    type Error = String;

    fn try_from(repr: IngestKeyRepr) -> Result<Self, String> {
        match repr {
            IngestKeyRepr::Table {
                project,
                key,
                key_sha256,
            } => Self::validated(project, key, key_sha256),
            IngestKeyRepr::Spec(spec) => Self::parse(&spec),
        }
    }
}

fn default_public_paths() -> Vec<String> {
    vec!["/health".to_string(), "/metrics".to_string()]
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            enabled: true, // Enabled by default for production safety
            api_keys: Vec::new(),
            public_paths: default_public_paths(),
            ingest_keys: Vec::new(),
            accounts: true,
            admin_email: None,
            admin_password: None,
            allow_signup: false,
            session_ttl_hours: default_session_ttl_hours(),
        }
    }
}

/// Main configuration for LMQL server
/// Every section and field is optional when deserializing: missing ones take
/// their defaults, so a config file only needs the settings it changes.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Server configuration
    pub server: ServerConfig,

    /// Storage configuration
    pub storage: StorageConfig,

    /// Ingest configuration
    pub ingest: IngestConfig,

    /// Index configuration
    pub index: IndexConfig,

    /// Compaction configuration
    pub compaction: CompactionConfig,

    /// Distributed mode configuration
    pub distributed: DistributedConfig,

    /// TLS configuration
    pub tls: TlsConfig,

    /// Authentication configuration
    pub auth: AuthConfig,

    /// Scheduled storage maintenance (compaction, retention, blob GC, index
    /// repair and backfill) run by the server
    #[serde(default)]
    pub maintenance: MaintenanceConfig,

    /// Query execution settings of the server
    #[serde(default)]
    pub query: QueryConfig,
}

/// Query execution settings of the server.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct QueryConfig {
    /// Directories whose files queries may read with `csv(...)`,
    /// `parquet(...)` and `vortex(...)`. Empty (the default) disables file
    /// sources in the server. Paths are resolved (`..`, symlinks) and must
    /// stay inside one of these; a relative path is taken relative to the
    /// first. Project-scoped keys can never read files.
    pub file_source_roots: Vec<PathBuf>,
}

/// Scheduled storage maintenance run by the server.
///
/// One cycle runs every `interval` on every server, but only the server that
/// holds the maintenance lease in object storage does the work, so replicas
/// never run it twice at once. Compaction follows `[compaction]` (its
/// `enabled` flag and policy).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct MaintenanceConfig {
    /// Run the schedule at all
    pub enabled: bool,
    /// Time between cycles
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
    /// Lease duration; the holder renews it every third of this
    #[serde(with = "humantime_serde")]
    pub lease_ttl: Duration,
    /// How long an admin request waits for the lease held elsewhere
    #[serde(with = "humantime_serde")]
    pub lease_wait: Duration,
    /// JSON retention policy file (as for `lmstore storage retention apply
    /// --policy`); retention does not run when unset
    pub retention_policy: Option<PathBuf>,
    /// Collect orphan media blobs each cycle (retention, when configured,
    /// already ends with a blob GC)
    pub blob_gc: bool,
    /// Blob GC grace period in hours
    pub blob_gc_grace_hours: u64,
    /// Segments backfilled into the trace index per cycle (0 disables)
    pub trace_backfill_batch: usize,
    /// How long files replaced by compaction, migration, retention or
    /// project deletion stay in storage, so that queries which planned
    /// with an older manifest (on this or another server) can still read
    /// them. Longer than the longest query; deletion happens at the first
    /// cycle after it passes.
    #[serde(default = "default_replaced_segment_grace", with = "humantime_serde")]
    pub replaced_segment_grace: Duration,
    /// Delete old manifest versions each cycle. Every commit writes a whole
    /// new manifest, so without this they pile up without bound.
    #[serde(default = "default_true")]
    pub manifest_prune: bool,
    /// Manifest versions always kept, newest first (at least 16).
    #[serde(default = "default_manifest_keep_versions")]
    pub manifest_keep_versions: usize,
    /// Manifest versions written less than this long ago are kept, however
    /// many there are. Only a reader or a lagging writer between finding a
    /// version and opening it needs one, which takes well under a second.
    #[serde(default = "default_manifest_keep_age", with = "humantime_serde")]
    pub manifest_keep_age: Duration,
}

fn default_replaced_segment_grace() -> Duration {
    Duration::from_secs(600)
}

fn default_true() -> bool {
    true
}

fn default_manifest_keep_versions() -> usize {
    32
}

fn default_manifest_keep_age() -> Duration {
    Duration::from_secs(600)
}

impl Default for MaintenanceConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: Duration::from_secs(300),
            lease_ttl: Duration::from_secs(120),
            lease_wait: Duration::from_secs(30),
            retention_policy: None,
            blob_gc: true,
            blob_gc_grace_hours: 24,
            trace_backfill_batch: 200,
            replaced_segment_grace: default_replaced_segment_grace(),
            manifest_prune: true,
            manifest_keep_versions: default_manifest_keep_versions(),
            manifest_keep_age: default_manifest_keep_age(),
        }
    }
}

/// Server configuration
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    /// gRPC listen address for OTLP ingestion
    pub otlp_address: String,

    /// OTLP/HTTP listen address (`/v1/traces`, `/v1/logs`, `/v1/metrics`;
    /// "" disables it)
    pub otlp_http_address: String,

    /// HTTP listen address for query API
    pub http_address: String,

    /// Metrics listen address
    pub metrics_address: String,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            otlp_address: "0.0.0.0:4317".into(),
            otlp_http_address: "0.0.0.0:4318".into(),
            http_address: "0.0.0.0:8080".into(),
            metrics_address: "0.0.0.0:9090".into(),
        }
    }
}

/// Storage configuration
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    /// Storage backend type
    pub backend: StorageBackend,

    /// Local data directory (for WAL, cache, etc.)
    pub data_dir: PathBuf,

    /// Segment flush interval
    #[serde(with = "humantime_serde")]
    pub segment_flush_interval: Duration,

    /// Maximum segment size in bytes
    pub max_segment_size_bytes: usize,

    /// Hot tier retention (in-memory/SSD)
    #[serde(with = "humantime_serde")]
    pub hot_retention: Duration,

    /// Warm tier retention (before cold storage only)
    #[serde(with = "humantime_serde")]
    pub warm_retention: Duration,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            backend: StorageBackend::LocalFs {
                path: PathBuf::from("./data/segments"),
            },
            data_dir: PathBuf::from("./data"),
            segment_flush_interval: Duration::from_secs(10),
            max_segment_size_bytes: 64 * 1024 * 1024, // 64MB
            hot_retention: Duration::from_secs(12 * 3600), // 12h
            warm_retention: Duration::from_secs(7 * 24 * 3600), // 7d
        }
    }
}

/// Storage backend configuration
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum StorageBackend {
    /// Local filesystem
    LocalFs { path: PathBuf },

    /// S3-compatible object storage
    S3 {
        bucket: String,
        region: String,
        endpoint: Option<String>,
        access_key_id: Option<String>,
        secret_access_key: Option<String>,
    },

    /// In-memory (for testing)
    Memory,
}

/// Ingest configuration
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct IngestConfig {
    /// Maximum batch size for OTLP ingestion
    pub max_batch_size: usize,

    /// Channel buffer size for span processing
    pub channel_buffer_size: usize,

    /// WAL sync mode
    pub wal_sync_mode: WalSyncMode,

    /// Maximum WAL size before forced segment flush
    pub max_wal_size_bytes: usize,

    /// Normalise coding-agent and LLM-library telemetry with harness
    /// profiles (canonical sessions, tokens, cost; see
    /// docs/design/coding-harness-telemetry.md)
    pub profiles: bool,

    /// Directory of extra profile files (`*.toml`); a file named like a
    /// built-in profile replaces it
    pub profiles_dir: Option<std::path::PathBuf>,

    /// How many recent event ids to remember per server for dropping
    /// repeated deliveries (0 disables deduplication)
    pub dedupe_window: usize,
}

impl Default for IngestConfig {
    fn default() -> Self {
        Self {
            max_batch_size: 10_000,
            channel_buffer_size: 100_000,
            wal_sync_mode: WalSyncMode::Periodic,
            max_wal_size_bytes: 256 * 1024 * 1024, // 256MB
            profiles: true,
            profiles_dir: None,
            dedupe_window: 200_000,
        }
    }
}

/// WAL synchronization mode
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum WalSyncMode {
    /// Sync on every write (safest, slowest)
    Always,
    /// Periodic sync (default, good balance)
    Periodic,
    /// Never sync explicitly (fastest, relies on OS)
    Never,
}

/// Index configuration
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct IndexConfig {
    /// Time bucket granularity for partitioning
    #[serde(with = "humantime_serde")]
    pub time_bucket_granularity: Duration,

    /// Maximum memory for hot indexes
    pub max_index_memory_bytes: usize,

    /// Enable bf-tree (vs simple HashMap fallback)
    pub use_bftree: bool,
}

impl Default for IndexConfig {
    fn default() -> Self {
        Self {
            time_bucket_granularity: Duration::from_secs(6 * 3600), // 6h
            max_index_memory_bytes: 4 * 1024 * 1024 * 1024,         // 4GB
            use_bftree: false,                                      // Start with HashMap fallback
        }
    }
}

/// Compaction configuration
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct CompactionConfig {
    /// Whether compaction is enabled
    pub enabled: bool,

    /// Maximum number of segments before triggering compaction
    pub max_segments: usize,

    /// Maximum total size of segments before compaction (bytes)
    pub max_total_size_bytes: usize,

    /// Compact segments older than this threshold
    #[serde(with = "humantime_serde")]
    pub age_threshold: Duration,

    /// Minimum number of segments to merge in one compaction
    pub min_segments_to_merge: usize,

    /// Target size for merged segments (bytes)
    pub target_segment_size_bytes: usize,

    /// How often to check for compaction needs
    #[serde(with = "humantime_serde")]
    pub check_interval: Duration,
}

impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_segments: 100,
            max_total_size_bytes: 1024 * 1024 * 1024, // 1GB
            age_threshold: Duration::from_secs(3600), // 1 hour
            min_segments_to_merge: 4,
            target_segment_size_bytes: 128 * 1024 * 1024, // 128MB
            check_interval: Duration::from_secs(60),      // 1 minute
        }
    }
}

/// Node operational mode for distributed deployments
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeMode {
    /// Full mode: both ingest (OTLP) and query (HTTP) - default
    #[default]
    Full,
    /// Ingest only: OTLP receiver + distributed pipeline, no HTTP API
    IngestOnly,
    /// Query only: HTTP API + read-only hot WAL access, no OTLP
    QueryOnly,
}

/// Distributed mode configuration
///
/// Enables distributed hot WAL with S3 storage and Redis coordination
/// for sub-second visibility of ingested spans.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct DistributedConfig {
    /// Enable distributed mode (requires Redis and S3)
    pub enabled: bool,

    /// Redis connection URL for coordination
    pub redis_url: String,

    /// Node ID (auto-generated UUID if not specified)
    pub node_id: Option<String>,

    /// WAL flush interval (how often to flush buffer to S3)
    #[serde(with = "humantime_serde")]
    pub wal_flush_interval: Duration,

    /// Hot window duration (how long WAL files remain queryable)
    #[serde(with = "humantime_serde")]
    pub hot_window: Duration,

    /// S3 prefix for WAL files
    pub wal_prefix: String,

    /// Enable compaction (moves hot WAL to cold segments)
    pub compaction_enabled: bool,

    /// Compaction interval
    #[serde(with = "humantime_serde")]
    pub compaction_interval: Duration,

    /// Node mode for distributed operation
    pub node_mode: NodeMode,
}

impl Default for DistributedConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            redis_url: "redis://127.0.0.1:6379".to_string(),
            node_id: None,
            wal_flush_interval: Duration::from_millis(100),
            hot_window: Duration::from_secs(30),
            wal_prefix: "hot-wal".to_string(),
            compaction_enabled: true,
            compaction_interval: Duration::from_secs(10),
            node_mode: NodeMode::Full,
        }
    }
}

// humantime_serde for Duration serialization
mod humantime_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::time::Duration;

    pub fn serialize<S>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let millis = duration.as_millis();
        if millis < 1000 || !millis.is_multiple_of(1000) {
            format!("{}ms", millis).serialize(serializer)
        } else {
            format!("{}s", duration.as_secs()).serialize(serializer)
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Duration, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        // Handle 'ms' suffix for milliseconds
        if s.ends_with("ms") {
            let num: u64 = s[..s.len() - 2].parse().map_err(serde::de::Error::custom)?;
            return Ok(Duration::from_millis(num));
        }
        // Simple parsing: look for 's', 'm', 'h', 'd' suffix
        let (num, unit) = s.split_at(s.len() - 1);
        let num: u64 = num.parse().map_err(serde::de::Error::custom)?;
        let secs = match unit {
            "s" => num,
            "m" => num * 60,
            "h" => num * 3600,
            "d" => num * 86400,
            _ => return Err(serde::de::Error::custom("unknown duration unit")),
        };
        Ok(Duration::from_secs(secs))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = Config::default();
        assert_eq!(config.server.otlp_address, "0.0.0.0:4317");
        assert_eq!(config.ingest.max_batch_size, 10_000);
        // TLS disabled by default
        assert!(!config.tls.enabled);
        // Auth enabled by default (production safe)
        assert!(config.auth.enabled);
    }

    #[test]
    fn test_config_serialization() {
        let config = Config::default();
        let json = serde_json::to_string_pretty(&config).unwrap();
        let parsed: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.server.otlp_address, config.server.otlp_address);
        assert_eq!(parsed.tls.enabled, config.tls.enabled);
        assert_eq!(parsed.auth.enabled, config.auth.enabled);
    }

    #[test]
    fn test_partial_config_uses_defaults() {
        let parsed: Config =
            serde_json::from_str(r#"{"server": {"http_address": "127.0.0.1:1"}}"#).unwrap();
        assert_eq!(parsed.server.http_address, "127.0.0.1:1");
        assert_eq!(parsed.server.otlp_address, "0.0.0.0:4317");
        assert!(parsed.auth.enabled);
        assert_eq!(
            parsed.storage.segment_flush_interval,
            Duration::from_secs(10)
        );
    }

    #[test]
    fn test_duration_round_trip_keeps_millis() {
        let mut config = Config::default();
        config.storage.segment_flush_interval = Duration::from_millis(1500);
        let json = serde_json::to_string(&config).unwrap();
        let parsed: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(
            parsed.storage.segment_flush_interval,
            Duration::from_millis(1500)
        );
    }

    #[test]
    fn test_tls_config_default() {
        let tls = TlsConfig::default();
        assert!(!tls.enabled);
        assert!(!tls.require_client_cert);
        assert!(tls.ca_cert_path.is_none());
    }

    #[test]
    fn test_auth_config_default() {
        let auth = AuthConfig::default();
        assert!(auth.enabled);
        assert!(auth.api_keys.is_empty());
        assert!(auth.public_paths.contains(&"/health".to_string()));
        assert!(auth.public_paths.contains(&"/metrics".to_string()));
    }

    #[test]
    fn test_ingest_key_config_forms() {
        let hash = "a".repeat(64);
        let keys: Vec<IngestKeyConfig> = serde_json::from_value(serde_json::json!([
            { "project": "a", "key": "secret" },
            { "project": "b", "key_sha256": format!("sha256:{}", hash) },
            "c=plain",
            format!("d=sha256:{}", hash.to_uppercase()),
        ]))
        .unwrap();
        assert_eq!(keys[0].key.as_deref(), Some("secret"));
        assert_eq!(keys[1].key_sha256.as_deref(), Some(hash.as_str()));
        assert_eq!(
            (keys[2].project.as_str(), keys[2].key.as_deref()),
            ("c", Some("plain"))
        );
        assert_eq!(keys[3].key_sha256.as_deref(), Some(hash.as_str()));

        // Round trip through the serialized (table) form
        let text = serde_json::to_string(&keys).unwrap();
        let back: Vec<IngestKeyConfig> = serde_json::from_str(&text).unwrap();
        assert_eq!(back, keys);

        for bad in [
            serde_json::json!({ "project": "a" }),
            serde_json::json!({ "project": "a", "key": "k", "key_sha256": hash }),
            serde_json::json!({ "project": "", "key": "k" }),
            serde_json::json!({ "project": "a", "key_sha256": "abc" }),
            serde_json::json!("no-equals-sign"),
        ] {
            assert!(
                serde_json::from_value::<IngestKeyConfig>(bad.clone()).is_err(),
                "{}",
                bad
            );
        }
    }
}
