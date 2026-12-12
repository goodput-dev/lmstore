//! Identity and tenancy for LMStore: users who sign in to the UI,
//! organizations and their members, projects, project-scoped keys, browser
//! sessions and per-project daily quotas.
//!
//! The store is a small sled database (`<data_dir>/auth`). Passwords are
//! hashed with Argon2id; keys and session tokens are random and only their
//! SHA-256 is stored.
//!
//! "Login with Goodput" (OAuth device authorization flow against a Goodput
//! account) is described by [`device::DeviceAuthProvider`]; no provider ships
//! yet.

pub mod device;
pub mod model;
pub mod secret;
pub mod store;

pub use model::{ApiKey, DailyUsage, KeyKind, Org, Project, Quota, Role, Session, UsageKind, User};
pub use store::{validate_slug, AuthStore, MIN_PASSWORD_LEN};

/// Errors of the identity store.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("{0} not found")]
    NotFound(&'static str),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Invalid(String),
    #[error("daily {kind} quota of {limit} reached ({current} used)")]
    QuotaExceeded {
        kind: &'static str,
        limit: u64,
        current: u64,
    },
    #[error("not supported: {0}")]
    NotSupported(String),
    #[error("identity store error: {0}")]
    Storage(String),
}

impl From<sled::Error> for AuthError {
    fn from(e: sled::Error) -> Self {
        AuthError::Storage(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, AuthError>;

#[cfg(test)]
mod tests;
