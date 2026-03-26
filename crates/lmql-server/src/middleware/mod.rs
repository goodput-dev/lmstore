//! Server middleware
//!
//! This module provides middleware for:
//! - Rate limiting
//! - Authentication

pub mod auth;
pub mod rate_limit;

pub use auth::ApiKeyAuth;
pub use lmql_core::AuthConfig;
pub use rate_limit::{RateLimitConfig, RateLimitLayer};
