//! "Login with Goodput": the OAuth 2.0 device authorization grant
//! (RFC 8628) against a Goodput account, for headless servers and the CLI.
//!
//! Only the interface exists. The server exposes `POST /api/auth/device/start`
//! and `POST /api/auth/device/poll`, which answer `501 Not Implemented` until
//! a provider is configured. A provider will:
//!
//! 1. `start`: request a device code from Goodput and return the user code
//!    and verification URL the user opens in a browser;
//! 2. `poll`: exchange the device code for the Goodput identity once the user
//!    approves, after which LMStore finds or creates the matching user (by
//!    verified email) and starts a normal session.

use crate::{AuthError, Result};
use serde::{Deserialize, Serialize};

/// What the user needs to approve a device login.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceAuthorization {
    /// Opaque code the client polls with.
    pub device_code: String,
    /// Short code the user types at `verification_uri`.
    pub user_code: String,
    pub verification_uri: String,
    /// Seconds until the codes expire.
    pub expires_in: u64,
    /// Minimum seconds between polls.
    pub interval: u64,
}

/// The identity a provider vouches for.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExternalIdentity {
    pub provider: String,
    pub subject: String,
    pub email: String,
    pub email_verified: bool,
    pub name: Option<String>,
}

/// State of a pending device login.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DevicePoll {
    Pending,
    SlowDown,
    Denied,
    Expired,
    Approved { identity: ExternalIdentity },
}

/// An identity provider that supports the device authorization grant.
pub trait DeviceAuthProvider: Send + Sync {
    /// Provider name, e.g. `goodput`.
    fn name(&self) -> &str;
    fn start(&self) -> Result<DeviceAuthorization>;
    fn poll(&self, device_code: &str) -> Result<DevicePoll>;
}

/// Placeholder for "Login with Goodput" until Goodput's device endpoint is
/// available. Every call returns [`AuthError::NotSupported`].
#[derive(Clone, Debug, Default)]
pub struct GoodputDeviceFlow;

impl DeviceAuthProvider for GoodputDeviceFlow {
    fn name(&self) -> &str {
        "goodput"
    }

    fn start(&self) -> Result<DeviceAuthorization> {
        Err(AuthError::NotSupported(
            "Login with Goodput is not available yet; sign in with email and password".into(),
        ))
    }

    fn poll(&self, _device_code: &str) -> Result<DevicePoll> {
        self.start().map(|_| DevicePoll::Pending)
    }
}
