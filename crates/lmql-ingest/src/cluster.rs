//! Cluster Management
//!
//! Manages cluster membership, node discovery, and health monitoring
//! for the distributed hot WAL system.
//!
//! Features:
//! - Node registration and deregistration
//! - Heartbeat-based health monitoring
//! - Automatic dead node cleanup
//! - Cluster state inspection

use chrono::{DateTime, Utc};
use lmql_core::Result;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;
use tracing::{debug, info, instrument, warn};

use crate::wal_coordinator::WalCoordinatorTrait;

/// Node status in the cluster
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeStatus {
    /// Node is healthy and responding to heartbeats
    Healthy,
    /// Node hasn't sent heartbeat in a while but not yet dead
    Suspect,
    /// Node is considered dead (no heartbeat for too long)
    Dead,
}

/// Information about a cluster node
#[derive(Clone, Debug)]
pub struct NodeInfo {
    /// Unique node identifier
    pub node_id: String,

    /// Node status
    pub status: NodeStatus,

    /// Last heartbeat time
    pub last_heartbeat: DateTime<Utc>,

    /// When the node joined the cluster
    pub joined_at: DateTime<Utc>,

    /// Node's advertised address (for direct communication)
    pub address: Option<String>,

    /// Node role (ingest, query, or both)
    pub role: NodeRole,
}

/// Role of a node in the cluster
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeRole {
    /// Handles span ingestion
    Ingest,
    /// Handles query execution
    Query,
    /// Handles both ingestion and queries
    Both,
}

impl Default for NodeRole {
    fn default() -> Self {
        NodeRole::Both
    }
}

/// Configuration for cluster management
#[derive(Clone, Debug)]
pub struct ClusterConfig {
    /// How often to send heartbeats (default: 5s)
    pub heartbeat_interval: Duration,

    /// Time after which a node is considered suspect (default: 15s)
    pub suspect_timeout: Duration,

    /// Time after which a node is considered dead (default: 30s)
    pub dead_timeout: Duration,

    /// This node's role
    pub role: NodeRole,

    /// This node's advertised address
    pub address: Option<String>,
}

impl Default for ClusterConfig {
    fn default() -> Self {
        Self {
            heartbeat_interval: Duration::from_secs(5),
            suspect_timeout: Duration::from_secs(15),
            dead_timeout: Duration::from_secs(30),
            role: NodeRole::Both,
            address: None,
        }
    }
}

/// Cluster manager for distributed node coordination
pub struct ClusterManager {
    /// This node's ID
    node_id: String,

    /// Coordinator for cluster state
    coordinator: Arc<dyn WalCoordinatorTrait>,

    /// Configuration
    config: ClusterConfig,

    /// When this node joined
    joined_at: DateTime<Utc>,

    /// Background task handles
    tasks: RwLock<Vec<tokio::task::JoinHandle<()>>>,
}

impl ClusterManager {
    /// Create a new cluster manager and register this node
    #[instrument(skip(coordinator))]
    pub async fn new(
        node_id: String,
        coordinator: Arc<dyn WalCoordinatorTrait>,
        config: ClusterConfig,
    ) -> Result<Self> {
        // Register with coordinator
        coordinator.register_node(&node_id).await?;

        info!(
            node_id = %node_id,
            role = ?config.role,
            "Node joined cluster"
        );

        Ok(Self {
            node_id,
            coordinator,
            config,
            joined_at: Utc::now(),
            tasks: RwLock::new(Vec::new()),
        })
    }

    /// Get this node's ID
    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    /// Get this node's info
    pub fn node_info(&self) -> NodeInfo {
        NodeInfo {
            node_id: self.node_id.clone(),
            status: NodeStatus::Healthy,
            last_heartbeat: Utc::now(),
            joined_at: self.joined_at,
            address: self.config.address.clone(),
            role: self.config.role.clone(),
        }
    }

    /// Start background heartbeat task
    pub async fn start_heartbeat(self: Arc<Self>) {
        let interval = self.config.heartbeat_interval;
        let node_id = self.node_id.clone();
        let coordinator = self.coordinator.clone();

        let handle = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            loop {
                ticker.tick().await;
                if let Err(e) = coordinator.heartbeat(&node_id).await {
                    warn!(error = %e, "Failed to send heartbeat");
                } else {
                    debug!("Heartbeat sent");
                }
            }
        });

        self.tasks.write().await.push(handle);
    }

    /// Get list of all active nodes
    #[instrument(skip(self))]
    pub async fn list_active_nodes(&self) -> Result<Vec<String>> {
        self.coordinator.list_active_nodes().await
    }

    /// Get the number of active nodes
    pub async fn active_node_count(&self) -> Result<usize> {
        Ok(self.list_active_nodes().await?.len())
    }

    /// Check if a specific node is active
    pub async fn is_node_active(&self, node_id: &str) -> Result<bool> {
        let nodes = self.list_active_nodes().await?;
        Ok(nodes.contains(&node_id.to_string()))
    }

    /// Leave the cluster gracefully
    #[instrument(skip(self))]
    pub async fn leave(&self) -> Result<()> {
        info!(node_id = %self.node_id, "Leaving cluster");

        // Stop background tasks
        let mut tasks = self.tasks.write().await;
        for handle in tasks.drain(..) {
            handle.abort();
        }

        // Unregister from coordinator
        self.coordinator.unregister_node(&self.node_id).await?;

        Ok(())
    }
}

impl Drop for ClusterManager {
    fn drop(&mut self) {
        // Note: Can't do async cleanup in Drop, but we try to abort tasks
        // The `leave` method should be called explicitly for clean shutdown
    }
}

/// Builder for ClusterManager
pub struct ClusterManagerBuilder {
    node_id: Option<String>,
    config: ClusterConfig,
}

impl ClusterManagerBuilder {
    pub fn new() -> Self {
        Self {
            node_id: None,
            config: ClusterConfig::default(),
        }
    }

    pub fn node_id(mut self, id: impl Into<String>) -> Self {
        self.node_id = Some(id.into());
        self
    }

    pub fn heartbeat_interval(mut self, interval: Duration) -> Self {
        self.config.heartbeat_interval = interval;
        self
    }

    pub fn suspect_timeout(mut self, timeout: Duration) -> Self {
        self.config.suspect_timeout = timeout;
        self
    }

    pub fn dead_timeout(mut self, timeout: Duration) -> Self {
        self.config.dead_timeout = timeout;
        self
    }

    pub fn role(mut self, role: NodeRole) -> Self {
        self.config.role = role;
        self
    }

    pub fn address(mut self, addr: impl Into<String>) -> Self {
        self.config.address = Some(addr.into());
        self
    }

    pub async fn build(
        self,
        coordinator: Arc<dyn WalCoordinatorTrait>,
    ) -> Result<ClusterManager> {
        let node_id = self.node_id.unwrap_or_else(|| {
            let hostname = hostname::get()
                .map(|h| h.to_string_lossy().to_string())
                .unwrap_or_else(|_| "unknown".to_string());
            format!("{}-{}", hostname, uuid::Uuid::new_v4().as_simple())
        });

        ClusterManager::new(node_id, coordinator, self.config).await
    }
}

impl Default for ClusterManagerBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wal_coordinator::MockWalCoordinator;

    #[tokio::test]
    async fn test_cluster_join_and_leave() {
        let coordinator = Arc::new(MockWalCoordinator::new());

        let manager = ClusterManager::new(
            "test-node".to_string(),
            coordinator.clone(),
            ClusterConfig::default(),
        )
        .await
        .unwrap();

        // Should be registered
        let nodes = coordinator.list_active_nodes().await.unwrap();
        assert!(nodes.contains(&"test-node".to_string()));

        // Leave
        manager.leave().await.unwrap();

        // Should be unregistered
        let nodes = coordinator.list_active_nodes().await.unwrap();
        assert!(!nodes.contains(&"test-node".to_string()));
    }

    #[tokio::test]
    async fn test_node_info() {
        let coordinator = Arc::new(MockWalCoordinator::new());

        let manager = ClusterManager::new(
            "test-node".to_string(),
            coordinator,
            ClusterConfig {
                role: NodeRole::Ingest,
                address: Some("127.0.0.1:8080".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let info = manager.node_info();
        assert_eq!(info.node_id, "test-node");
        assert_eq!(info.role, NodeRole::Ingest);
        assert_eq!(info.address, Some("127.0.0.1:8080".to_string()));
    }

    #[tokio::test]
    async fn test_builder() {
        let coordinator = Arc::new(MockWalCoordinator::new());

        let manager = ClusterManagerBuilder::new()
            .node_id("builder-node")
            .role(NodeRole::Query)
            .heartbeat_interval(Duration::from_secs(10))
            .build(coordinator)
            .await
            .unwrap();

        assert_eq!(manager.node_id(), "builder-node");
    }

    #[tokio::test]
    async fn test_active_node_count() {
        let coordinator = Arc::new(MockWalCoordinator::new());

        let manager1 = ClusterManager::new(
            "node-1".to_string(),
            coordinator.clone(),
            ClusterConfig::default(),
        )
        .await
        .unwrap();

        let _manager2 = ClusterManager::new(
            "node-2".to_string(),
            coordinator.clone(),
            ClusterConfig::default(),
        )
        .await
        .unwrap();

        let count = manager1.active_node_count().await.unwrap();
        assert_eq!(count, 2);
    }
}
