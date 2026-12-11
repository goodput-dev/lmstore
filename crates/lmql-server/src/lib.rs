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
pub mod config;
pub mod drain;
pub mod maintenance;
pub mod middleware;
pub mod scaling;
pub mod state;
pub mod tls;

pub use config::{apply_env_overrides, config_from_file, load_config};

use axum::routing::get;
use lmql_core::{Config, NodeMode, Result};
use lmql_ingest::{OtlpReceiver, SpanReceiver};
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, RwLock};
use tokio::task::JoinHandle;
use tonic::transport::server::TcpIncoming;
use tonic::transport::Server as TonicServer;
use tracing::{debug, error, info, warn};

use state::{PipelineMode, ServerState};

/// How long shutdown waits for each background task to finish.
const SHUTDOWN_TASK_TIMEOUT: Duration = Duration::from_secs(30);

/// LMQL Server
pub struct Server {
    config: Config,
}

impl Server {
    /// Create a new server with the given configuration
    pub fn new(config: Config) -> Self {
        Self { config }
    }

    /// Start the server and run until SIGINT or SIGTERM.
    ///
    /// Based on node_mode:
    /// - Full: HTTP API + OTLP gRPC receiver
    /// - IngestOnly: OTLP gRPC receiver only
    /// - QueryOnly: HTTP API only
    pub async fn start(&self) -> Result<()> {
        self.start_with_shutdown(shutdown_signal()).await
    }

    /// Start the server and run until `shutdown_signal` completes, then shut
    /// down gracefully (stop accepting requests, drain ingested spans, flush
    /// pending spans and indexes).
    pub async fn start_with_shutdown(
        &self,
        shutdown_signal: impl Future<Output = ()> + Send + 'static,
    ) -> Result<()> {
        self.bind().await?.run(shutdown_signal).await
    }

    /// Initialize the server state (opening storage, indexes and WAL, and
    /// replaying the WAL) and bind all listeners, without serving yet.
    ///
    /// Port 0 in an address binds an ephemeral port; the bound addresses are
    /// available from the returned [`BoundServer`].
    pub async fn bind(&self) -> Result<BoundServer> {
        let node_mode = self.config.distributed.node_mode;
        let mode_str = if self.config.distributed.enabled {
            "distributed"
        } else {
            "local"
        };

        info!(
            node_mode = ?node_mode,
            mode = mode_str,
            data_dir = %self.config.storage.data_dir.display(),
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

        let server = &self.config.server;
        let otlp = if node_mode != NodeMode::QueryOnly {
            Some(bind_listener("OTLP gRPC", &server.otlp_address).await?)
        } else {
            None
        };
        let http = if node_mode != NodeMode::IngestOnly {
            Some(bind_listener("HTTP", &server.http_address).await?)
        } else {
            None
        };
        // A separate metrics listener, unless it would be the HTTP API's own
        // address (which serves /metrics too) or is disabled ("").
        let metrics_address = server.metrics_address.trim();
        let same_as_http = http
            .as_ref()
            .and_then(|l| l.local_addr().ok())
            .is_some_and(|h| {
                metrics_address
                    .parse::<SocketAddr>()
                    .is_ok_and(|m| m.port() != 0 && m == h)
            });
        let metrics = if metrics_address.is_empty() || same_as_http {
            None
        } else {
            Some(bind_listener("metrics", metrics_address).await?)
        };

        Ok(BoundServer {
            config: self.config.clone(),
            state,
            http,
            otlp,
            metrics,
        })
    }

    /// Shutdown the server gracefully
    pub async fn shutdown(&self) -> Result<()> {
        info!("LMStore server shutting down");
        Ok(())
    }
}

async fn bind_listener(what: &str, address: &str) -> Result<TcpListener> {
    let addr: SocketAddr = address.parse().map_err(|e| {
        lmql_core::Error::Config(format!("Invalid {} address {:?}: {}", what, address, e))
    })?;
    TcpListener::bind(addr).await.map_err(|e| {
        lmql_core::Error::Config(format!("Failed to bind {} on {}: {}", what, addr, e))
    })
}

/// A server whose state is initialized and whose listeners are bound.
pub struct BoundServer {
    config: Config,
    state: Arc<RwLock<ServerState>>,
    http: Option<TcpListener>,
    otlp: Option<TcpListener>,
    metrics: Option<TcpListener>,
}

impl BoundServer {
    /// Address of the HTTP query/admin API (None in ingest-only mode)
    pub fn http_addr(&self) -> Option<SocketAddr> {
        self.http.as_ref().and_then(|l| l.local_addr().ok())
    }

    /// Address of the OTLP gRPC receiver (None in query-only mode)
    pub fn otlp_addr(&self) -> Option<SocketAddr> {
        self.otlp.as_ref().and_then(|l| l.local_addr().ok())
    }

    /// Address of the separate Prometheus metrics listener, if any
    pub fn metrics_addr(&self) -> Option<SocketAddr> {
        self.metrics.as_ref().and_then(|l| l.local_addr().ok())
    }

    /// Shared server state
    pub fn state(&self) -> Arc<RwLock<ServerState>> {
        self.state.clone()
    }

    /// Serve until `shutdown_signal` completes, then shut down gracefully.
    pub async fn run(
        self,
        shutdown_signal: impl Future<Output = ()> + Send + 'static,
    ) -> Result<()> {
        let BoundServer {
            config,
            state,
            http,
            otlp,
            metrics,
        } = self;
        let (shutdown_tx, _) = broadcast::channel::<()>(1);

        // Scheduled storage maintenance (lease-coordinated across replicas).
        let maintenance_handle = start_maintenance(&config, &state).await;

        let ingest_handles = match otlp {
            Some(listener) => {
                Some(start_otlp_receiver(&config, &state, listener, shutdown_tx.subscribe()).await?)
            }
            None => None,
        };

        let flush_handle = start_flush_ticker(
            &state,
            config.storage.segment_flush_interval,
            shutdown_tx.subscribe(),
        )
        .await;

        let metrics_handle = match metrics {
            Some(listener) => Some(start_metrics_server(
                &state,
                listener,
                shutdown_tx.subscribe(),
            )?),
            None => None,
        };

        // Wait for the signal, then tell every component to stop.
        let signal_tx = shutdown_tx.clone();
        let signal = async move {
            shutdown_signal.await;
            info!("Shutdown signal received");
            let _ = signal_tx.send(());
        };

        let http_result = match http {
            Some(listener) => serve_http(&config, &state, listener, signal).await,
            None => {
                info!("IngestOnly mode: waiting for shutdown signal");
                signal.await;
                Ok(())
            }
        };
        // Also stops the other components if the HTTP server failed.
        let _ = shutdown_tx.send(());

        // Stop accepting spans, then let the consumer drain what the
        // receiver already accepted (it ends when the receiver is dropped).
        if let Some((grpc, consumer)) = ingest_handles {
            await_task("OTLP gRPC server", grpc).await;
            await_task("ingest consumer", consumer).await;
        }
        if let Some(handle) = flush_handle {
            await_task("segment flush ticker", handle).await;
        }
        if let Some(handle) = metrics_handle {
            await_task("metrics server", handle).await;
        }
        if let Some(handle) = maintenance_handle {
            handle.abort();
        }

        graceful_shutdown(&state).await;
        http_result
    }
}

async fn await_task(what: &str, handle: JoinHandle<()>) {
    match tokio::time::timeout(SHUTDOWN_TASK_TIMEOUT, handle).await {
        Ok(Ok(())) => debug!("{} stopped", what),
        Ok(Err(e)) => warn!(error = %e, "{} task failed", what),
        Err(_) => warn!("{} did not stop within {:?}", what, SHUTDOWN_TASK_TIMEOUT),
    }
}

/// Start the maintenance schedule, if enabled.
async fn start_maintenance(
    config: &Config,
    state: &Arc<RwLock<ServerState>>,
) -> Option<JoinHandle<()>> {
    if !config.maintenance.enabled {
        info!("Scheduled storage maintenance disabled");
        return None;
    }
    info!(
        interval_secs = config.maintenance.interval.as_secs(),
        "Scheduled storage maintenance enabled"
    );
    Some(state.read().await.maintenance.spawn_schedule())
}

/// Flush the local pipeline's pending spans to a segment every `interval`,
/// so spans become queryable without waiting for a full batch. (The
/// distributed pipeline flushes its WAL on its own schedule.)
async fn start_flush_ticker(
    state: &Arc<RwLock<ServerState>>,
    interval: Duration,
    mut shutdown_rx: broadcast::Receiver<()>,
) -> Option<JoinHandle<()>> {
    let pipeline = match &state.read().await.pipeline {
        PipelineMode::Local(pipeline) => pipeline.clone(),
        _ => return None,
    };
    if interval.is_zero() {
        return None;
    }
    info!(
        interval_ms = interval.as_millis() as u64,
        "Segment flush ticker started"
    );
    Some(tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await; // the first tick completes immediately
        loop {
            tokio::select! {
                _ = shutdown_rx.recv() => break,
                _ = ticker.tick() => {
                    let mut pipeline = pipeline.write().await;
                    if pipeline.has_pending() {
                        match pipeline.flush().await {
                            Ok(Some(stats)) => debug!(
                                segments = stats.segments,
                                "Flushed pending spans"
                            ),
                            Ok(None) => {}
                            Err(e) => warn!(error = %e, "Periodic segment flush failed"),
                        }
                    }
                }
            }
        }
    }))
}

/// Start the OTLP gRPC receiver and the pipeline consumer
async fn start_otlp_receiver(
    config: &Config,
    state: &Arc<RwLock<ServerState>>,
    listener: TcpListener,
    mut grpc_shutdown_rx: broadcast::Receiver<()>,
) -> Result<(JoinHandle<()>, JoinHandle<()>)> {
    let otlp_addr = listener
        .local_addr()
        .map_or_else(|e| e.to_string(), |a| a.to_string());

    // Create OTLP receiver channel
    let buffer_size = config.ingest.channel_buffer_size;
    let (mut span_rx, span_tx) = SpanReceiver::new(buffer_size);

    // Create OTLP receiver service
    let otlp_receiver = OtlpReceiver::new(span_tx, "default");

    // Build gRPC server with optional TLS
    let mut builder = TonicServer::builder();
    if config.tls.enabled {
        let tls = tls::build_grpc_tls_config(&config.tls)
            .map_err(|e| lmql_core::Error::Config(format!("gRPC TLS error: {}", e)))?;
        builder = builder
            .tls_config(tls)
            .map_err(|e| lmql_core::Error::Config(format!("gRPC TLS error: {}", e)))?;
        info!("OTLP gRPC server (TLS) listening on {}", otlp_addr);
    } else {
        info!("OTLP gRPC server listening on {}", otlp_addr);
    }

    // Start gRPC server for OTLP with graceful shutdown
    let grpc_handle = tokio::spawn(async move {
        let server = builder
            .add_service(otlp_receiver.into_service())
            .serve_with_incoming_shutdown(TcpIncoming::from(listener), async move {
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

/// Serve `/metrics` (and `/health`) on the separate metrics listener.
fn start_metrics_server(
    state: &Arc<RwLock<ServerState>>,
    listener: TcpListener,
    mut shutdown_rx: broadcast::Receiver<()>,
) -> Result<JoinHandle<()>> {
    if let Ok(addr) = listener.local_addr() {
        info!("Metrics server listening on {}", addr);
    }
    let app = axum::Router::new()
        .route("/metrics", get(api::health::metrics_handler))
        .route("/health", get(api::health::health_handler))
        .with_state(state.clone());
    Ok(tokio::spawn(async move {
        let result = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.recv().await;
            })
            .await;
        if let Err(e) = result {
            error!("Metrics server error: {}", e);
        }
    }))
}

/// Serve the HTTP API until `signal` completes.
async fn serve_http(
    config: &Config,
    state: &Arc<RwLock<ServerState>>,
    listener: TcpListener,
    signal: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    let app = api::router_with_config(
        state.clone(),
        middleware::RateLimitConfig::default(),
        config.auth.clone(),
    );
    let http_addr = listener
        .local_addr()
        .map_or_else(|e| e.to_string(), |a| a.to_string());

    if config.auth.enabled && config.auth.api_keys.is_empty() {
        warn!(
            "HTTP API authentication is enabled but no API keys are configured: \
             every request except /health and /metrics will get 401. Set \
             LMQL_AUTH_API_KEYS (or pass --api-key), or LMQL_AUTH_ENABLED=false \
             for local development."
        );
    }

    if config.tls.enabled {
        info!(
            addr = %http_addr,
            cert = %config.tls.cert_path.display(),
            "HTTPS server listening (TLS)"
        );

        let rustls_config = tls::build_server_config(&config.tls)
            .map_err(|e| lmql_core::Error::Config(format!("TLS configuration error: {}", e)))?;
        let tls_config =
            axum_server::tls_rustls::RustlsConfig::from_config(Arc::new(rustls_config));

        let handle = axum_server::Handle::new();
        let shutdown_handle = handle.clone();
        tokio::spawn(async move {
            signal.await;
            shutdown_handle.graceful_shutdown(Some(SHUTDOWN_TASK_TIMEOUT));
        });

        let std_listener = listener
            .into_std()
            .map_err(|e| lmql_core::Error::Internal(format!("HTTPS listener error: {}", e)))?;
        axum_server::from_tcp_rustls(std_listener, tls_config)
            .handle(handle)
            .serve(app.into_make_service())
            .await
            .map_err(|e| lmql_core::Error::Internal(format!("HTTPS server error: {}", e)))?;
    } else {
        info!("HTTP server listening on {}", http_addr);
        axum::serve(listener, app)
            .with_graceful_shutdown(signal)
            .await
            .map_err(|e| lmql_core::Error::Internal(format!("Server error: {}", e)))?;
    }

    Ok(())
}

/// Flush pending spans and indexes before exiting.
async fn graceful_shutdown(state: &Arc<RwLock<ServerState>>) {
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

/// Wait for SIGINT (Ctrl+C) or, on Unix, SIGTERM.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            error!(error = %e, "Failed to install Ctrl+C handler");
            std::future::pending::<()>().await;
        }
    };

    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut sigterm) => {
                sigterm.recv().await;
            }
            Err(e) => {
                error!(error = %e, "Failed to install SIGTERM handler");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => info!("Received SIGINT"),
        _ = terminate => info!("Received SIGTERM"),
    }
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
