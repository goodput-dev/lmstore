//! HTTP API module
//!
//! Provides REST API endpoints for querying and server management.

pub mod admin;
pub mod error;
pub mod health;
pub mod otlp_http;
pub mod query;
pub mod storage;

use axum::{
    routing::{get, post},
    Router,
};
use std::sync::Arc;
use tokio::sync::RwLock;
use tower_http::trace::TraceLayer;

use crate::middleware::{ApiKeyAuth, AuthConfig, RateLimitConfig, RateLimitLayer};
use crate::state::ServerState;

/// Build the API router with default middleware configuration
pub fn router(state: Arc<RwLock<ServerState>>) -> Router {
    router_with_config(state, RateLimitConfig::default(), AuthConfig::default())
}

/// Build the API router with custom middleware configuration
pub fn router_with_config(
    state: Arc<RwLock<ServerState>>,
    rate_limit_config: RateLimitConfig,
    auth_config: AuthConfig,
) -> Router {
    Router::new()
        // Query endpoints
        .route("/query", post(query::query_handler))
        .route("/query/explain", post(query::explain_handler))
        // Health/status endpoints
        .route("/health", get(health::health_handler))
        .route("/status", get(health::status_handler))
        .route("/metrics", get(health::metrics_handler))
        // Admin endpoints
        .nest("/admin", admin::admin_router())
        // Add state
        .with_state(state)
        // Add middleware layers (order matters: auth first, then rate limit)
        .layer(RateLimitLayer::new(rate_limit_config))
        .layer(ApiKeyAuth::new(auth_config))
        // Add tracing
        .layer(TraceLayer::new_for_http())
}
