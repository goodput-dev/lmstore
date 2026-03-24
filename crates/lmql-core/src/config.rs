//! LMQL Configuration

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

/// Main configuration for LMQL server
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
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
}


/// Server configuration
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerConfig {
    /// gRPC listen address for OTLP ingestion
    pub otlp_address: String,

    /// HTTP listen address for query API
    pub http_address: String,

    /// Metrics listen address
    pub metrics_address: String,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            otlp_address: "0.0.0.0:4317".into(),
            http_address: "0.0.0.0:8080".into(),
            metrics_address: "0.0.0.0:9090".into(),
        }
    }
}

/// Storage configuration
#[derive(Clone, Debug, Serialize, Deserialize)]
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
pub struct IngestConfig {
    /// Maximum batch size for OTLP ingestion
    pub max_batch_size: usize,

    /// Channel buffer size for span processing
    pub channel_buffer_size: usize,

    /// WAL sync mode
    pub wal_sync_mode: WalSyncMode,

    /// Maximum WAL size before forced segment flush
    pub max_wal_size_bytes: usize,
}

impl Default for IngestConfig {
    fn default() -> Self {
        Self {
            max_batch_size: 10_000,
            channel_buffer_size: 100_000,
            wal_sync_mode: WalSyncMode::Periodic,
            max_wal_size_bytes: 256 * 1024 * 1024, // 256MB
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
            max_index_memory_bytes: 4 * 1024 * 1024 * 1024, // 4GB
            use_bftree: false, // Start with HashMap fallback
        }
    }
}

/// Compaction configuration
#[derive(Clone, Debug, Serialize, Deserialize)]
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
            check_interval: Duration::from_secs(60), // 1 minute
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
        let secs = duration.as_secs();
        format!("{}s", secs).serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Duration, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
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
    }

    #[test]
    fn test_config_serialization() {
        let config = Config::default();
        let json = serde_json::to_string_pretty(&config).unwrap();
        let parsed: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.server.otlp_address, config.server.otlp_address);
    }
}
