//! WAL Coordinator using Redis
//!
//! Coordinates distributed WAL operations across multiple ingest nodes:
//! - Node registration and heartbeats
//! - WAL file metadata storage and discovery
//! - Sequence number tracking per node
//! - Cleanup of expired files

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use lmql_core::{Error, Result};
use redis::aio::MultiplexedConnection;
use redis::AsyncCommands;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;
use tracing::{debug, info, instrument, warn};

use crate::distributed_wal::WalFileMeta;
use serde::{Deserialize, Serialize};

/// Information about a shard replica
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShardReplicaInfo {
    /// Shard ID this replica belongs to
    pub shard_id: u32,
    /// Unique replica ID
    pub replica_id: String,
    /// Node ID hosting this replica
    pub node_id: String,
    /// Whether this is the primary replica
    pub is_primary: bool,
    /// Last sync timestamp (milliseconds since epoch)
    pub last_sync_ms: i64,
    /// Replication lag in milliseconds
    pub lag_ms: i64,
}

/// Redis key prefixes
const NODES_SET: &str = "lmql:wal:nodes";
const FILES_ZSET: &str = "lmql:wal:files"; // Sorted set by timestamp
const NODE_SEQ_PREFIX: &str = "lmql:wal:seq";
const NODE_HEARTBEAT_PREFIX: &str = "lmql:wal:heartbeat";
const FILE_META_PREFIX: &str = "lmql:wal:meta";
const SHARD_REPLICAS_PREFIX: &str = "lmql:shard:replicas"; // Set per shard
const REPLICA_META_PREFIX: &str = "lmql:replica:meta";

/// Heartbeat interval (nodes update their heartbeat this often)
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);

/// Node considered dead after this many missed heartbeats
const NODE_TIMEOUT: Duration = Duration::from_secs(30);

/// Trait for WAL coordination
#[async_trait]
pub trait WalCoordinatorTrait: Send + Sync {
    /// Register a node with the coordinator
    async fn register_node(&self, node_id: &str) -> Result<()>;

    /// Unregister a node
    async fn unregister_node(&self, node_id: &str) -> Result<()>;

    /// Get the current sequence number for a node
    async fn get_node_sequence(&self, node_id: &str) -> Result<Option<u64>>;

    /// Register a new WAL file
    async fn register_wal_file(&self, meta: &WalFileMeta) -> Result<()>;

    /// Remove a WAL file from coordination
    async fn remove_wal_file(&self, key: &str) -> Result<()>;

    /// List all current WAL files
    async fn list_wal_files(&self) -> Result<Vec<WalFileMeta>>;

    /// List WAL files created before the given cutoff
    async fn list_expired_files(&self, cutoff: DateTime<Utc>) -> Result<Vec<WalFileMeta>>;

    /// Send heartbeat for a node
    async fn heartbeat(&self, node_id: &str) -> Result<()>;

    /// List all active nodes
    async fn list_active_nodes(&self) -> Result<Vec<String>>;

    // =========================================================================
    // Shard Replica Methods
    // =========================================================================

    /// Register a shard replica
    async fn register_shard_replica(&self, info: &ShardReplicaInfo) -> Result<()>;

    /// Unregister a shard replica
    async fn unregister_shard_replica(&self, shard_id: u32, replica_id: &str) -> Result<()>;

    /// List replicas for a shard
    async fn list_shard_replicas(&self, shard_id: u32) -> Result<Vec<ShardReplicaInfo>>;

    /// Promote a replica to primary
    async fn promote_replica(&self, shard_id: u32, replica_id: &str) -> Result<()>;

    /// Update replica sync status
    async fn update_replica_sync(
        &self,
        shard_id: u32,
        replica_id: &str,
        last_sync_ms: i64,
        lag_ms: i64,
    ) -> Result<()>;
}

/// Redis-based WAL coordinator
pub struct WalCoordinator {
    /// Redis connection
    conn: RwLock<MultiplexedConnection>,

    /// Heartbeat interval
    heartbeat_interval: Duration,
}

impl WalCoordinator {
    /// Create a new coordinator connected to Redis
    #[instrument(skip_all, fields(redis_url))]
    pub async fn new(redis_url: &str) -> Result<Self> {
        let client = redis::Client::open(redis_url)
            .map_err(|e| Error::Internal(format!("Failed to create Redis client: {}", e)))?;

        let conn = client
            .get_multiplexed_async_connection()
            .await
            .map_err(|e| Error::Internal(format!("Failed to connect to Redis: {}", e)))?;

        info!("Connected to Redis for WAL coordination");

        Ok(Self {
            conn: RwLock::new(conn),
            heartbeat_interval: HEARTBEAT_INTERVAL,
        })
    }

    /// Start background heartbeat task for a node
    pub fn start_heartbeat_task(self: Arc<Self>, node_id: String) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(self.heartbeat_interval);
            loop {
                ticker.tick().await;
                if let Err(e) = self.heartbeat(&node_id).await {
                    warn!(error = %e, node_id = %node_id, "Failed to send heartbeat");
                }
            }
        })
    }

    /// Get file metadata from Redis
    async fn get_file_meta(&self, key: &str) -> Result<Option<WalFileMeta>> {
        let meta_key = format!("{}:{}", FILE_META_PREFIX, key);
        let mut conn = self.conn.write().await;

        let data: Option<HashMap<String, String>> = conn
            .hgetall(&meta_key)
            .await
            .map_err(|e| Error::Internal(format!("Redis HGETALL failed: {}", e)))?;

        match data {
            Some(map) if !map.is_empty() => {
                let meta = WalFileMeta {
                    node_id: map.get("node_id").cloned().unwrap_or_default(),
                    key: map.get("key").cloned().unwrap_or_default(),
                    created_at: map
                        .get("created_at")
                        .and_then(|s| s.parse::<i64>().ok())
                        .map(|ts| DateTime::from_timestamp_millis(ts).unwrap_or_default())
                        .unwrap_or_default(),
                    span_count: map
                        .get("span_count")
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0),
                    size_bytes: map
                        .get("size_bytes")
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0),
                };
                Ok(Some(meta))
            }
            _ => Ok(None),
        }
    }
}

#[async_trait]
impl WalCoordinatorTrait for WalCoordinator {
    #[instrument(skip(self))]
    async fn register_node(&self, node_id: &str) -> Result<()> {
        let mut conn = self.conn.write().await;

        // Add to nodes set
        let _: () = conn
            .sadd(NODES_SET, node_id)
            .await
            .map_err(|e| Error::Internal(format!("Redis SADD failed: {}", e)))?;

        // Set initial heartbeat
        let heartbeat_key = format!("{}:{}", NODE_HEARTBEAT_PREFIX, node_id);
        let now = Utc::now().timestamp_millis();
        let _: () = conn
            .set(&heartbeat_key, now)
            .await
            .map_err(|e| Error::Internal(format!("Redis SET failed: {}", e)))?;

        info!(node_id = %node_id, "Node registered with coordinator");
        Ok(())
    }

    #[instrument(skip(self))]
    async fn unregister_node(&self, node_id: &str) -> Result<()> {
        let mut conn = self.conn.write().await;

        // Remove from nodes set
        let _: () = conn
            .srem(NODES_SET, node_id)
            .await
            .map_err(|e| Error::Internal(format!("Redis SREM failed: {}", e)))?;

        // Remove heartbeat
        let heartbeat_key = format!("{}:{}", NODE_HEARTBEAT_PREFIX, node_id);
        let _: () = conn
            .del(&heartbeat_key)
            .await
            .map_err(|e| Error::Internal(format!("Redis DEL failed: {}", e)))?;

        info!(node_id = %node_id, "Node unregistered from coordinator");
        Ok(())
    }

    #[instrument(skip(self))]
    async fn get_node_sequence(&self, node_id: &str) -> Result<Option<u64>> {
        let mut conn = self.conn.write().await;
        let seq_key = format!("{}:{}", NODE_SEQ_PREFIX, node_id);

        let seq: Option<u64> = conn
            .get(&seq_key)
            .await
            .map_err(|e| Error::Internal(format!("Redis GET failed: {}", e)))?;

        Ok(seq)
    }

    #[instrument(skip(self))]
    async fn register_wal_file(&self, meta: &WalFileMeta) -> Result<()> {
        let mut conn = self.conn.write().await;

        // Add to sorted set (score = timestamp for range queries)
        let score = meta.created_at.timestamp_millis() as f64;
        let _: () = conn
            .zadd(FILES_ZSET, &meta.key, score)
            .await
            .map_err(|e| Error::Internal(format!("Redis ZADD failed: {}", e)))?;

        // Store metadata
        let meta_key = format!("{}:{}", FILE_META_PREFIX, meta.key);
        let _: () = conn
            .hset_multiple(
                &meta_key,
                &[
                    ("node_id", meta.node_id.as_str()),
                    ("key", meta.key.as_str()),
                    (
                        "created_at",
                        &meta.created_at.timestamp_millis().to_string(),
                    ),
                    ("span_count", &meta.span_count.to_string()),
                    ("size_bytes", &meta.size_bytes.to_string()),
                ],
            )
            .await
            .map_err(|e| Error::Internal(format!("Redis HSET failed: {}", e)))?;

        // Update node sequence
        let seq_key = format!("{}:{}", NODE_SEQ_PREFIX, meta.node_id);
        let _: () = conn
            .incr(&seq_key, 1u64)
            .await
            .map_err(|e| Error::Internal(format!("Redis INCR failed: {}", e)))?;

        debug!(key = %meta.key, "WAL file registered");
        Ok(())
    }

    #[instrument(skip(self))]
    async fn remove_wal_file(&self, key: &str) -> Result<()> {
        let mut conn = self.conn.write().await;

        // Remove from sorted set
        let _: () = conn
            .zrem(FILES_ZSET, key)
            .await
            .map_err(|e| Error::Internal(format!("Redis ZREM failed: {}", e)))?;

        // Remove metadata
        let meta_key = format!("{}:{}", FILE_META_PREFIX, key);
        let _: () = conn
            .del(&meta_key)
            .await
            .map_err(|e| Error::Internal(format!("Redis DEL failed: {}", e)))?;

        debug!(key = %key, "WAL file removed from coordinator");
        Ok(())
    }

    #[instrument(skip(self))]
    async fn list_wal_files(&self) -> Result<Vec<WalFileMeta>> {
        let mut conn = self.conn.write().await;

        // Get all keys from sorted set
        let keys: Vec<String> = conn
            .zrange(FILES_ZSET, 0, -1)
            .await
            .map_err(|e| Error::Internal(format!("Redis ZRANGE failed: {}", e)))?;

        drop(conn); // Release lock for parallel metadata fetches

        let mut files = Vec::with_capacity(keys.len());
        for key in keys {
            if let Some(meta) = self.get_file_meta(&key).await? {
                files.push(meta);
            }
        }

        Ok(files)
    }

    #[instrument(skip(self))]
    async fn list_expired_files(&self, cutoff: DateTime<Utc>) -> Result<Vec<WalFileMeta>> {
        let mut conn = self.conn.write().await;

        // Get keys with score (timestamp) less than cutoff
        let cutoff_score = cutoff.timestamp_millis() as f64;
        let keys: Vec<String> = conn
            .zrangebyscore(FILES_ZSET, 0f64, cutoff_score)
            .await
            .map_err(|e| Error::Internal(format!("Redis ZRANGEBYSCORE failed: {}", e)))?;

        drop(conn);

        let mut files = Vec::with_capacity(keys.len());
        for key in keys {
            if let Some(meta) = self.get_file_meta(&key).await? {
                files.push(meta);
            }
        }

        Ok(files)
    }

    #[instrument(skip(self))]
    async fn heartbeat(&self, node_id: &str) -> Result<()> {
        let mut conn = self.conn.write().await;

        let heartbeat_key = format!("{}:{}", NODE_HEARTBEAT_PREFIX, node_id);
        let now = Utc::now().timestamp_millis();
        let _: () = conn
            .set(&heartbeat_key, now)
            .await
            .map_err(|e| Error::Internal(format!("Redis SET failed: {}", e)))?;

        Ok(())
    }

    #[instrument(skip(self))]
    async fn list_active_nodes(&self) -> Result<Vec<String>> {
        let mut conn = self.conn.write().await;

        let nodes: Vec<String> = conn
            .smembers(NODES_SET)
            .await
            .map_err(|e| Error::Internal(format!("Redis SMEMBERS failed: {}", e)))?;

        let now = Utc::now().timestamp_millis();
        let timeout_ms = NODE_TIMEOUT.as_millis() as i64;

        let mut active = Vec::new();
        for node_id in nodes {
            let heartbeat_key = format!("{}:{}", NODE_HEARTBEAT_PREFIX, node_id);
            let last_heartbeat: Option<i64> = conn
                .get(&heartbeat_key)
                .await
                .map_err(|e| Error::Internal(format!("Redis GET failed: {}", e)))?;

            if let Some(ts) = last_heartbeat {
                if now - ts < timeout_ms {
                    active.push(node_id);
                }
            }
        }

        Ok(active)
    }

    // =========================================================================
    // Shard Replica Methods
    // =========================================================================

    #[instrument(skip(self))]
    async fn register_shard_replica(&self, info: &ShardReplicaInfo) -> Result<()> {
        let mut conn = self.conn.write().await;

        // Add to shard's replicas set
        let replicas_key = format!("{}:{}", SHARD_REPLICAS_PREFIX, info.shard_id);
        let _: () = conn
            .sadd(&replicas_key, &info.replica_id)
            .await
            .map_err(|e| Error::Internal(format!("Redis SADD failed: {}", e)))?;

        // Store replica metadata
        let meta_key = format!(
            "{}:{}:{}",
            REPLICA_META_PREFIX, info.shard_id, info.replica_id
        );
        let shard_id_str = info.shard_id.to_string();
        let is_primary_str = if info.is_primary {
            "1".to_string()
        } else {
            "0".to_string()
        };
        let last_sync_str = info.last_sync_ms.to_string();
        let lag_str = info.lag_ms.to_string();
        let _: () = conn
            .hset_multiple(
                &meta_key,
                &[
                    ("shard_id", &shard_id_str),
                    ("replica_id", &info.replica_id),
                    ("node_id", &info.node_id),
                    ("is_primary", &is_primary_str),
                    ("last_sync_ms", &last_sync_str),
                    ("lag_ms", &lag_str),
                ],
            )
            .await
            .map_err(|e| Error::Internal(format!("Redis HSET failed: {}", e)))?;

        info!(
            shard_id = info.shard_id,
            replica_id = %info.replica_id,
            is_primary = info.is_primary,
            "Registered shard replica"
        );
        Ok(())
    }

    #[instrument(skip(self))]
    async fn unregister_shard_replica(&self, shard_id: u32, replica_id: &str) -> Result<()> {
        let mut conn = self.conn.write().await;

        // Remove from shard's replicas set
        let replicas_key = format!("{}:{}", SHARD_REPLICAS_PREFIX, shard_id);
        let _: () = conn
            .srem(&replicas_key, replica_id)
            .await
            .map_err(|e| Error::Internal(format!("Redis SREM failed: {}", e)))?;

        // Remove metadata
        let meta_key = format!("{}:{}:{}", REPLICA_META_PREFIX, shard_id, replica_id);
        let _: () = conn
            .del(&meta_key)
            .await
            .map_err(|e| Error::Internal(format!("Redis DEL failed: {}", e)))?;

        info!(shard_id = shard_id, replica_id = %replica_id, "Unregistered shard replica");
        Ok(())
    }

    #[instrument(skip(self))]
    async fn list_shard_replicas(&self, shard_id: u32) -> Result<Vec<ShardReplicaInfo>> {
        let mut conn = self.conn.write().await;

        let replicas_key = format!("{}:{}", SHARD_REPLICAS_PREFIX, shard_id);
        let replica_ids: Vec<String> = conn
            .smembers(&replicas_key)
            .await
            .map_err(|e| Error::Internal(format!("Redis SMEMBERS failed: {}", e)))?;

        let mut replicas = Vec::with_capacity(replica_ids.len());
        for replica_id in replica_ids {
            let meta_key = format!("{}:{}:{}", REPLICA_META_PREFIX, shard_id, replica_id);
            let data: Option<HashMap<String, String>> = conn
                .hgetall(&meta_key)
                .await
                .map_err(|e| Error::Internal(format!("Redis HGETALL failed: {}", e)))?;

            if let Some(map) = data {
                if !map.is_empty() {
                    let info = ShardReplicaInfo {
                        shard_id,
                        replica_id: map.get("replica_id").cloned().unwrap_or_default(),
                        node_id: map.get("node_id").cloned().unwrap_or_default(),
                        is_primary: map.get("is_primary").map(|s| s == "1").unwrap_or(false),
                        last_sync_ms: map
                            .get("last_sync_ms")
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(0),
                        lag_ms: map.get("lag_ms").and_then(|s| s.parse().ok()).unwrap_or(0),
                    };
                    replicas.push(info);
                }
            }
        }

        Ok(replicas)
    }

    #[instrument(skip(self))]
    async fn promote_replica(&self, shard_id: u32, replica_id: &str) -> Result<()> {
        let mut conn = self.conn.write().await;

        // Get all replicas for this shard
        let replicas_key = format!("{}:{}", SHARD_REPLICAS_PREFIX, shard_id);
        let replica_ids: Vec<String> = conn
            .smembers(&replicas_key)
            .await
            .map_err(|e| Error::Internal(format!("Redis SMEMBERS failed: {}", e)))?;

        // Demote current primary(s) and promote the specified replica
        for rid in &replica_ids {
            let meta_key = format!("{}:{}:{}", REPLICA_META_PREFIX, shard_id, rid);
            let is_primary = if rid == replica_id { "1" } else { "0" };
            let _: () = conn
                .hset(&meta_key, "is_primary", is_primary)
                .await
                .map_err(|e| Error::Internal(format!("Redis HSET failed: {}", e)))?;
        }

        info!(shard_id = shard_id, replica_id = %replica_id, "Promoted replica to primary");
        Ok(())
    }

    #[instrument(skip(self))]
    async fn update_replica_sync(
        &self,
        shard_id: u32,
        replica_id: &str,
        last_sync_ms: i64,
        lag_ms: i64,
    ) -> Result<()> {
        let mut conn = self.conn.write().await;

        let meta_key = format!("{}:{}:{}", REPLICA_META_PREFIX, shard_id, replica_id);
        let _: () = conn
            .hset_multiple(
                &meta_key,
                &[
                    ("last_sync_ms", &last_sync_ms.to_string()),
                    ("lag_ms", &lag_ms.to_string()),
                ],
            )
            .await
            .map_err(|e| Error::Internal(format!("Redis HSET failed: {}", e)))?;

        debug!(shard_id = shard_id, replica_id = %replica_id, lag_ms = lag_ms, "Updated replica sync status");
        Ok(())
    }
}

/// Mock coordinator for testing (in-memory)
pub struct MockWalCoordinator {
    nodes: RwLock<HashMap<String, i64>>, // node_id -> last_heartbeat
    files: RwLock<Vec<WalFileMeta>>,
    sequences: RwLock<HashMap<String, u64>>,
    replicas: RwLock<HashMap<u32, Vec<ShardReplicaInfo>>>, // shard_id -> replicas
}

impl MockWalCoordinator {
    pub fn new() -> Self {
        Self {
            nodes: RwLock::new(HashMap::new()),
            files: RwLock::new(Vec::new()),
            sequences: RwLock::new(HashMap::new()),
            replicas: RwLock::new(HashMap::new()),
        }
    }
}

impl Default for MockWalCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl WalCoordinatorTrait for MockWalCoordinator {
    async fn register_node(&self, node_id: &str) -> Result<()> {
        let mut nodes = self.nodes.write().await;
        nodes.insert(node_id.to_string(), Utc::now().timestamp_millis());
        Ok(())
    }

    async fn unregister_node(&self, node_id: &str) -> Result<()> {
        let mut nodes = self.nodes.write().await;
        nodes.remove(node_id);
        Ok(())
    }

    async fn get_node_sequence(&self, node_id: &str) -> Result<Option<u64>> {
        let sequences = self.sequences.read().await;
        Ok(sequences.get(node_id).copied())
    }

    async fn register_wal_file(&self, meta: &WalFileMeta) -> Result<()> {
        let mut files = self.files.write().await;
        files.push(meta.clone());

        let mut sequences = self.sequences.write().await;
        *sequences.entry(meta.node_id.clone()).or_insert(0) += 1;

        Ok(())
    }

    async fn remove_wal_file(&self, key: &str) -> Result<()> {
        let mut files = self.files.write().await;
        files.retain(|f| f.key != key);
        Ok(())
    }

    async fn list_wal_files(&self) -> Result<Vec<WalFileMeta>> {
        let files = self.files.read().await;
        Ok(files.clone())
    }

    async fn list_expired_files(&self, cutoff: DateTime<Utc>) -> Result<Vec<WalFileMeta>> {
        let files = self.files.read().await;
        Ok(files
            .iter()
            .filter(|f| f.created_at < cutoff)
            .cloned()
            .collect())
    }

    async fn heartbeat(&self, node_id: &str) -> Result<()> {
        let mut nodes = self.nodes.write().await;
        nodes.insert(node_id.to_string(), Utc::now().timestamp_millis());
        Ok(())
    }

    async fn list_active_nodes(&self) -> Result<Vec<String>> {
        let nodes = self.nodes.read().await;
        Ok(nodes.keys().cloned().collect())
    }

    // =========================================================================
    // Shard Replica Methods
    // =========================================================================

    async fn register_shard_replica(&self, info: &ShardReplicaInfo) -> Result<()> {
        let mut replicas = self.replicas.write().await;
        let shard_replicas = replicas.entry(info.shard_id).or_insert_with(Vec::new);

        // Remove existing replica with same ID if present
        shard_replicas.retain(|r| r.replica_id != info.replica_id);
        shard_replicas.push(info.clone());

        Ok(())
    }

    async fn unregister_shard_replica(&self, shard_id: u32, replica_id: &str) -> Result<()> {
        let mut replicas = self.replicas.write().await;
        if let Some(shard_replicas) = replicas.get_mut(&shard_id) {
            shard_replicas.retain(|r| r.replica_id != replica_id);
        }
        Ok(())
    }

    async fn list_shard_replicas(&self, shard_id: u32) -> Result<Vec<ShardReplicaInfo>> {
        let replicas = self.replicas.read().await;
        Ok(replicas.get(&shard_id).cloned().unwrap_or_default())
    }

    async fn promote_replica(&self, shard_id: u32, replica_id: &str) -> Result<()> {
        let mut replicas = self.replicas.write().await;
        if let Some(shard_replicas) = replicas.get_mut(&shard_id) {
            for r in shard_replicas.iter_mut() {
                r.is_primary = r.replica_id == replica_id;
            }
        }
        Ok(())
    }

    async fn update_replica_sync(
        &self,
        shard_id: u32,
        replica_id: &str,
        last_sync_ms: i64,
        lag_ms: i64,
    ) -> Result<()> {
        let mut replicas = self.replicas.write().await;
        if let Some(shard_replicas) = replicas.get_mut(&shard_id) {
            if let Some(replica) = shard_replicas
                .iter_mut()
                .find(|r| r.replica_id == replica_id)
            {
                replica.last_sync_ms = last_sync_ms;
                replica.lag_ms = lag_ms;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_mock_coordinator_node_lifecycle() {
        let coord = MockWalCoordinator::new();

        // Register
        coord.register_node("node-1").await.unwrap();
        coord.register_node("node-2").await.unwrap();

        let nodes = coord.list_active_nodes().await.unwrap();
        assert_eq!(nodes.len(), 2);

        // Unregister
        coord.unregister_node("node-1").await.unwrap();

        let nodes = coord.list_active_nodes().await.unwrap();
        assert_eq!(nodes.len(), 1);
        assert!(nodes.contains(&"node-2".to_string()));
    }

    #[tokio::test]
    async fn test_mock_coordinator_file_lifecycle() {
        let coord = MockWalCoordinator::new();

        let meta = WalFileMeta {
            node_id: "node-1".to_string(),
            key: "hot-wal/node-1/wal_001.rkyv".to_string(),
            created_at: Utc::now(),
            span_count: 100,
            size_bytes: 1024,
        };

        // Register file
        coord.register_wal_file(&meta).await.unwrap();

        let files = coord.list_wal_files().await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].key, meta.key);

        // Check sequence was incremented
        let seq = coord.get_node_sequence("node-1").await.unwrap();
        assert_eq!(seq, Some(1));

        // Remove file
        coord.remove_wal_file(&meta.key).await.unwrap();

        let files = coord.list_wal_files().await.unwrap();
        assert!(files.is_empty());
    }

    #[tokio::test]
    async fn test_mock_coordinator_expired_files() {
        let coord = MockWalCoordinator::new();

        let old_meta = WalFileMeta {
            node_id: "node-1".to_string(),
            key: "old.rkyv".to_string(),
            created_at: Utc::now() - chrono::Duration::minutes(5),
            span_count: 100,
            size_bytes: 1024,
        };

        let new_meta = WalFileMeta {
            node_id: "node-1".to_string(),
            key: "new.rkyv".to_string(),
            created_at: Utc::now(),
            span_count: 100,
            size_bytes: 1024,
        };

        coord.register_wal_file(&old_meta).await.unwrap();
        coord.register_wal_file(&new_meta).await.unwrap();

        // Get expired files (older than 1 minute)
        let cutoff = Utc::now() - chrono::Duration::minutes(1);
        let expired = coord.list_expired_files(cutoff).await.unwrap();

        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].key, "old.rkyv");
    }
}
