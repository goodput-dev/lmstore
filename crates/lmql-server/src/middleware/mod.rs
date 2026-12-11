//! Server middleware
//!
//! This module provides middleware for:
//! - Rate limiting
//! - Authentication (query API keys, OTLP ingest keys)

pub mod auth;
pub mod ingest_auth;
pub mod principal;
pub mod rate_limit;

pub use auth::ApiKeyAuth;
pub use ingest_auth::IngestAuth;
pub use lmql_core::AuthConfig;
pub use principal::{Authenticator, Principal};
pub use rate_limit::{RateLimitConfig, RateLimitLayer};
