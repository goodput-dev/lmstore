//! HTTP API module
//!
//! Provides REST API endpoints for querying and server management.

pub mod accounts;
pub mod admin;
pub mod compat;
pub mod error;
pub mod health;
pub mod otlp_http;
pub mod query;
pub mod storage;
pub mod ui;

use axum::{
    routing::{get, post},
    Router,
};
use std::sync::Arc;
use tokio::sync::RwLock;
use tower_http::trace::TraceLayer;

use crate::middleware::principal::{authenticate, require_admin, Authenticator};
use crate::middleware::{AuthConfig, RateLimitConfig, RateLimitLayer};
use crate::state::ServerState;
use lmql_auth::AuthStore;

/// Build the API router with default middleware configuration
pub fn router(state: Arc<RwLock<ServerState>>) -> Router {
    router_with_config(state, RateLimitConfig::default(), AuthConfig::default())
}

/// Build the API router with custom middleware configuration. The identity
/// store is taken from `state`.
pub fn router_with_config(
    state: Arc<RwLock<ServerState>>,
    rate_limit_config: RateLimitConfig,
    auth_config: AuthConfig,
) -> Router {
    // Nobody holds the state lock while the router is built.
    let store = state.try_read().ok().and_then(|s| s.auth_store.clone());
    router_with_auth(state, rate_limit_config, auth_config, store)
}

/// Build the API router with custom middleware configuration and identity
/// store.
pub fn router_with_auth(
    state: Arc<RwLock<ServerState>>,
    rate_limit_config: RateLimitConfig,
    auth_config: AuthConfig,
    store: Option<Arc<AuthStore>>,
) -> Router {
    let secure_cookies = state
        .try_read()
        .map(|s| s.config.tls.enabled)
        .unwrap_or(false);
    let authenticator = Authenticator::new(&auth_config, store.clone());
    let accounts = accounts::AccountsState::new(store, auth_config, secure_cookies);
    Router::new()
        // Query endpoints
        .route("/query", post(query::query_handler))
        .route("/query/explain", post(query::explain_handler))
        // Health/status endpoints
        .route("/health", get(health::health_handler))
        .route("/status", get(health::status_handler))
        .route("/metrics", get(health::metrics_handler))
        // Admin endpoints (unrestricted callers only)
        .nest(
            "/admin",
            admin::admin_router().layer(axum::middleware::from_fn(require_admin)),
        )
        // Add state
        .with_state(state)
        // Accounts: login, orgs, projects, keys
        .merge(accounts::accounts_router(accounts))
        // Web UI at /ui/
        .merge(ui::ui_router())
        // Add middleware layers (order matters: auth first, then rate limit)
        .layer(RateLimitLayer::new(rate_limit_config))
        .layer(axum::middleware::from_fn_with_state(
            authenticator,
            authenticate,
        ))
        // Add tracing
        .layer(TraceLayer::new_for_http())
}
