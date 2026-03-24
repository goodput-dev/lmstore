//! LMQL Server
//!
//! This crate provides:
//! - HTTP API for queries
//! - gRPC API for OTLP ingestion
//! - Server lifecycle management
//! - Rate limiting and authentication middleware

pub mod api;
pub mod middleware;
pub mod state;

use lmql_core::{Config, Result};
use lmql_ingest::{OtlpReceiver, SpanReceiver};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use tonic::transport::Server as TonicServer;
use tracing::{debug, error, info, warn};

use state::ServerState;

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
    /// This starts:
    /// - HTTP API server on http_address (default :8080)
    /// - OTLP gRPC receiver on otlp_address (default :4317)
    ///
    /// Returns when the server is shut down.
    pub async fn start(&self) -> Result<()> {
        info!(
            "LMQL server starting on {} (HTTP), {} (OTLP)",
            self.config.server.http_address, self.config.server.otlp_address
        );

        // Initialize server state
        let state = match ServerState::new(self.config.clone()).await {
            Ok(s) => Arc::new(RwLock::new(s)),
            Err(e) => {
                error!("Failed to initialize server state: {}", e);
                return Err(e);
            }
        };

        // Recover from WAL if needed
        {
            let state_guard = state.read().await;
            let mut pipeline = state_guard.pipeline.write().await;
            match pipeline.recover().await {
                Ok(result) => {
                    if result.spans_recovered > 0 {
                        info!(
                            "Recovered {} spans from WAL ({} entries)",
                            result.spans_recovered, result.wal_entries
                        );
                    }
                }
                Err(e) => {
                    error!("WAL recovery failed: {}", e);
                }
            }
        }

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

        // Start gRPC server for OTLP
        let grpc_handle = tokio::spawn(async move {
            info!("OTLP gRPC server listening on {}", otlp_addr);
            if let Err(e) = TonicServer::builder()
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
                let mut pipeline = state.pipeline.write().await;

                match pipeline.ingest(spans).await {
                    Ok(result) => {
                        debug!(
                            "Ingested {} spans (valid: {}, rejected: {})",
                            span_count,
                            result.validation_stats.valid,
                            result.validation_stats.rejected
                        );
                    }
                    Err(e) => {
                        warn!("Ingest error: {}", e);
                    }
                }
            }
            debug!("Pipeline consumer stopped");
        });

        // Build HTTP router
        let app = api::router(state.clone());

        // Parse HTTP address
        let http_addr: SocketAddr = self
            .config
            .server
            .http_address
            .parse()
            .map_err(|e| lmql_core::Error::Config(format!("Invalid HTTP address: {}", e)))?;

        // Start HTTP server
        let listener = TcpListener::bind(http_addr).await.map_err(|e| {
            lmql_core::Error::Config(format!("Failed to bind HTTP server: {}", e))
        })?;

        info!("HTTP server listening on {}", http_addr);

        // Run the HTTP server (blocks until shutdown)
        axum::serve(listener, app)
            .await
            .map_err(|e| lmql_core::Error::Internal(format!("Server error: {}", e)))?;

        // Cleanup
        grpc_handle.abort();
        consumer_handle.abort();

        Ok(())
    }

    /// Start the server with graceful shutdown
    pub async fn start_with_shutdown(
        &self,
        shutdown_signal: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> Result<()> {
        info!(
            "LMQL server starting on {} (HTTP), {} (OTLP)",
            self.config.server.http_address, self.config.server.otlp_address
        );

        // Initialize server state
        let state = match ServerState::new(self.config.clone()).await {
            Ok(s) => Arc::new(RwLock::new(s)),
            Err(e) => {
                error!("Failed to initialize server state: {}", e);
                return Err(e);
            }
        };

        // Recover from WAL if needed
        {
            let state_guard = state.read().await;
            let mut pipeline = state_guard.pipeline.write().await;
            match pipeline.recover().await {
                Ok(result) => {
                    if result.spans_recovered > 0 {
                        info!(
                            "Recovered {} spans from WAL ({} entries)",
                            result.spans_recovered, result.wal_entries
                        );
                    }
                }
                Err(e) => {
                    error!("WAL recovery failed: {}", e);
                }
            }
        }

        // Create shutdown channel for coordinated shutdown
        let (shutdown_tx, _shutdown_rx) = tokio::sync::broadcast::channel::<()>(1);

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

        // Start gRPC server for OTLP with graceful shutdown
        let mut grpc_shutdown_rx = shutdown_tx.subscribe();
        let grpc_handle = tokio::spawn(async move {
            info!("OTLP gRPC server listening on {}", otlp_addr);
            let server = TonicServer::builder()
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
                let mut pipeline = state.pipeline.write().await;

                match pipeline.ingest(spans).await {
                    Ok(result) => {
                        debug!(
                            "Ingested {} spans (valid: {}, rejected: {})",
                            span_count,
                            result.validation_stats.valid,
                            result.validation_stats.rejected
                        );
                    }
                    Err(e) => {
                        warn!("Ingest error: {}", e);
                    }
                }
            }
            debug!("Pipeline consumer stopped");
        });

        // Build HTTP router
        let app = api::router(state.clone());

        // Parse HTTP address
        let http_addr: SocketAddr = self
            .config
            .server
            .http_address
            .parse()
            .map_err(|e| lmql_core::Error::Config(format!("Invalid HTTP address: {}", e)))?;

        // Start HTTP server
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

                // Graceful shutdown: flush pending data
                let state = state_for_shutdown.read().await;
                let mut pipeline = state.pipeline.write().await;

                if pipeline.has_pending() {
                    info!("Flushing pending spans...");
                    if let Err(e) = pipeline.flush().await {
                        error!("Failed to flush pending spans: {}", e);
                    }
                }

                // Flush indexes
                if let Err(e) = state.flush_indexes() {
                    error!("Failed to flush indexes: {}", e);
                }

                info!("Shutdown complete");
            })
            .await
            .map_err(|e| lmql_core::Error::Internal(format!("Server error: {}", e)))?;

        // Wait for background tasks to complete
        let _ = grpc_handle.await;
        consumer_handle.abort();

        Ok(())
    }

    /// Shutdown the server gracefully
    pub async fn shutdown(&self) -> Result<()> {
        info!("LMQL server shutting down");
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
