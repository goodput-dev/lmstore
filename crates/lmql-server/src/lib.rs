//! LMQL Server
//!
//! This crate provides:
//! - HTTP API for queries
//! - gRPC API for OTLP ingestion
//! - Server lifecycle management
//! - Rate limiting and authentication middleware
//! - Support for both local and distributed modes
//! - Worker draining for rolling restarts
//! - TLS/HTTPS support

pub mod api;
pub mod drain;
pub mod maintenance;
pub mod middleware;
pub mod scaling;
pub mod state;
pub mod tls;

use lmql_core::{Config, NodeMode, Result};
use lmql_ingest::{OtlpReceiver, SpanReceiver};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use tonic::transport::Server as TonicServer;
use tracing::{debug, error, info, warn};

use state::{PipelineMode, ServerState};

/// LMQL Server
pub struct Server {
    config: Config,
}

impl Server {
    /// Create a new server with the given configuration
    pub fn new(config: Config) -> Self {
        Self { config }
    }

    /// Start the server
    ///
    /// Based on node_mode:
    /// - Full: HTTP API + OTLP gRPC receiver
    /// - IngestOnly: OTLP gRPC receiver only
    /// - QueryOnly: HTTP API only
    ///
    /// Returns when the server is shut down.
    pub async fn start(&self) -> Result<()> {
        let node_mode = self.config.distributed.node_mode;
        let mode_str = if self.config.distributed.enabled {
            "distributed"
        } else {
            "local"
        };

        info!(
            node_mode = ?node_mode,
            mode = mode_str,
            http = %self.config.server.http_address,
            otlp = %self.config.server.otlp_address,
            "LMStore server starting"
        );

        // Initialize server state
        let state = match ServerState::new(self.config.clone()).await {
            Ok(s) => Arc::new(RwLock::new(s)),
            Err(e) => {
                error!("Failed to initialize server state: {}", e);
                return Err(e);
            }
        };

        // Scheduled storage maintenance (lease-coordinated across replicas).
        let maintenance_handle = self.start_maintenance(&state).await;

        // Recover from WAL if needed (only for local mode with ingest)
        if node_mode != NodeMode::QueryOnly {
            let state_guard = state.read().await;
            if let PipelineMode::Local(pipeline) = &state_guard.pipeline {
                let mut pipeline = pipeline.write().await;
                match pipeline.recover().await {
                    Ok(result) => {
                        if result.spans_recovered > 0 {
                            info!(
                                spans = result.spans_recovered,
                                entries = result.wal_entries,
                                "Recovered spans from WAL"
                            );
                        }
                    }
                    Err(e) => {
                        error!(error = %e, "WAL recovery failed");
                    }
                }
            }
            // Distributed mode: no recovery needed (WAL is in S3)
        }

        // Start OTLP receiver if not QueryOnly mode
        let grpc_handle = if node_mode != NodeMode::QueryOnly {
            Some(self.start_otlp_receiver(&state).await?)
        } else {
            None
        };

        // Start HTTP server if not IngestOnly mode
        if node_mode != NodeMode::IngestOnly {
            self.start_http_server(&state).await?;
        } else {
            // IngestOnly: wait for shutdown signal
            info!("IngestOnly mode: waiting for shutdown signal");
            shutdown_signal().await;
        }

        // Cleanup
        if let Some(handle) = maintenance_handle {
            handle.abort();
        }
        if let Some(handles) = grpc_handle {
            handles.0.abort();
            handles.1.abort();
        }

        Ok(())
    }

    /// Start the maintenance schedule, if enabled.
    async fn start_maintenance(
        &self,
        state: &Arc<RwLock<ServerState>>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        if !self.config.maintenance.enabled {
            info!("Scheduled storage maintenance disabled");
            return None;
        }
        info!(
            interval_secs = self.config.maintenance.interval.as_secs(),
            "Scheduled storage maintenance enabled"
        );
        Some(state.read().await.maintenance.spawn_schedule())
    }

    /// Start the OTLP gRPC receiver and pipeline consumer
    async fn start_otlp_receiver(
        &self,
        state: &Arc<RwLock<ServerState>>,
    ) -> Result<(tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>)> {
        // Create OTLP receiver channel
        let buffer_size = self.config.ingest.channel_buffer_size;
        let (mut span_rx, span_tx) = SpanReceiver::new(buffer_size);

        // Create OTLP receiver service
        let otlp_receiver = OtlpReceiver::new(span_tx, "default");

        // Parse OTLP address
        let otlp_addr: SocketAddr = self
            .config
            .server
            .otlp_address
            .parse()
            .map_err(|e| lmql_core::Error::Config(format!("Invalid OTLP address: {}", e)))?;

        // Build gRPC server with optional TLS
        let tls_enabled = self.config.tls.enabled;
        let tls_config = if tls_enabled {
            Some(
                tls::build_grpc_tls_config(&self.config.tls)
                    .map_err(|e| lmql_core::Error::Config(format!("gRPC TLS error: {}", e)))?,
            )
        } else {
            None
        };

        // Start gRPC server for OTLP
        let grpc_handle = tokio::spawn(async move {
            if tls_enabled {
                info!("OTLP gRPC server (TLS) listening on {}", otlp_addr);
            } else {
                info!("OTLP gRPC server listening on {}", otlp_addr);
            }

            let mut builder = TonicServer::builder();
            if let Some(tls) = tls_config {
                builder = builder
                    .tls_config(tls)
                    .expect("Failed to configure gRPC TLS");
            }

            if let Err(e) = builder
                .add_service(otlp_receiver.into_service())
                .serve(otlp_addr)
                .await
            {
                error!("gRPC server error: {}", e);
            }
        });

        // Spawn pipeline consumer task
        let state_for_consumer = state.clone();
        let consumer_handle = tokio::spawn(async move {
            debug!("Pipeline consumer started");
            while let Some(spans) = span_rx.recv().await {
                let span_count = spans.len();
                let state = state_for_consumer.read().await;

                match &state.pipeline {
                    PipelineMode::Local(pipeline) => {
                        let mut pipeline = pipeline.write().await;
                        match pipeline.ingest(spans).await {
                            Ok(result) => {
                                debug!(
                                    spans = span_count,
                                    valid = result.validation_stats.valid,
                                    rejected = result.validation_stats.rejected,
                                    "Ingested spans (local)"
                                );
                            }
                            Err(e) => {
                                warn!(error = %e, "Local ingest error");
                            }
                        }
                    }
                    PipelineMode::Distributed(pipeline) => {
                        let mut pipeline = pipeline.write().await;
                        match pipeline.ingest(spans).await {
                            Ok(result) => {
                                debug!(
                                    spans = span_count,
                                    valid = result.validation_stats.valid,
                                    hot = result.hot_span_count,
                                    "Ingested spans (distributed)"
                                );
                            }
                            Err(e) => {
                                warn!(error = %e, "Distributed ingest error");
                            }
                        }
                    }
                    PipelineMode::ReadOnly(_) | PipelineMode::None => {
                        warn!("Received spans in query-only mode, ignoring");
                    }
                }
            }
            debug!("Pipeline consumer stopped");
        });

        Ok((grpc_handle, consumer_handle))
    }

    /// Start the HTTP server
    async fn start_http_server(&self, state: &Arc<RwLock<ServerState>>) -> Result<()> {
        // Build HTTP router
        let app = api::router_with_config(
            state.clone(),
            middleware::RateLimitConfig::default(),
            self.config.auth.clone(),
        );

        // Parse HTTP address
        let http_addr: SocketAddr = self
            .config
            .server
            .http_address
            .parse()
            .map_err(|e| lmql_core::Error::Config(format!("Invalid HTTP address: {}", e)))?;

        // Check if TLS is enabled
        if self.config.tls.enabled {
            info!(
                addr = %http_addr,
                cert = %self.config.tls.cert_path.display(),
                "Starting HTTPS server with TLS"
            );

            let rustls_config = tls::build_server_config(&self.config.tls)
                .map_err(|e| lmql_core::Error::Config(format!("TLS configuration error: {}", e)))?;

            let tls_config = axum_server::tls_rustls::RustlsConfig::from_config(
                std::sync::Arc::new(rustls_config),
            );

            axum_server::bind_rustls(http_addr, tls_config)
                .serve(app.into_make_service())
                .await
                .map_err(|e| lmql_core::Error::Internal(format!("HTTPS server error: {}", e)))?;
        } else {
            // Start HTTP server (no TLS)
            let listener = TcpListener::bind(http_addr).await.map_err(|e| {
                lmql_core::Error::Config(format!("Failed to bind HTTP server: {}", e))
            })?;

            info!("HTTP server listening on {}", http_addr);

            // Run the HTTP server (blocks until shutdown)
            axum::serve(listener, app)
                .await
                .map_err(|e| lmql_core::Error::Internal(format!("Server error: {}", e)))?;
        }

        Ok(())
    }

    /// Start the server with graceful shutdown
    pub async fn start_with_shutdown(
        &self,
        shutdown_signal: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> Result<()> {
        let node_mode = self.config.distributed.node_mode;
        let mode_str = if self.config.distributed.enabled {
            "distributed"
        } else {
            "local"
        };

        info!(
            node_mode = ?node_mode,
            mode = mode_str,
            http = %self.config.server.http_address,
            otlp = %self.config.server.otlp_address,
            "LMStore server starting"
        );

        // Initialize server state
        let state = match ServerState::new(self.config.clone()).await {
            Ok(s) => Arc::new(RwLock::new(s)),
            Err(e) => {
                error!("Failed to initialize server state: {}", e);
                return Err(e);
            }
        };

        // Scheduled storage maintenance (lease-coordinated across replicas).
        let maintenance_handle = self.start_maintenance(&state).await;

        // Recover from WAL if needed (only for local mode with ingest)
        if node_mode != NodeMode::QueryOnly {
            let state_guard = state.read().await;
            if let PipelineMode::Local(pipeline) = &state_guard.pipeline {
                let mut pipeline = pipeline.write().await;
                match pipeline.recover().await {
                    Ok(result) => {
                        if result.spans_recovered > 0 {
                            info!(
                                spans = result.spans_recovered,
                                entries = result.wal_entries,
                                "Recovered spans from WAL"
                            );
                        }
                    }
                    Err(e) => {
                        error!(error = %e, "WAL recovery failed");
                    }
                }
            }
            // Distributed mode: no recovery needed (WAL is in S3)
        }

        // Create shutdown channel for coordinated shutdown
        let (shutdown_tx, _shutdown_rx) = tokio::sync::broadcast::channel::<()>(1);

        // Start OTLP receiver if not QueryOnly mode
        let grpc_handle = if node_mode != NodeMode::QueryOnly {
            Some(
                self.start_otlp_receiver_with_shutdown(&state, shutdown_tx.subscribe())
                    .await?,
            )
        } else {
            None
        };

        // Start HTTP server if not IngestOnly mode
        if node_mode != NodeMode::IngestOnly {
            self.start_http_server_with_shutdown(&state, shutdown_signal, shutdown_tx)
                .await?;
        } else {
            // IngestOnly: wait for shutdown signal
            info!("IngestOnly mode: waiting for shutdown signal");
            shutdown_signal.await;
            info!("Shutdown signal received");

            // Signal other components to shut down
            let _ = shutdown_tx.send(());

            // Graceful shutdown
            self.graceful_shutdown(&state).await;
        }

        if let Some(handle) = maintenance_handle {
            handle.abort();
        }

        // Wait for background tasks to complete
        if let Some(handles) = grpc_handle {
            let _ = handles.0.await;
            handles.1.abort();
        }

        Ok(())
    }

    /// Start the OTLP receiver with shutdown support
    async fn start_otlp_receiver_with_shutdown(
        &self,
        state: &Arc<RwLock<ServerState>>,
        mut grpc_shutdown_rx: tokio::sync::broadcast::Receiver<()>,
    ) -> Result<(tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>)> {
        // Create OTLP receiver channel
        let buffer_size = self.config.ingest.channel_buffer_size;
        let (mut span_rx, span_tx) = SpanReceiver::new(buffer_size);

        // Create OTLP receiver service
        let otlp_receiver = OtlpReceiver::new(span_tx, "default");

        // Parse OTLP address
        let otlp_addr: SocketAddr = self
            .config
            .server
            .otlp_address
            .parse()
            .map_err(|e| lmql_core::Error::Config(format!("Invalid OTLP address: {}", e)))?;

        // Build gRPC server with optional TLS
        let tls_enabled = self.config.tls.enabled;
        let tls_config = if tls_enabled {
            Some(
                tls::build_grpc_tls_config(&self.config.tls)
                    .map_err(|e| lmql_core::Error::Config(format!("gRPC TLS error: {}", e)))?,
            )
        } else {
            None
        };

        // Start gRPC server for OTLP with graceful shutdown
        let grpc_handle = tokio::spawn(async move {
            if tls_enabled {
                info!("OTLP gRPC server (TLS) listening on {}", otlp_addr);
            } else {
                info!("OTLP gRPC server listening on {}", otlp_addr);
            }

            let mut builder = TonicServer::builder();
            if let Some(tls) = tls_config {
                builder = builder
                    .tls_config(tls)
                    .expect("Failed to configure gRPC TLS");
            }

            let server = builder
                .add_service(otlp_receiver.into_service())
                .serve_with_shutdown(otlp_addr, async move {
                    let _ = grpc_shutdown_rx.recv().await;
                    info!("gRPC server shutting down");
                });

            if let Err(e) = server.await {
                error!("gRPC server error: {}", e);
            }
        });

        // Spawn pipeline consumer task
        let state_for_consumer = state.clone();
        let consumer_handle = tokio::spawn(async move {
            debug!("Pipeline consumer started");
            while let Some(spans) = span_rx.recv().await {
                let span_count = spans.len();
                let state = state_for_consumer.read().await;

                match &state.pipeline {
                    PipelineMode::Local(pipeline) => {
                        let mut pipeline = pipeline.write().await;
                        match pipeline.ingest(spans).await {
                            Ok(result) => {
                                debug!(
                                    spans = span_count,
                                    valid = result.validation_stats.valid,
                                    rejected = result.validation_stats.rejected,
                                    "Ingested spans (local)"
                                );
                            }
                            Err(e) => {
                                warn!(error = %e, "Local ingest error");
                            }
                        }
                    }
                    PipelineMode::Distributed(pipeline) => {
                        let mut pipeline = pipeline.write().await;
                        match pipeline.ingest(spans).await {
                            Ok(result) => {
                                debug!(
                                    spans = span_count,
                                    valid = result.validation_stats.valid,
                                    hot = result.hot_span_count,
                                    "Ingested spans (distributed)"
                                );
                            }
                            Err(e) => {
                                warn!(error = %e, "Distributed ingest error");
                            }
                        }
                    }
                    PipelineMode::ReadOnly(_) | PipelineMode::None => {
                        warn!("Received spans in query-only mode, ignoring");
                    }
                }
            }
            debug!("Pipeline consumer stopped");
        });

        Ok((grpc_handle, consumer_handle))
    }

    /// Start the HTTP server with graceful shutdown
    async fn start_http_server_with_shutdown(
        &self,
        state: &Arc<RwLock<ServerState>>,
        shutdown_signal: impl std::future::Future<Output = ()> + Send + 'static,
        shutdown_tx: tokio::sync::broadcast::Sender<()>,
    ) -> Result<()> {
        // Build HTTP router
        let app = api::router_with_config(
            state.clone(),
            middleware::RateLimitConfig::default(),
            self.config.auth.clone(),
        );

        // Parse HTTP address
        let http_addr: SocketAddr = self
            .config
            .server
            .http_address
            .parse()
            .map_err(|e| lmql_core::Error::Config(format!("Invalid HTTP address: {}", e)))?;

        // Check if TLS is enabled
        if self.config.tls.enabled {
            info!(
                addr = %http_addr,
                cert = %self.config.tls.cert_path.display(),
                "Starting HTTPS server with TLS (graceful shutdown enabled)"
            );

            let rustls_config = tls::build_server_config(&self.config.tls)
                .map_err(|e| lmql_core::Error::Config(format!("TLS configuration error: {}", e)))?;

            let tls_config = axum_server::tls_rustls::RustlsConfig::from_config(
                std::sync::Arc::new(rustls_config),
            );

            // Use Handle for graceful shutdown
            let handle = axum_server::Handle::new();
            let shutdown_handle = handle.clone();
            let state_for_shutdown = state.clone();

            // Spawn shutdown handler
            tokio::spawn(async move {
                shutdown_signal.await;
                info!("Shutdown signal received");

                // Signal other components to shut down
                let _ = shutdown_tx.send(());

                // Graceful shutdown
                Self::graceful_shutdown_inner(&state_for_shutdown).await;

                // Signal server to shutdown
                shutdown_handle.graceful_shutdown(Some(std::time::Duration::from_secs(30)));
            });

            axum_server::bind_rustls(http_addr, tls_config)
                .handle(handle)
                .serve(app.into_make_service())
                .await
                .map_err(|e| lmql_core::Error::Internal(format!("HTTPS server error: {}", e)))?;
        } else {
            // Start HTTP server (no TLS)
            let listener = TcpListener::bind(http_addr).await.map_err(|e| {
                lmql_core::Error::Config(format!("Failed to bind HTTP server: {}", e))
            })?;

            info!("HTTP server listening on {}", http_addr);

            // Run the server with graceful shutdown
            let state_for_shutdown = state.clone();
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    shutdown_signal.await;
                    info!("Shutdown signal received");

                    // Signal other components to shut down
                    let _ = shutdown_tx.send(());

                    // Graceful shutdown
                    Self::graceful_shutdown_inner(&state_for_shutdown).await;
                })
                .await
                .map_err(|e| lmql_core::Error::Internal(format!("Server error: {}", e)))?;
        }

        Ok(())
    }

    /// Graceful shutdown helper (async, takes &self)
    async fn graceful_shutdown(&self, state: &Arc<RwLock<ServerState>>) {
        Self::graceful_shutdown_inner(state).await;
    }

    /// Inner graceful shutdown (static, for use in closures)
    async fn graceful_shutdown_inner(state: &Arc<RwLock<ServerState>>) {
        let state = state.read().await;

        match &state.pipeline {
            PipelineMode::Local(pipeline) => {
                let mut pipeline = pipeline.write().await;
                if pipeline.has_pending() {
                    info!("Flushing pending spans...");
                    if let Err(e) = pipeline.flush().await {
                        error!(error = %e, "Failed to flush pending spans");
                    }
                }
            }
            PipelineMode::Distributed(pipeline) => {
                let mut pipeline = pipeline.write().await;
                info!("Shutting down distributed pipeline...");
                if let Err(e) = pipeline.shutdown().await {
                    error!(error = %e, "Failed to shutdown distributed pipeline");
                }
            }
            PipelineMode::ReadOnly(_) | PipelineMode::None => {
                // Nothing to flush for query-only modes
            }
        }

        // Flush indexes
        if let Err(e) = state.flush_indexes() {
            error!(error = %e, "Failed to flush indexes");
        }

        info!("Shutdown complete");
    }

    /// Shutdown the server gracefully
    pub async fn shutdown(&self) -> Result<()> {
        info!("LMStore server shutting down");
        Ok(())
    }
}

/// Utility function to wait for Ctrl+C
pub async fn shutdown_signal() {
    tokio::signal::ctrl_c()
        .await
        .expect("Failed to install Ctrl+C handler");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_server_creation() {
        let config = Config::default();
        let _server = Server::new(config);
        // Server creation should succeed
    }
}
