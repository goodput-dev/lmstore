//! Authentication middleware
//!
//! Provides API key-based authentication for LMQL server.

use axum::{
    body::Body,
    http::{header, Request, Response, StatusCode},
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    sync::Arc,
    task::{Context, Poll},
};
use tower::{Layer, Service};

/// Authentication configuration
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuthConfig {
    /// Whether authentication is enabled
    pub enabled: bool,
    /// Valid API keys
    #[serde(default)]
    pub api_keys: Vec<String>,
    /// Paths that don't require authentication
    #[serde(default = "default_public_paths")]
    pub public_paths: Vec<String>,
}

fn default_public_paths() -> Vec<String> {
    vec![
        "/health".to_string(),
        "/metrics".to_string(),
    ]
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            api_keys: Vec::new(),
            public_paths: default_public_paths(),
        }
    }
}

/// API key authentication state
pub struct AuthState {
    config: AuthConfig,
    valid_keys: HashSet<String>,
    public_paths: HashSet<String>,
}

impl AuthState {
    pub fn new(config: AuthConfig) -> Self {
        let valid_keys: HashSet<String> = config.api_keys.iter().cloned().collect();
        let public_paths: HashSet<String> = config.public_paths.iter().cloned().collect();

        Self {
            config,
            valid_keys,
            public_paths,
        }
    }

    /// Check if a path is public (doesn't require auth)
    pub fn is_public_path(&self, path: &str) -> bool {
        self.public_paths.contains(path) || self.public_paths.iter().any(|p| path.starts_with(p))
    }

    /// Validate an API key
    pub fn validate_key(&self, key: &str) -> bool {
        if !self.config.enabled {
            return true;
        }
        self.valid_keys.contains(key)
    }

    /// Check if auth is enabled
    pub fn is_enabled(&self) -> bool {
        self.config.enabled
    }
}

/// API key authentication layer
#[derive(Clone)]
pub struct ApiKeyAuth {
    state: Arc<AuthState>,
}

impl ApiKeyAuth {
    pub fn new(config: AuthConfig) -> Self {
        Self {
            state: Arc::new(AuthState::new(config)),
        }
    }

    /// Create a disabled auth layer (passes all requests)
    pub fn disabled() -> Self {
        Self::new(AuthConfig {
            enabled: false,
            ..Default::default()
        })
    }
}

impl<S> Layer<S> for ApiKeyAuth {
    type Service = ApiKeyAuthService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        ApiKeyAuthService {
            inner,
            state: self.state.clone(),
        }
    }
}

/// API key authentication service
#[derive(Clone)]
pub struct ApiKeyAuthService<S> {
    inner: S,
    state: Arc<AuthState>,
}

impl<S> Service<Request<Body>> for ApiKeyAuthService<S>
where
    S: Service<Request<Body>, Response = Response<Body>> + Clone + Send + 'static,
    S::Future: Send,
{
    type Response = Response<Body>;
    type Error = S::Error;
    type Future = std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>,
    >;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<Body>) -> Self::Future {
        let state = self.state.clone();
        let mut inner = self.inner.clone();

        Box::pin(async move {
            // Skip auth for public paths
            let path = req.uri().path();
            if state.is_public_path(path) {
                return inner.call(req).await;
            }

            // Skip if auth is disabled
            if !state.is_enabled() {
                return inner.call(req).await;
            }

            // Extract API key from Authorization header
            let auth_header = req
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok());

            let api_key = match auth_header {
                Some(header) => {
                    // Support both "Bearer <key>" and just "<key>"
                    if header.starts_with("Bearer ") {
                        Some(&header[7..])
                    } else {
                        Some(header)
                    }
                }
                None => {
                    // Also check X-API-Key header
                    req.headers()
                        .get("X-API-Key")
                        .and_then(|v| v.to_str().ok())
                }
            };

            match api_key {
                Some(key) if state.validate_key(key) => {
                    // Valid key, proceed
                    inner.call(req).await
                }
                Some(_) => {
                    // Invalid key
                    Ok(Unauthorized::invalid_key().into_response())
                }
                None => {
                    // Missing key
                    Ok(Unauthorized::missing_key().into_response())
                }
            }
        })
    }
}

/// Unauthorized response
struct Unauthorized {
    message: String,
}

impl Unauthorized {
    fn missing_key() -> Self {
        Self {
            message: "Missing API key. Provide via Authorization header or X-API-Key.".to_string(),
        }
    }

    fn invalid_key() -> Self {
        Self {
            message: "Invalid API key.".to_string(),
        }
    }
}

impl IntoResponse for Unauthorized {
    fn into_response(self) -> Response<Body> {
        let body = serde_json::json!({
            "error": {
                "code": "UNAUTHORIZED",
                "message": self.message
            }
        });

        Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header("Content-Type", "application/json")
            .header("WWW-Authenticate", "Bearer")
            .body(Body::from(body.to_string()))
            .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_auth_config_default() {
        let config = AuthConfig::default();
        assert!(!config.enabled);
        assert!(config.api_keys.is_empty());
        assert!(config.public_paths.contains(&"/health".to_string()));
    }

    #[test]
    fn test_auth_state_public_paths() {
        let config = AuthConfig {
            enabled: true,
            api_keys: vec!["test-key".to_string()],
            public_paths: vec!["/health".to_string(), "/metrics".to_string()],
        };
        let state = AuthState::new(config);

        assert!(state.is_public_path("/health"));
        assert!(state.is_public_path("/metrics"));
        assert!(!state.is_public_path("/query"));
        assert!(!state.is_public_path("/admin/status"));
    }

    #[test]
    fn test_auth_state_validate_key() {
        let config = AuthConfig {
            enabled: true,
            api_keys: vec!["valid-key-1".to_string(), "valid-key-2".to_string()],
            public_paths: vec![],
        };
        let state = AuthState::new(config);

        assert!(state.validate_key("valid-key-1"));
        assert!(state.validate_key("valid-key-2"));
        assert!(!state.validate_key("invalid-key"));
    }

    #[test]
    fn test_auth_state_disabled() {
        let config = AuthConfig {
            enabled: false,
            api_keys: vec![],
            public_paths: vec![],
        };
        let state = AuthState::new(config);

        // When disabled, all keys are valid
        assert!(state.validate_key("any-key"));
        assert!(state.validate_key(""));
    }
}
