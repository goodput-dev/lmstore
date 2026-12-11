//! Who is calling the HTTP API.
//!
//! Every request to the query, admin and account APIs is resolved to a
//! [`Principal`], in this order:
//!
//! 1. A key in `Authorization: Bearer <key>` or `X-API-Key`:
//!    - a key from `auth.api_keys` is an unrestricted admin key;
//!    - a stored API key (`lms_key_…`) is scoped to its project;
//!    - a stored ingest key (`lms_ingest_…`) is refused (403): ingest keys
//!      only send telemetry.
//! 2. The UI's session cookie ([`SESSION_COOKIE`]), set by
//!    `POST /api/auth/login`.
//!
//! With authentication disabled every request is [`Principal::Open`].
//! Requests to public paths (`auth.public_paths`, the login endpoints and
//! the UI's static files under `/ui/`) go through without credentials.

use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, HeaderMap, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use lmql_auth::{ApiKey, AuthStore, Project, Role, UsageKind, User};
use lmql_core::AuthConfig;
use lmql_query::exec::ProjectScope;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::sync::Arc;
use tracing::warn;

use crate::api::error::ApiError;

/// Name of the UI's session cookie.
pub const SESSION_COOKIE: &str = "lmstore_session";

/// Paths that never need credentials (besides `auth.public_paths`).
const BUILTIN_PUBLIC: &[&str] = &[
    "/api/auth/config",
    "/api/auth/login",
    "/api/auth/logout",
    "/api/auth/signup",
    "/api/auth/device/",
];

/// The caller of a request.
#[derive(Clone, Debug)]
pub enum Principal {
    /// Authentication is disabled: full access.
    Open,
    /// A key from `auth.api_keys`: full access.
    ConfigAdmin,
    /// A user signed in to the UI.
    User(User),
    /// A stored API key, scoped to one project.
    Key { key: ApiKey, project: Project },
}

impl Principal {
    /// Full access to every organization and project.
    pub fn is_admin(&self) -> bool {
        match self {
            Principal::Open | Principal::ConfigAdmin => true,
            Principal::User(u) => u.server_admin,
            Principal::Key { .. } => false,
        }
    }

    pub fn user(&self) -> Option<&User> {
        match self {
            Principal::User(u) => Some(u),
            _ => None,
        }
    }

    /// Short description for responses and logs.
    pub fn kind(&self) -> &'static str {
        match self {
            Principal::Open => "open",
            Principal::ConfigAdmin => "admin_key",
            Principal::User(_) => "user",
            Principal::Key { .. } => "api_key",
        }
    }

    /// The caller's role in `project`, if any.
    pub fn project_role(
        &self,
        store: &AuthStore,
        project: &Project,
    ) -> Result<Option<Role>, ApiError> {
        if self.is_admin() {
            return Ok(Some(Role::Owner));
        }
        match self {
            Principal::User(user) => Ok(store.project_role(user, project)?),
            Principal::Key { key, project: own } if own.id == project.id => match key.kind {
                lmql_auth::KeyKind::Api { role } => Ok(Some(role)),
                lmql_auth::KeyKind::Ingest => Ok(None),
            },
            _ => Ok(None),
        }
    }

    /// The projects a query of this caller may read. `requested` is the
    /// project the request picked (`x-lmql-project` or the body's
    /// `project`); it becomes the default for sources that name none.
    ///
    /// Returns `None` for unrestricted callers that picked no project.
    pub fn query_scope(
        &self,
        store: Option<&AuthStore>,
        requested: Option<&str>,
    ) -> Result<Option<ProjectScope>, ApiError> {
        if self.is_admin() {
            return Ok(requested.map(ProjectScope::single));
        }
        match self {
            Principal::Key { project, .. } => {
                if let Some(r) = requested {
                    if r != project.slug {
                        return Err(ApiError::forbidden(format!(
                            "this key can only read project {:?}",
                            project.slug
                        )));
                    }
                }
                Ok(Some(ProjectScope::single(project.slug.clone())))
            }
            Principal::User(user) => {
                let store = store.ok_or_else(|| ApiError::Internal {
                    message: "identity store unavailable".into(),
                })?;
                let allowed = store
                    .projects_for_user(user)?
                    .into_iter()
                    .map(|(p, _)| p.slug);
                ProjectScope::new(allowed, requested.map(str::to_string))
                    .map(Some)
                    .map_err(ApiError::from)
            }
            Principal::Open | Principal::ConfigAdmin => unreachable!("admins are handled above"),
        }
    }

    /// Count a query against the quota of the project it defaults to.
    pub fn consume_query(
        &self,
        store: Option<&AuthStore>,
        scope: Option<&ProjectScope>,
    ) -> Result<(), ApiError> {
        let (Some(store), Some(slug)) = (store, scope.and_then(|s| s.default_project())) else {
            return Ok(());
        };
        if let Some(project) = store.project_by_slug(slug)? {
            store.consume(&project.id, UsageKind::Queries)?;
        }
        Ok(())
    }
}

/// Resolves the [`Principal`] of HTTP API requests.
#[derive(Clone)]
pub struct Authenticator {
    inner: Arc<Inner>,
}

struct Inner {
    enabled: bool,
    admin_key_hashes: HashSet<String>,
    public_paths: Vec<String>,
    store: Option<Arc<AuthStore>>,
}

fn key_hash(key: &str) -> String {
    format!("sha256:{:x}", Sha256::digest(key.as_bytes()))
}

/// Why a request has no principal.
enum Failure {
    Missing,
    Invalid,
    IngestKey,
}

impl Authenticator {
    pub fn new(config: &AuthConfig, store: Option<Arc<AuthStore>>) -> Self {
        let admin_key_hashes = config
            .api_keys
            .iter()
            .map(|k| match k.strip_prefix("sha256:") {
                Some(hex) => format!("sha256:{}", hex.to_ascii_lowercase()),
                None => key_hash(k),
            })
            .collect();
        Self {
            inner: Arc::new(Inner {
                enabled: config.enabled,
                admin_key_hashes,
                public_paths: config.public_paths.clone(),
                store,
            }),
        }
    }

    pub fn store(&self) -> Option<&Arc<AuthStore>> {
        self.inner.store.as_ref()
    }

    pub fn is_enabled(&self) -> bool {
        self.inner.enabled
    }

    /// Whether `path` is served without credentials.
    pub fn is_public(&self, path: &str) -> bool {
        self.inner
            .public_paths
            .iter()
            .any(|p| !p.is_empty() && path.starts_with(p.as_str()))
            || BUILTIN_PUBLIC.iter().any(|p| path.starts_with(p))
            || crate::api::ui::is_ui_path(path)
    }

    fn resolve(&self, headers: &HeaderMap) -> Result<Principal, Failure> {
        if !self.inner.enabled {
            return Ok(Principal::Open);
        }
        let key = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim())
            .map(|v| {
                v.strip_prefix("Bearer ")
                    .or_else(|| v.strip_prefix("bearer "))
                    .unwrap_or(v)
                    .trim()
            })
            .or_else(|| {
                headers
                    .get("x-api-key")
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
            })
            .filter(|k| !k.is_empty());
        if let Some(key) = key {
            if self.inner.admin_key_hashes.contains(&key_hash(key)) {
                return Ok(Principal::ConfigAdmin);
            }
            if let Some(store) = &self.inner.store {
                match store.lookup_key(key) {
                    Ok(Some((key, project))) if key.kind.can_query() => {
                        return Ok(Principal::Key { key, project })
                    }
                    Ok(Some(_)) => return Err(Failure::IngestKey),
                    Ok(None) => {}
                    Err(e) => warn!(error = %e, "Identity store lookup failed"),
                }
            }
            return Err(Failure::Invalid);
        }
        if let (Some(store), Some(token)) = (&self.inner.store, session_cookie(headers)) {
            match store.session_user(token) {
                Ok(Some(user)) => return Ok(Principal::User(user)),
                Ok(None) => {}
                Err(e) => warn!(error = %e, "Identity store lookup failed"),
            }
        }
        Err(Failure::Missing)
    }
}

/// The session token from the `Cookie` header, if any.
pub fn session_cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == SESSION_COOKIE)
        .map(|(_, value)| value.trim())
        .filter(|v| !v.is_empty())
}

/// A cross-site request: the `Origin` it came from is not this server.
fn cross_site(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let origin_host = origin
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(origin)
        .trim_end_matches('/');
    origin_host != host
}

fn reject(status: StatusCode, code: &str, message: &str) -> Response {
    let body = serde_json::json!({ "error": message, "code": code });
    let mut response = (status, axum::Json(body)).into_response();
    if status == StatusCode::UNAUTHORIZED {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, "Bearer".parse().unwrap());
    }
    response
}

/// Middleware: resolve the caller and store it in the request extensions.
pub async fn authenticate(
    State(auth): State<Authenticator>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let path = request.uri().path().to_string();
    let public = auth.is_public(&path);
    match auth.resolve(request.headers()) {
        Ok(principal) => {
            // Cookie-authenticated writes must come from this origin.
            if matches!(principal, Principal::User(_))
                && !matches!(
                    *request.method(),
                    Method::GET | Method::HEAD | Method::OPTIONS
                )
                && cross_site(request.headers())
            {
                return reject(
                    StatusCode::FORBIDDEN,
                    "FORBIDDEN",
                    "Cross-site request refused",
                );
            }
            request.extensions_mut().insert(principal);
            next.run(request).await
        }
        Err(_) if public => next.run(request).await,
        Err(Failure::Missing) => {
            warn!(path = %path, "Authentication failed: no credentials");
            reject(
                StatusCode::UNAUTHORIZED,
                "UNAUTHORIZED",
                "Missing credentials. Sign in, or send an API key in Authorization: Bearer <key> or X-API-Key.",
            )
        }
        Err(Failure::Invalid) => {
            warn!(path = %path, "Authentication failed: invalid API key");
            reject(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", "Invalid API key.")
        }
        Err(Failure::IngestKey) => reject(
            StatusCode::FORBIDDEN,
            "FORBIDDEN",
            "Ingest keys can only send telemetry; use an API key to query.",
        ),
    }
}

/// Middleware: only unrestricted callers (admin keys, server admins).
pub async fn require_admin(request: Request<Body>, next: Next) -> Response {
    match request.extensions().get::<Principal>() {
        Some(p) if p.is_admin() => next.run(request).await,
        Some(_) => reject(
            StatusCode::FORBIDDEN,
            "FORBIDDEN",
            "Administrator access required.",
        ),
        None => reject(
            StatusCode::UNAUTHORIZED,
            "UNAUTHORIZED",
            "Missing credentials.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_parsing() {
        let mut h = HeaderMap::new();
        h.insert(
            header::COOKIE,
            "a=1; lmstore_session=lms_session_x; b=2".parse().unwrap(),
        );
        assert_eq!(session_cookie(&h), Some("lms_session_x"));
        let h = HeaderMap::new();
        assert_eq!(session_cookie(&h), None);
    }

    #[test]
    fn cross_site_detection() {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, "localhost:8080".parse().unwrap());
        assert!(!cross_site(&h));
        h.insert(header::ORIGIN, "http://localhost:8080".parse().unwrap());
        assert!(!cross_site(&h));
        h.insert(header::ORIGIN, "https://evil.example".parse().unwrap());
        assert!(cross_site(&h));
    }

    #[test]
    fn scopes_follow_the_principal() {
        let store = AuthStore::temporary().unwrap();
        let alice = store.create_user("a@x.co", "", "password1", false).unwrap();
        let org = store.create_org("acme", "", Some(&alice.id)).unwrap();
        let p1 = store.create_project(&org.id, "p1", "").unwrap();
        store.create_project(&org.id, "p2", "").unwrap();
        let other = store.create_org("other", "", None).unwrap();
        store.create_project(&other.id, "secret", "").unwrap();

        let user = Principal::User(alice);
        let scope = user.query_scope(Some(&store), None).unwrap().unwrap();
        assert!(scope.allows("p1") && scope.allows("p2") && !scope.allows("secret"));
        assert_eq!(scope.default_project(), None);
        let scope = user.query_scope(Some(&store), Some("p2")).unwrap().unwrap();
        assert_eq!(scope.default_project(), Some("p2"));
        assert!(matches!(
            user.query_scope(Some(&store), Some("secret")),
            Err(ApiError::Forbidden { .. })
        ));

        let (plain, _) = store
            .create_key(
                &p1.id,
                lmql_auth::KeyKind::Api { role: Role::Viewer },
                "",
                None,
            )
            .unwrap();
        let (key, project) = store.lookup_key(&plain).unwrap().unwrap();
        let key = Principal::Key { key, project };
        let scope = key.query_scope(Some(&store), None).unwrap().unwrap();
        assert_eq!(scope.allowed().collect::<Vec<_>>(), vec!["p1"]);
        assert!(key.query_scope(Some(&store), Some("p2")).is_err());

        assert!(Principal::ConfigAdmin
            .query_scope(Some(&store), None)
            .unwrap()
            .is_none());
    }
}
