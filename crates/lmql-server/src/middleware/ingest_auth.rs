//! Ingest authentication for OTLP (gRPC and HTTP).
//!
//! Keys are read from `Authorization: Bearer <key>` (or a bare key),
//! `Authorization: Basic base64(user:key)` (the Langfuse SDKs' form: the
//! password is the key, or the user name when the password is empty),
//! `x-lmstore-key` or `x-api-key`, as HTTP headers or gRPC metadata.
//!
//! - **Ingest keys** (`auth.ingest_keys`) are scoped to one project: every
//!   record of the request goes to that project, whatever `x-lmql-project`
//!   or the resource attributes say.
//! - **API keys** (`auth.api_keys`, the query API's keys) are admin keys for
//!   ingest: they may write to any project and `x-lmql-project` is honoured.
//! - **Stored keys** (created in the UI or `/api/projects/{p}/keys`): ingest
//!   keys, and API keys with the `member` role, write to their project, and
//!   count against the project's daily ingest quota.
//! - With authentication disabled (`--no-auth`) ingest is open, as before.
//!
//! Keys are compared by their SHA-256 hash (the `sha256:<hex>` form used by
//! [`ApiKeyAuth`](super::ApiKeyAuth)), so configs can hold hashes only.

use lmql_auth::{AuthError, AuthStore, UsageKind};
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
    #[error("this key cannot ingest: use an ingest key or a member API key")]
    Forbidden,
    #[error(
        "only project ingest keys may be sent in the URL path: send admin and API keys \
         in the Authorization header instead"
    )]
    PathKeyForbidden,
    #[error("{0}")]
    QuotaExceeded(String),
}

impl IngestAuthError {
    /// HTTP status for the error.
    pub fn http_status(&self) -> u16 {
        match self {
            IngestAuthError::Missing | IngestAuthError::Invalid => 401,
            IngestAuthError::Forbidden | IngestAuthError::PathKeyForbidden => 403,
            IngestAuthError::QuotaExceeded(_) => 429,
        }
    }

    /// gRPC status for the error.
    pub fn grpc_status(&self) -> tonic::Status {
        match self {
            IngestAuthError::Missing | IngestAuthError::Invalid => {
                tonic::Status::unauthenticated(self.to_string())
            }
            IngestAuthError::Forbidden | IngestAuthError::PathKeyForbidden => {
                tonic::Status::permission_denied(self.to_string())
            }
            IngestAuthError::QuotaExceeded(_) => {
                tonic::Status::resource_exhausted(self.to_string())
            }
        }
    }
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

/// The key of an `Authorization` value: `Bearer <key>`, `Basic
/// base64(user:key)` (any case) or a bare key.
fn authorization_key(value: &str) -> String {
    let v = value.trim();
    if let Some(scheme) = v.get(..6) {
        if scheme.eq_ignore_ascii_case("basic ") {
            use base64::Engine;
            if let Some(pair) = base64::engine::general_purpose::STANDARD
                .decode(v[6..].trim())
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
            {
                let (user, password) = pair.split_once(':').unwrap_or((pair.as_str(), ""));
                let key = if password.is_empty() { user } else { password };
                return key.trim().to_string();
            }
        }
    }
    strip_bearer(v).to_string()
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
#[derive(Clone)]
pub struct IngestAuth {
    inner: Arc<Inner>,
}

struct Inner {
    enabled: bool,
    /// Stored keys (the identity store), if accounts are on
    store: Option<Arc<AuthStore>>,
    /// key hash -> project
    project_keys: HashMap<String, String>,
    admin_keys: HashSet<String>,
}

impl std::fmt::Debug for IngestAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IngestAuth")
            .field("enabled", &self.inner.enabled)
            .field("project_keys", &self.inner.project_keys.len())
            .field("stored_keys", &self.inner.store.is_some())
            .finish()
    }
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
        Self {
            inner: Arc::new(Inner {
                enabled: config.enabled,
                store: None,
                project_keys,
                admin_keys,
            }),
        }
    }

    /// Also accept keys stored in the identity store.
    pub fn with_store(self, store: Option<Arc<AuthStore>>) -> Self {
        let inner = &self.inner;
        Self {
            inner: Arc::new(Inner {
                enabled: inner.enabled,
                store,
                project_keys: inner.project_keys.clone(),
                admin_keys: inner.admin_keys.clone(),
            }),
        }
    }

    /// Warn at startup when authentication is on but no key could ever be
    /// accepted: none configured and no identity store to create them in.
    pub fn warn_if_unusable(&self) {
        let inner = &self.inner;
        if inner.enabled
            && inner.store.is_none()
            && inner.project_keys.is_empty()
            && inner.admin_keys.is_empty()
        {
            warn!(
                "Authentication is enabled but no ingest or API keys are configured: \
                 every OTLP export will be rejected. Configure auth.ingest_keys \
                 (or --ingest-key PROJECT=KEY), or use --no-auth for local development."
            );
        }
    }

    /// Open ingest (authentication disabled).
    pub fn disabled() -> Self {
        Self::new(&AuthConfig {
            enabled: false,
            ..Default::default()
        })
    }

    /// The identity store stored keys are looked up in, if any.
    pub fn store(&self) -> Option<&Arc<AuthStore>> {
        self.inner.store.as_ref()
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
        self.authenticate_inner(get, false)
    }

    /// Authenticate a request whose key came from the URL path
    /// (`/k/{key}/v1/...`). URLs end up in client settings, proxy and access
    /// logs, so only project ingest keys (configured `auth.ingest_keys` or
    /// stored `lms_ingest_` keys) are accepted there: admin keys and API keys
    /// are rejected with [`IngestAuthError::PathKeyForbidden`] (403).
    pub fn authenticate_path_key<'a>(
        &self,
        get: impl Fn(&str) -> Option<&'a str>,
    ) -> Result<IngestContext, IngestAuthError> {
        self.authenticate_inner(get, true)
    }

    fn authenticate_inner<'a>(
        &self,
        get: impl Fn(&str) -> Option<&'a str>,
        path_key: bool,
    ) -> Result<IngestContext, IngestAuthError> {
        let header_project = get(PROJECT_HEADER)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if !self.inner.enabled {
            return Ok(IngestContext::open(header_project));
        }
        let key = get("authorization")
            .map(authorization_key)
            .or_else(|| get(INGEST_KEY_HEADER).map(|k| k.trim().to_string()))
            .or_else(|| get("x-api-key").map(|k| k.trim().to_string()))
            .filter(|k| !k.is_empty())
            .ok_or(IngestAuthError::Missing)?;
        let key = key.as_str();
        let hash = key_hash(key);
        if let Some(project) = self.inner.project_keys.get(&hash) {
            return Ok(IngestContext {
                scope: IngestScope::Project(project.clone()),
                header_project: None,
            });
        }
        if self.inner.admin_keys.contains(&hash) {
            if path_key {
                return Err(IngestAuthError::PathKeyForbidden);
            }
            return Ok(IngestContext {
                scope: IngestScope::Admin,
                header_project,
            });
        }
        if let Some(store) = &self.inner.store {
            match store.lookup_key(key) {
                Ok(Some((stored, project))) => {
                    if path_key && stored.kind != lmql_auth::KeyKind::Ingest {
                        return Err(IngestAuthError::PathKeyForbidden);
                    }
                    if !stored.kind.can_ingest() {
                        return Err(IngestAuthError::Forbidden);
                    }
                    match store.consume(&project.id, UsageKind::IngestRequests) {
                        Ok(_) => {}
                        Err(e @ AuthError::QuotaExceeded { .. }) => {
                            return Err(IngestAuthError::QuotaExceeded(e.to_string()))
                        }
                        Err(e) => warn!(error = %e, "Cannot record ingest usage"),
                    }
                    return Ok(IngestContext {
                        scope: IngestScope::Project(project.slug),
                        header_project: None,
                    });
                }
                Ok(None) => {}
                Err(e) => warn!(error = %e, "Identity store lookup failed"),
            }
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
                    e.grpc_status()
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
    fn stored_keys_ingest_into_their_project_within_quota() {
        use lmql_auth::{KeyKind, Quota, Role};
        let store = Arc::new(AuthStore::temporary().unwrap());
        let org = store.create_org("acme", "", None).unwrap();
        let p = store.create_project(&org.id, "checkout", "").unwrap();
        let (ingest, _) = store.create_key(&p.id, KeyKind::Ingest, "", None).unwrap();
        let (viewer, _) = store
            .create_key(&p.id, KeyKind::Api { role: Role::Viewer }, "", None)
            .unwrap();
        let (member, _) = store
            .create_key(&p.id, KeyKind::Api { role: Role::Member }, "", None)
            .unwrap();
        let auth = IngestAuth::new(&config(true)).with_store(Some(store.clone()));
        let bearer = |k: &str| format!("Bearer {}", k);
        let ctx = auth_with(
            &auth,
            &[
                ("authorization", &bearer(&ingest)),
                ("x-lmql-project", "other"),
            ],
        )
        .unwrap();
        assert_eq!(ctx.scope, IngestScope::Project("checkout".into()));
        assert_eq!(ctx.header_project, None);
        let ctx = auth_with(&auth, &[("x-lmstore-key", member.as_str())]).unwrap();
        assert_eq!(ctx.scope, IngestScope::Project("checkout".into()));
        assert_eq!(
            auth_with(&auth, &[("authorization", &bearer(&viewer))]),
            Err(IngestAuthError::Forbidden)
        );
        // Config keys still work alongside stored keys
        assert!(auth_with(&auth, &[("authorization", "Bearer lms_ingest_a")]).is_ok());

        store
            .set_quota(
                &p.id,
                &Quota {
                    ingest_requests_per_day: Some(2),
                    ..Default::default()
                },
            )
            .unwrap();
        let err = auth_with(&auth, &[("authorization", &bearer(&ingest))]).unwrap_err();
        assert!(matches!(err, IngestAuthError::QuotaExceeded(_)), "{err}");
        assert_eq!(err.http_status(), 429);
        assert_eq!(err.grpc_status().code(), tonic::Code::ResourceExhausted);
    }

    #[test]
    fn path_keys_must_be_project_ingest_keys() {
        use lmql_auth::{KeyKind, Role};
        let store = Arc::new(AuthStore::temporary().unwrap());
        let org = store.create_org("acme", "", None).unwrap();
        let p = store.create_project(&org.id, "checkout", "").unwrap();
        let (ingest, _) = store.create_key(&p.id, KeyKind::Ingest, "", None).unwrap();
        let (member, _) = store
            .create_key(&p.id, KeyKind::Api { role: Role::Member }, "", None)
            .unwrap();
        let (viewer, _) = store
            .create_key(&p.id, KeyKind::Api { role: Role::Viewer }, "", None)
            .unwrap();
        let auth = IngestAuth::new(&config(true)).with_store(Some(store));
        let path = |k: &str| {
            let value = format!("Bearer {}", k);
            auth.authenticate_path_key(|name| (name == "authorization").then_some(value.as_str()))
                .map(|ctx| ctx.scope)
        };
        // Project ingest keys: configured and stored
        assert_eq!(
            path("lms_ingest_a"),
            Ok(IngestScope::Project("team-a".into()))
        );
        assert_eq!(
            path("lms_ingest_b"),
            Ok(IngestScope::Project("team-b".into()))
        );
        assert_eq!(path(&ingest), Ok(IngestScope::Project("checkout".into())));
        // Admin (config API) keys and stored API keys: 403, even though they
        // could ingest from a header
        for key in ["admin-key", member.as_str(), viewer.as_str()] {
            let err = path(key).unwrap_err();
            assert_eq!(err, IngestAuthError::PathKeyForbidden, "{key}");
            assert_eq!(err.http_status(), 403);
        }
        assert!(auth_with(&auth, &[("authorization", "admin-key")]).is_ok());
        assert!(auth_with(&auth, &[("authorization", &format!("Bearer {member}"))]).is_ok());
        // Unknown keys are still 401
        assert_eq!(path("nope"), Err(IngestAuthError::Invalid));
    }

    #[test]
    fn basic_auth_carries_the_key_in_the_password_or_user() {
        use base64::Engine;
        let auth = IngestAuth::new(&config(true));
        let basic = |pair: &str| {
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(pair)
            )
        };
        for pair in ["pk-anything:lms_ingest_a", "lms_ingest_a:"] {
            let ctx = auth_with(&auth, &[("authorization", &basic(pair))]).unwrap();
            assert_eq!(ctx.scope, IngestScope::Project("team-a".into()), "{pair}");
        }
        assert!(matches!(
            auth_with(&auth, &[("authorization", &basic("lms_ingest_a:wrong"))]),
            Err(IngestAuthError::Invalid)
        ));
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
