//! Ingest authentication for OTLP (gRPC and HTTP).
//!
//! Keys are read from `Authorization: Bearer <key>` (or a bare key),
//! `x-lmstore-key` or `x-api-key`, as HTTP headers or gRPC metadata.
//!
//! - **Ingest keys** (`auth.ingest_keys`) are scoped to one project: every
//!   record of the request goes to that project, whatever `x-lmql-project`
//!   or the resource attributes say.
//! - **API keys** (`auth.api_keys`, the query API's keys) are admin keys for
//!   ingest: they may write to any project and `x-lmql-project` is honoured.
//! - With authentication disabled (`--no-auth`) ingest is open, as before.
//!
//! Keys are compared by their SHA-256 hash (the `sha256:<hex>` form used by
//! [`ApiKeyAuth`](super::ApiKeyAuth)), so configs can hold hashes only.

use lmql_core::AuthConfig;
use lmql_ingest::otlp::{IngestContext, IngestScope, PROJECT_HEADER};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tracing::warn;

/// Header / metadata carrying an ingest key (besides `Authorization`).
pub const INGEST_KEY_HEADER: &str = "x-lmstore-key";

/// Why a request was not authenticated.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum IngestAuthError {
    #[error("missing ingest key: send Authorization: Bearer <key> or x-lmstore-key")]
    Missing,
    #[error("invalid ingest key")]
    Invalid,
}

fn key_hash(key: &str) -> String {
    format!("sha256:{:x}", Sha256::digest(key.as_bytes()))
}

fn normalized_hash(hash: &str) -> String {
    format!(
        "sha256:{}",
        hash.trim_start_matches("sha256:").to_ascii_lowercase()
    )
}

/// The key of an `Authorization` value: `Bearer <key>` (any case) or a bare key.
fn strip_bearer(value: &str) -> &str {
    let v = value.trim();
    match v.get(..6) {
        Some(scheme)
            if scheme.eq_ignore_ascii_case("bearer")
                && v[6..].chars().next().is_none_or(char::is_whitespace) =>
        {
            v[6..].trim()
        }
        _ => v,
    }
}

/// Resolves the [`IngestContext`] of OTLP requests.
#[derive(Clone, Debug)]
pub struct IngestAuth {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    enabled: bool,
    /// key hash -> project
    project_keys: HashMap<String, String>,
    admin_keys: HashSet<String>,
}

impl IngestAuth {
    /// Build from the server's auth configuration.
    pub fn new(config: &AuthConfig) -> Self {
        let project_keys: HashMap<String, String> = config
            .ingest_keys
            .iter()
            .map(|k| {
                let hash = match (&k.key, &k.key_sha256) {
                    (Some(key), _) => key_hash(key),
                    (None, Some(hash)) => normalized_hash(hash),
                    (None, None) => unreachable!("validated when the config is read"),
                };
                (hash, k.project.clone())
            })
            .collect();
        let admin_keys: HashSet<String> = config
            .api_keys
            .iter()
            .map(|k| {
                if k.starts_with("sha256:") {
                    normalized_hash(k)
                } else {
                    key_hash(k)
                }
            })
            .collect();
        if config.enabled && project_keys.is_empty() && admin_keys.is_empty() {
            warn!(
                "Authentication is enabled but no ingest or API keys are configured: \
                 every OTLP export will be rejected. Configure auth.ingest_keys \
                 (or --ingest-key PROJECT=KEY), or use --no-auth for local development."
            );
        }
        Self {
            inner: Arc::new(Inner {
                enabled: config.enabled,
                project_keys,
                admin_keys,
            }),
        }
    }

    /// Open ingest (authentication disabled).
    pub fn disabled() -> Self {
        Self::new(&AuthConfig {
            enabled: false,
            ..Default::default()
        })
    }

    /// Whether keys are required.
    pub fn is_enabled(&self) -> bool {
        self.inner.enabled
    }

    /// Authenticate a request from a header lookup (`get(name)` returns the
    /// value of the header or metadata entry `name`, lowercase).
    pub fn authenticate<'a>(
        &self,
        get: impl Fn(&str) -> Option<&'a str>,
    ) -> Result<IngestContext, IngestAuthError> {
        let header_project = get(PROJECT_HEADER)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if !self.inner.enabled {
            return Ok(IngestContext::open(header_project));
        }
        let key = get("authorization")
            .map(strip_bearer)
            .or_else(|| get(INGEST_KEY_HEADER).map(str::trim))
            .or_else(|| get("x-api-key").map(str::trim))
            .filter(|k| !k.is_empty())
            .ok_or(IngestAuthError::Missing)?;
        let hash = key_hash(key);
        if let Some(project) = self.inner.project_keys.get(&hash) {
            return Ok(IngestContext {
                scope: IngestScope::Project(project.clone()),
                header_project: None,
            });
        }
        if self.inner.admin_keys.contains(&hash) {
            return Ok(IngestContext {
                scope: IngestScope::Admin,
                header_project,
            });
        }
        Err(IngestAuthError::Invalid)
    }

    /// A tonic interceptor that authenticates gRPC requests and stores the
    /// resulting [`IngestContext`] in the request extensions.
    pub fn grpc_interceptor(
        &self,
    ) -> impl Fn(tonic::Request<()>) -> Result<tonic::Request<()>, tonic::Status> + Clone {
        let auth = self.clone();
        move |mut request: tonic::Request<()>| {
            let metadata = request.metadata();
            let ctx = auth
                .authenticate(|name| metadata.get(name).and_then(|v| v.to_str().ok()))
                .map_err(|e| {
                    lmql_core::metrics::record_ingest_auth_failure("grpc");
                    tonic::Status::unauthenticated(e.to_string())
                })?;
            request.extensions_mut().insert(ctx);
            Ok(request)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lmql_core::IngestKeyConfig;

    fn config(enabled: bool) -> AuthConfig {
        AuthConfig {
            enabled,
            api_keys: vec!["admin-key".into()],
            ingest_keys: vec![
                IngestKeyConfig::parse("team-a=lms_ingest_a").unwrap(),
                IngestKeyConfig::parse(&format!(
                    "team-b=sha256:{}",
                    &key_hash("lms_ingest_b")[7..]
                ))
                .unwrap(),
            ],
            ..Default::default()
        }
    }

    fn auth_with(
        auth: &IngestAuth,
        headers: &[(&str, &str)],
    ) -> Result<IngestContext, IngestAuthError> {
        auth.authenticate(|name| headers.iter().find(|(k, _)| *k == name).map(|(_, v)| *v))
    }

    #[test]
    fn project_keys_pin_the_project() {
        let auth = IngestAuth::new(&config(true));
        let ctx = auth_with(
            &auth,
            &[
                ("authorization", "Bearer lms_ingest_a"),
                ("x-lmql-project", "someone-else"),
            ],
        )
        .unwrap();
        assert_eq!(ctx.scope, IngestScope::Project("team-a".into()));
        assert_eq!(ctx.header_project, None);
        // Pre-hashed key, sent in x-lmstore-key
        let ctx = auth_with(&auth, &[("x-lmstore-key", "lms_ingest_b")]).unwrap();
        assert_eq!(ctx.scope, IngestScope::Project("team-b".into()));
    }

    #[test]
    fn admin_keys_may_choose_the_project() {
        let auth = IngestAuth::new(&config(true));
        let ctx = auth_with(
            &auth,
            &[("authorization", "admin-key"), ("x-lmql-project", "p1")],
        )
        .unwrap();
        assert_eq!(ctx.scope, IngestScope::Admin);
        assert_eq!(ctx.header_project.as_deref(), Some("p1"));
    }

    #[test]
    fn missing_and_wrong_keys_are_rejected() {
        let auth = IngestAuth::new(&config(true));
        assert_eq!(auth_with(&auth, &[]), Err(IngestAuthError::Missing));
        assert_eq!(
            auth_with(&auth, &[("authorization", "Bearer ")]),
            Err(IngestAuthError::Missing)
        );
        assert_eq!(
            auth_with(&auth, &[("authorization", "Bearer nope")]),
            Err(IngestAuthError::Invalid)
        );
    }

    #[test]
    fn disabled_auth_is_open() {
        let auth = IngestAuth::new(&config(false));
        let ctx = auth_with(&auth, &[("x-lmql-project", "p")]).unwrap();
        assert_eq!(ctx, IngestContext::open(Some("p".into())));
        assert!(!IngestAuth::disabled().is_enabled());
    }

    #[test]
    fn grpc_interceptor_sets_the_context() {
        let auth = IngestAuth::new(&config(true));
        let intercept = auth.grpc_interceptor();
        let mut request = tonic::Request::new(());
        request
            .metadata_mut()
            .insert("authorization", "Bearer lms_ingest_a".parse().unwrap());
        let request = intercept(request).unwrap();
        assert_eq!(
            request.extensions().get::<IngestContext>().unwrap().scope,
            IngestScope::Project("team-a".into())
        );
        let status = intercept(tonic::Request::new(())).unwrap_err();
        assert_eq!(status.code(), tonic::Code::Unauthenticated);
    }
}
