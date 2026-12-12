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
use lmql_ingest::otlp::OtlpHandler;
use lmql_ingest::{OtlpReceiver, SpanReceiver};
use middleware::ingest_auth::IngestAuth;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, RwLock};
use tokio::task::JoinHandle;
use tonic::codec::CompressionEncoding;
use tonic::service::interceptor::InterceptedService;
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
    /// - Full: HTTP API + OTLP receivers (gRPC and HTTP)
    /// - IngestOnly: OTLP receivers only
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
        let otlp_http_address = server.otlp_http_address.trim();
        let otlp_http = if node_mode != NodeMode::QueryOnly && !otlp_http_address.is_empty() {
            Some(bind_listener("OTLP/HTTP", otlp_http_address).await?)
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
            otlp_http,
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
    otlp_http: Option<TcpListener>,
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

    /// Address of the OTLP/HTTP receiver (None in query-only mode or when
    /// disabled)
    pub fn otlp_http_addr(&self) -> Option<SocketAddr> {
        self.otlp_http.as_ref().and_then(|l| l.local_addr().ok())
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
            otlp_http,
            metrics,
        } = self;
        let (shutdown_tx, _) = broadcast::channel::<()>(1);

        // Scheduled storage maintenance (lease-coordinated across replicas).
        let maintenance_handle = start_maintenance(&config, &state).await;

        let ingest_handles = match otlp {
            Some(listener) => {
                Some(start_otlp_receiver(&config, &state, listener, otlp_http, &shutdown_tx).await?)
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
        if let Some(handles) = ingest_handles {
            await_task("OTLP gRPC server", handles.grpc).await;
            if let Some(http) = handles.http {
                await_task("OTLP/HTTP server", http).await;
            }
            await_task("ingest consumer", handles.consumer).await;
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
    let (pipeline, records) = {
        let state = state.read().await;
        let pipeline = match &state.pipeline {
            PipelineMode::Local(pipeline) => Some(pipeline.clone()),
            _ => None,
        };
        (pipeline, state.records.clone())
    };
    if interval.is_zero() || (pipeline.is_none() && records.is_none()) {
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
                    if let Some(pipeline) = &pipeline {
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
                    if let Some(records) = &records {
                        if records.has_pending().await {
                            match records.flush().await {
                                Ok(n) => debug!(records = n, "Flushed pending events and metrics"),
                                Err(e) => warn!(error = %e, "Periodic record flush failed"),
                            }
                        }
                    }
                }
            }
        }
    }))
}

/// Tasks of the ingest side: the OTLP servers and the span consumer.
struct IngestHandles {
    grpc: JoinHandle<()>,
    http: Option<JoinHandle<()>>,
    consumer: JoinHandle<()>,
}

/// The harness profiles of an ingest config.
fn load_profiles(ingest: &lmql_core::config::IngestConfig) -> Result<lmql_ingest::ProfileSet> {
    if !ingest.profiles {
        info!("Harness profiles are off: records are stored as received");
        return Ok(lmql_ingest::ProfileSet::empty());
    }
    let mut set = lmql_ingest::ProfileSet::builtin();
    if let Some(dir) = &ingest.profiles_dir {
        set = set
            .load_dir(dir)
            .map_err(|e| lmql_core::Error::Config(format!("harness profiles: {}", e)))?;
    }
    info!(profiles = set.profiles().len(), "Harness profiles loaded");
    Ok(set)
}

/// Start the OTLP receivers (gRPC, and HTTP when it has a listener) and the
/// span pipeline consumer. Both receivers share one export handler and one
/// ingest authenticator.
async fn start_otlp_receiver(
    config: &Config,
    state: &Arc<RwLock<ServerState>>,
    listener: TcpListener,
    http_listener: Option<TcpListener>,
    shutdown_tx: &broadcast::Sender<()>,
) -> Result<IngestHandles> {
    let otlp_addr = listener
        .local_addr()
        .map_or_else(|e| e.to_string(), |a| a.to_string());

    // Create OTLP receiver channel
    let buffer_size = config.ingest.channel_buffer_size;
    let (mut span_rx, span_tx) = SpanReceiver::new(buffer_size);

    // One export handler for every signal and transport
    let mut handler = OtlpHandler::new(span_tx, "default")
        .with_profiles(Arc::new(load_profiles(&config.ingest)?))
        .with_deduper(Arc::new(lmql_ingest::Deduper::new(
            config.ingest.dedupe_window,
        )));
    if let Some(records) = state.read().await.records.clone() {
        handler = handler.with_records(records);
    }
    let handler = Arc::new(handler);
    let receiver = OtlpReceiver::from_handler(handler.clone());

    let auth = IngestAuth::new(&config.auth).with_store(state.read().await.auth_store.clone());
    if !auth.is_enabled() {
        warn!("OTLP ingest authentication is disabled: any client can write to any project");
    }
    auth.warn_if_unusable();
    let interceptor = auth.grpc_interceptor();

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

    let traces = receiver
        .clone()
        .into_service()
        .accept_compressed(CompressionEncoding::Gzip);
    let logs = receiver
        .logs_service()
        .accept_compressed(CompressionEncoding::Gzip);
    let metrics = receiver
        .metrics_service()
        .accept_compressed(CompressionEncoding::Gzip);

    // Start gRPC server for OTLP with graceful shutdown
    let mut grpc_shutdown_rx = shutdown_tx.subscribe();
    let grpc_handle = tokio::spawn(async move {
        let server = builder
            .add_service(InterceptedService::new(traces, interceptor.clone()))
            .add_service(InterceptedService::new(logs, interceptor.clone()))
            .add_service(InterceptedService::new(metrics, interceptor))
            .serve_with_incoming_shutdown(TcpIncoming::from(listener), async move {
                let _ = grpc_shutdown_rx.recv().await;
                info!("gRPC server shutting down");
            });

        if let Err(e) = server.await {
            error!("gRPC server error: {}", e);
        }
    });

    let http_handle = match http_listener {
        Some(listener) => Some(start_otlp_http_server(
            config,
            handler,
            auth,
            listener,
            shutdown_tx.subscribe(),
        )?),
        None => None,
    };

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

    Ok(IngestHandles {
        grpc: grpc_handle,
        http: http_handle,
        consumer: consumer_handle,
    })
}

/// Serve OTLP/HTTP (`/v1/traces`, `/v1/logs`, `/v1/metrics`) until shutdown,
/// with TLS when the server has it.
fn start_otlp_http_server(
    config: &Config,
    handler: Arc<OtlpHandler>,
    auth: IngestAuth,
    listener: TcpListener,
    mut shutdown_rx: broadcast::Receiver<()>,
) -> Result<JoinHandle<()>> {
    let addr = listener
        .local_addr()
        .map_or_else(|e| e.to_string(), |a| a.to_string());
    let app = api::otlp_http::otlp_http_router(handler, auth);

    if config.tls.enabled {
        info!("OTLP/HTTP server (TLS) listening on {}", addr);
        let rustls_config = tls::build_server_config(&config.tls)
            .map_err(|e| lmql_core::Error::Config(format!("OTLP/HTTP TLS error: {}", e)))?;
        let tls_config =
            axum_server::tls_rustls::RustlsConfig::from_config(Arc::new(rustls_config));
        let std_listener = listener
            .into_std()
            .map_err(|e| lmql_core::Error::Internal(format!("OTLP/HTTP listener error: {}", e)))?;
        let handle = axum_server::Handle::new();
        let shutdown_handle = handle.clone();
        tokio::spawn(async move {
            let _ = shutdown_rx.recv().await;
            shutdown_handle.graceful_shutdown(Some(SHUTDOWN_TASK_TIMEOUT));
        });
        return Ok(tokio::spawn(async move {
            let result = axum_server::from_tcp_rustls(std_listener, tls_config)
                .handle(handle)
                .serve(app.into_make_service())
                .await;
            if let Err(e) = result {
                error!("OTLP/HTTP server error: {}", e);
            }
        }));
    }

    info!("OTLP/HTTP server listening on {}", addr);
    Ok(tokio::spawn(async move {
        let result = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.recv().await;
            })
            .await;
        if let Err(e) = result {
            error!("OTLP/HTTP server error: {}", e);
        }
    }))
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
    let store = state.read().await.auth_store.clone();
    let app = api::router_with_auth(
        state.clone(),
        middleware::RateLimitConfig::default(),
        config.auth.clone(),
        store.clone(),
    );
    let http_addr = listener
        .local_addr()
        .map_or_else(|e| e.to_string(), |a| a.to_string());

    if config.auth.enabled
        && config.auth.api_keys.is_empty()
        && store.as_ref().is_none_or(|s| s.user_count() == 0)
    {
        warn!(
            "HTTP API authentication is enabled but no API keys are configured: \
             every request except /health and /metrics will get 401. Set \
             LMQL_AUTH_API_KEYS (or pass --api-key), create an administrator \
             (LMQL_AUTH_ADMIN_EMAIL and LMQL_AUTH_ADMIN_PASSWORD), or use \
             LMQL_AUTH_ENABLED=false for local development."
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

/// Flush pending spans, events, metrics and indexes before exiting.
async fn graceful_shutdown(state: &Arc<RwLock<ServerState>>) {
    let state = state.read().await;

    if let Some(records) = &state.records {
        if records.has_pending().await {
            info!("Flushing pending events and metrics...");
            if let Err(e) = records.flush().await {
                error!(error = %e, "Failed to flush pending events and metrics");
            }
        }
    }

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
