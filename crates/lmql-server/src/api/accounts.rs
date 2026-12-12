//! Accounts API: login, users, organizations, members, projects, keys,
//! quotas and usage. Used by the LMStore UI; also usable with an admin key.
//!
//! | Method | Path | Who |
//! |---|---|---|
//! | GET | `/api/auth/config` | anyone |
//! | POST | `/api/auth/login`, `/api/auth/logout`, `/api/auth/signup` | anyone |
//! | POST | `/api/auth/device/start`, `/api/auth/device/poll` | anyone (501 until "Login with Goodput" ships) |
//! | GET | `/api/auth/me` | signed in |
//! | POST | `/api/auth/password` | users |
//! | GET, POST | `/api/users` | server admins |
//! | GET, POST | `/api/orgs` | users (create: any user, becomes owner) |
//! | GET, PUT | `/api/orgs/{org}/members` | members (PUT: org admins) |
//! | DELETE | `/api/orgs/{org}/members/{user_id}` | org admins |
//! | GET, POST | `/api/orgs/{org}/projects` | members (POST: org admins) |
//! | DELETE | `/api/projects/{project}` | org admins |
//! | GET, POST | `/api/projects/{project}/keys` | project members |
//! | DELETE | `/api/projects/{project}/keys/{id}` | org admins, or the key's creator |
//! | GET, PUT | `/api/projects/{project}/quota` | viewers (PUT: server admins) |
//! | GET | `/api/projects/{project}/usage` | viewers |

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Extension, Json, Router,
};
use chrono::Duration;
use lmql_auth::device::{DeviceAuthProvider, GoodputDeviceFlow};
use lmql_auth::{AuthStore, KeyKind, Org, Project, Quota, Role, User};
use lmql_core::AuthConfig;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;

use crate::api::error::ApiError;
use crate::middleware::principal::{session_cookie, Principal, SESSION_COOKIE};

/// State of the accounts API.
#[derive(Clone)]
pub struct AccountsState {
    store: Option<Arc<AuthStore>>,
    config: AuthConfig,
    secure_cookies: bool,
    device: Arc<dyn DeviceAuthProvider>,
}

impl AccountsState {
    pub fn new(store: Option<Arc<AuthStore>>, config: AuthConfig, secure_cookies: bool) -> Self {
        Self {
            store,
            config,
            secure_cookies,
            device: Arc::new(GoodputDeviceFlow),
        }
    }

    fn store(&self) -> Result<&AuthStore, ApiError> {
        self.store
            .as_deref()
            .ok_or_else(|| ApiError::NotImplemented {
                message: "accounts are disabled on this server (auth.accounts = false)".into(),
            })
    }

    fn session_cookie(&self, token: &str, max_age: i64) -> HeaderValue {
        let secure = if self.secure_cookies { "; Secure" } else { "" };
        HeaderValue::from_str(&format!(
            "{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{}",
            SESSION_COOKIE, token, max_age, secure
        ))
        .expect("cookie is ASCII")
    }
}

/// The accounts routes (state applied).
pub fn accounts_router<S: Clone + Send + Sync + 'static>(state: AccountsState) -> Router<S> {
    Router::new()
        .route("/api/auth/config", get(auth_config))
        .route("/api/auth/login", post(login))
        .route("/api/auth/logout", post(logout))
        .route("/api/auth/signup", post(signup))
        .route("/api/auth/device/start", post(device_start))
        .route("/api/auth/device/poll", post(device_poll))
        .route("/api/auth/me", get(me))
        .route("/api/auth/password", post(change_password))
        .route("/api/users", get(list_users).post(create_user))
        .route("/api/orgs", get(list_orgs).post(create_org))
        .route("/api/orgs/:org/members", get(list_members).put(set_member))
        .route("/api/orgs/:org/members/:user_id", delete(remove_member))
        .route(
            "/api/orgs/:org/projects",
            get(list_projects).post(create_project),
        )
        .route("/api/projects/:project", delete(delete_project))
        .route(
            "/api/projects/:project/keys",
            get(list_keys).post(create_key),
        )
        .route("/api/projects/:project/keys/:id", delete(revoke_key))
        .route(
            "/api/projects/:project/quota",
            get(get_quota).put(set_quota),
        )
        .route("/api/projects/:project/usage", get(usage))
        .with_state(state)
}

type Caller = Option<Extension<Principal>>;

fn caller(p: Caller) -> Result<Principal, ApiError> {
    p.map(|Extension(p)| p)
        .ok_or_else(|| ApiError::unauthorized("Sign in first."))
}

/// Account management is for users and admin keys, not project keys.
fn manager(p: Caller) -> Result<Principal, ApiError> {
    let p = caller(p)?;
    if matches!(p, Principal::Key { .. }) {
        return Err(ApiError::forbidden(
            "project API keys cannot manage accounts",
        ));
    }
    Ok(p)
}

fn org_role(store: &AuthStore, p: &Principal, org: &Org) -> Result<Option<Role>, ApiError> {
    if p.is_admin() {
        return Ok(Some(Role::Owner));
    }
    match p.user() {
        Some(u) => Ok(store.role_in_org(&org.id, &u.id)?),
        None => Ok(None),
    }
}

fn find_org(store: &AuthStore, slug: &str) -> Result<Org, ApiError> {
    store
        .org_by_slug(slug)?
        .ok_or_else(|| ApiError::not_found(format!("organization {} not found", slug)))
}

/// The org and the caller's role, requiring at least `min`. Callers
/// without any role get 404, so slugs of other orgs do not leak.
fn org_with_role(
    store: &AuthStore,
    p: &Principal,
    slug: &str,
    min: Role,
) -> Result<(Org, Role), ApiError> {
    let org = find_org(store, slug)?;
    match org_role(store, p, &org)? {
        None => Err(ApiError::not_found(format!(
            "organization {} not found",
            slug
        ))),
        Some(r) if r < min => Err(ApiError::forbidden(format!(
            "needs the {} role in {}",
            min.as_str(),
            slug
        ))),
        Some(r) => Ok((org, r)),
    }
}

fn project_with_role(
    store: &AuthStore,
    p: &Principal,
    slug: &str,
    min: Role,
) -> Result<(Project, Role), ApiError> {
    let not_found = || ApiError::not_found(format!("project {} not found", slug));
    let project = store.project_by_slug(slug)?.ok_or_else(not_found)?;
    match p.project_role(store, &project)? {
        None => Err(not_found()),
        Some(r) if r < min => Err(ApiError::forbidden(format!(
            "needs the {} role in project {}",
            min.as_str(),
            slug
        ))),
        Some(r) => Ok((project, r)),
    }
}

// ---------------------------------------------------------------- sessions

#[derive(Serialize)]
struct AuthConfigResponse {
    auth_enabled: bool,
    accounts: bool,
    /// Anyone may sign up (or the store is empty and the first user may)
    signup: bool,
    /// "Login with Goodput" (device flow) is available
    device_login: bool,
}

async fn auth_config(State(s): State<AccountsState>) -> Json<AuthConfigResponse> {
    let empty = s.store.as_ref().is_some_and(|st| st.user_count() == 0);
    Json(AuthConfigResponse {
        auth_enabled: s.config.enabled,
        accounts: s.store.is_some(),
        signup: s.store.is_some() && (s.config.allow_signup || empty),
        device_login: false,
    })
}

#[derive(Deserialize)]
struct LoginRequest {
    email: String,
    password: String,
}

fn start_session(s: &AccountsState, user: &User) -> Result<Response, ApiError> {
    let ttl = Duration::hours(s.config.session_ttl_hours.max(1) as i64);
    let (token, session) = s.store()?.create_session(&user.id, ttl)?;
    let mut response = Json(json!({
        "user": user.public(),
        "expires_at": session.expires_at,
    }))
    .into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        s.session_cookie(&token, ttl.num_seconds()),
    );
    Ok(response)
}

async fn login(
    State(s): State<AccountsState>,
    Json(req): Json<LoginRequest>,
) -> Result<Response, ApiError> {
    let store = s.store()?.clone();
    // Argon2 is deliberately slow: keep it off the async workers.
    let user =
        tokio::task::spawn_blocking(move || store.verify_password(&req.email, &req.password))
            .await
            .map_err(|e| ApiError::Internal {
                message: e.to_string(),
            })??;
    match user {
        Some(user) => start_session(&s, &user),
        None => Err(ApiError::unauthorized("Wrong email or password.")),
    }
}

async fn logout(State(s): State<AccountsState>, headers: HeaderMap) -> Result<Response, ApiError> {
    if let (Ok(store), Some(token)) = (s.store(), session_cookie(&headers)) {
        store.delete_session(token)?;
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    response
        .headers_mut()
        .insert(header::SET_COOKIE, s.session_cookie("", 0));
    Ok(response)
}

#[derive(Deserialize)]
struct SignupRequest {
    email: String,
    password: String,
    #[serde(default)]
    name: String,
}

/// A free org slug derived from an email address.
fn personal_org_slug(store: &AuthStore, email: &str) -> Result<String, ApiError> {
    let base: String = email
        .split('@')
        .next()
        .unwrap_or("user")
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .chars()
        .take(48)
        .collect();
    let base = if base.is_empty() { "user".into() } else { base };
    for i in 0..1000 {
        let slug = if i == 0 {
            base.clone()
        } else {
            format!("{}-{}", base, i)
        };
        if store.org_by_slug(&slug)?.is_none() && store.project_by_slug(&slug)?.is_none() {
            return Ok(slug);
        }
    }
    Err(ApiError::Conflict {
        message: "cannot find a free organization name".into(),
    })
}

async fn signup(
    State(s): State<AccountsState>,
    Json(req): Json<SignupRequest>,
) -> Result<Response, ApiError> {
    let store = s.store()?;
    let first = store.user_count() == 0;
    if !first && !s.config.allow_signup {
        return Err(ApiError::forbidden(
            "sign-up is closed; ask an administrator for an account",
        ));
    }
    let user = if first {
        // The first user administers the server.
        let (user, _) = store.ensure_admin(&req.email, &req.password)?;
        user
    } else {
        let user = store.create_user(&req.email, &req.name, &req.password, false)?;
        let slug = personal_org_slug(store, &user.email)?;
        let org = store.create_org(&slug, &user.name, Some(&user.id))?;
        store.create_project(&org.id, &slug, &user.name)?;
        user
    };
    start_session(&s, &user)
}

async fn device_start(State(s): State<AccountsState>) -> Result<Response, ApiError> {
    let auth = s.device.start()?;
    Ok(Json(auth).into_response())
}

#[derive(Deserialize)]
struct DevicePollRequest {
    device_code: String,
}

async fn device_poll(
    State(s): State<AccountsState>,
    Json(req): Json<DevicePollRequest>,
) -> Result<Response, ApiError> {
    Ok(Json(s.device.poll(&req.device_code)?).into_response())
}

#[derive(Serialize)]
struct ProjectInfo {
    #[serde(flatten)]
    project: Project,
    org: String,
    role: Role,
}

async fn me(
    State(s): State<AccountsState>,
    p: Caller,
) -> Result<Json<serde_json::Value>, ApiError> {
    let p = caller(p)?;
    let store = s.store.as_deref();
    let org_slug = |id: &str| -> String {
        store
            .and_then(|st| st.org(id).ok().flatten())
            .map(|o| o.slug)
            .unwrap_or_default()
    };
    let projects: Vec<ProjectInfo> = match (&p, store) {
        (_, None) => Vec::new(),
        (Principal::Key { key, project }, _) => vec![ProjectInfo {
            org: org_slug(&project.org_id),
            project: project.clone(),
            role: match key.kind {
                KeyKind::Api { role } => role,
                KeyKind::Ingest => Role::Viewer,
            },
        }],
        (Principal::User(u), Some(st)) => st
            .projects_for_user(u)?
            .into_iter()
            .map(|(project, role)| ProjectInfo {
                org: org_slug(&project.org_id),
                project,
                role,
            })
            .collect(),
        (_, Some(st)) => st
            .projects()?
            .into_iter()
            .map(|project| ProjectInfo {
                org: org_slug(&project.org_id),
                project,
                role: Role::Owner,
            })
            .collect(),
    };
    let orgs: Vec<serde_json::Value> = match (&p, store) {
        (Principal::User(u), Some(st)) => st
            .orgs_for_user(u)?
            .into_iter()
            .map(|(org, role)| json!({ "id": org.id, "slug": org.slug, "name": org.name, "role": role }))
            .collect(),
        (Principal::Key { .. }, _) | (_, None) => Vec::new(),
        (_, Some(st)) => st
            .orgs()?
            .into_iter()
            .map(|org| json!({ "id": org.id, "slug": org.slug, "name": org.name, "role": Role::Owner }))
            .collect(),
    };
    Ok(Json(json!({
        "principal": p.kind(),
        "admin": p.is_admin(),
        "user": p.user().map(User::public),
        "orgs": orgs,
        "projects": projects,
    })))
}

#[derive(Deserialize)]
struct PasswordRequest {
    current_password: String,
    new_password: String,
}

async fn change_password(
    State(s): State<AccountsState>,
    p: Caller,
    Json(req): Json<PasswordRequest>,
) -> Result<StatusCode, ApiError> {
    let p = caller(p)?;
    let user = p
        .user()
        .ok_or_else(|| ApiError::bad_request("only signed-in users have a password"))?;
    let store = s.store()?;
    if store
        .verify_password(&user.email, &req.current_password)?
        .is_none()
    {
        return Err(ApiError::forbidden("the current password is wrong"));
    }
    store.set_password(&user.id, &req.new_password)?;
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------------- users

async fn list_users(
    State(s): State<AccountsState>,
    p: Caller,
) -> Result<Json<Vec<User>>, ApiError> {
    let p = manager(p)?;
    if !p.is_admin() {
        return Err(ApiError::forbidden("administrator access required"));
    }
    Ok(Json(s.store()?.users()?.iter().map(User::public).collect()))
}

#[derive(Deserialize)]
struct CreateUserRequest {
    email: String,
    password: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    server_admin: bool,
    /// Add the user to this organization...
    #[serde(default)]
    org: Option<String>,
    /// ...with this role (default member)
    #[serde(default)]
    role: Option<Role>,
}

async fn create_user(
    State(s): State<AccountsState>,
    p: Caller,
    Json(req): Json<CreateUserRequest>,
) -> Result<(StatusCode, Json<User>), ApiError> {
    let p = manager(p)?;
    if !p.is_admin() {
        return Err(ApiError::forbidden("administrator access required"));
    }
    let store = s.store()?;
    let org = req.org.as_deref().map(|o| find_org(store, o)).transpose()?;
    let user = store.create_user(&req.email, &req.name, &req.password, req.server_admin)?;
    if let Some(org) = org {
        store.set_member(&org.id, &user.id, req.role.unwrap_or(Role::Member))?;
    }
    Ok((StatusCode::CREATED, Json(user.public())))
}

// -------------------------------------------------------------------- orgs

async fn list_orgs(
    State(s): State<AccountsState>,
    p: Caller,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    let p = manager(p)?;
    let store = s.store()?;
    let orgs = match p.user() {
        Some(u) => store.orgs_for_user(u)?,
        None => store
            .orgs()?
            .into_iter()
            .map(|o| (o, Role::Owner))
            .collect(),
    };
    Ok(Json(
        orgs.into_iter()
            .map(|(org, role)| json!({ "id": org.id, "slug": org.slug, "name": org.name, "created_at": org.created_at, "role": role }))
            .collect(),
    ))
}

#[derive(Deserialize)]
struct CreateOrgRequest {
    slug: String,
    #[serde(default)]
    name: String,
}

async fn create_org(
    State(s): State<AccountsState>,
    p: Caller,
    Json(req): Json<CreateOrgRequest>,
) -> Result<(StatusCode, Json<Org>), ApiError> {
    let p = manager(p)?;
    let store = s.store()?;
    let org = store.create_org(&req.slug, &req.name, p.user().map(|u| u.id.as_str()))?;
    Ok((StatusCode::CREATED, Json(org)))
}

async fn list_members(
    State(s): State<AccountsState>,
    p: Caller,
    Path(org): Path<String>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    let p = manager(p)?;
    let store = s.store()?;
    let (org, _) = org_with_role(store, &p, &org, Role::Viewer)?;
    let mut out = Vec::new();
    for (user_id, role) in store.members(&org.id)? {
        if let Some(user) = store.user(&user_id)? {
            out.push(json!({ "user": user.public(), "role": role }));
        }
    }
    Ok(Json(out))
}

#[derive(Deserialize)]
struct SetMemberRequest {
    email: String,
    role: Role,
}

async fn set_member(
    State(s): State<AccountsState>,
    p: Caller,
    Path(org): Path<String>,
    Json(req): Json<SetMemberRequest>,
) -> Result<StatusCode, ApiError> {
    let p = manager(p)?;
    let store = s.store()?;
    let (org, my_role) = org_with_role(store, &p, &org, Role::Admin)?;
    let user = store
        .user_by_email(&req.email)?
        .ok_or_else(|| ApiError::not_found(format!("no user with email {}", req.email)))?;
    let current = store.role_in_org(&org.id, &user.id)?;
    // Only owners grant or take away admin and owner.
    if (req.role >= Role::Admin || current.is_some_and(|r| r >= Role::Admin))
        && my_role < Role::Owner
    {
        return Err(ApiError::forbidden(
            "only owners can manage admins and owners",
        ));
    }
    if current == Some(Role::Owner) && req.role < Role::Owner {
        let owners = store
            .members(&org.id)?
            .iter()
            .filter(|(_, r)| *r == Role::Owner)
            .count();
        if owners <= 1 {
            return Err(ApiError::bad_request(
                "an organization needs at least one owner",
            ));
        }
    }
    store.set_member(&org.id, &user.id, req.role)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_member(
    State(s): State<AccountsState>,
    p: Caller,
    Path((org, user_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let p = manager(p)?;
    let store = s.store()?;
    let (org, my_role) = org_with_role(store, &p, &org, Role::Admin)?;
    if store
        .role_in_org(&org.id, &user_id)?
        .is_some_and(|r| r >= Role::Admin)
        && my_role < Role::Owner
    {
        return Err(ApiError::forbidden(
            "only owners can remove admins and owners",
        ));
    }
    store.remove_member(&org.id, &user_id)?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------- projects

async fn list_projects(
    State(s): State<AccountsState>,
    p: Caller,
    Path(org): Path<String>,
) -> Result<Json<Vec<Project>>, ApiError> {
    let p = manager(p)?;
    let store = s.store()?;
    let (org, _) = org_with_role(store, &p, &org, Role::Viewer)?;
    Ok(Json(store.projects_in_org(&org.id)?))
}

#[derive(Deserialize)]
struct CreateProjectRequest {
    slug: String,
    #[serde(default)]
    name: String,
}

async fn create_project(
    State(s): State<AccountsState>,
    p: Caller,
    Path(org): Path<String>,
    Json(req): Json<CreateProjectRequest>,
) -> Result<(StatusCode, Json<Project>), ApiError> {
    let p = manager(p)?;
    let store = s.store()?;
    let (org, _) = org_with_role(store, &p, &org, Role::Admin)?;
    Ok((
        StatusCode::CREATED,
        Json(store.create_project(&org.id, &req.slug, &req.name)?),
    ))
}

async fn delete_project(
    State(s): State<AccountsState>,
    p: Caller,
    Path(project): Path<String>,
) -> Result<StatusCode, ApiError> {
    let p = manager(p)?;
    let store = s.store()?;
    let (project, _) = project_with_role(store, &p, &project, Role::Admin)?;
    store.delete_project(&project.id)?;
    Ok(StatusCode::NO_CONTENT)
}

// -------------------------------------------------------------------- keys

#[derive(Deserialize)]
struct CreateKeyRequest {
    #[serde(default)]
    name: String,
    /// `ingest` (default) or `api`
    #[serde(default)]
    kind: Option<String>,
    /// For API keys: `viewer` (default) or `member`
    #[serde(default)]
    role: Option<Role>,
}

#[derive(Serialize)]
struct CreatedKey {
    /// The key. Shown once; only its hash is stored.
    key: String,
    #[serde(flatten)]
    record: lmql_auth::ApiKey,
}

async fn list_keys(
    State(s): State<AccountsState>,
    p: Caller,
    Path(project): Path<String>,
) -> Result<Json<Vec<lmql_auth::ApiKey>>, ApiError> {
    let p = manager(p)?;
    let store = s.store()?;
    let (project, _) = project_with_role(store, &p, &project, Role::Member)?;
    Ok(Json(store.keys_for_project(&project.id)?))
}

async fn create_key(
    State(s): State<AccountsState>,
    p: Caller,
    Path(project): Path<String>,
    Json(req): Json<CreateKeyRequest>,
) -> Result<(StatusCode, Json<CreatedKey>), ApiError> {
    let p = manager(p)?;
    let store = s.store()?;
    let (project, my_role) = project_with_role(store, &p, &project, Role::Member)?;
    let kind = match req.kind.as_deref().unwrap_or("ingest") {
        "ingest" => KeyKind::Ingest,
        "api" => {
            let role = req.role.unwrap_or(Role::Viewer);
            if role > my_role {
                return Err(ApiError::forbidden(
                    "a key cannot have more access than you",
                ));
            }
            KeyKind::Api { role }
        }
        other => {
            return Err(ApiError::bad_request(format!(
                "kind must be ingest or api, not {:?}",
                other
            )))
        }
    };
    let (key, record) = store.create_key(
        &project.id,
        kind,
        &req.name,
        p.user().map(|u| u.id.as_str()),
    )?;
    Ok((StatusCode::CREATED, Json(CreatedKey { key, record })))
}

async fn revoke_key(
    State(s): State<AccountsState>,
    p: Caller,
    Path((project, id)): Path<(String, String)>,
) -> Result<Json<lmql_auth::ApiKey>, ApiError> {
    let p = manager(p)?;
    let store = s.store()?;
    let (project, role) = project_with_role(store, &p, &project, Role::Member)?;
    let key = store
        .key(&id)?
        .filter(|k| k.project_id == project.id)
        .ok_or_else(|| ApiError::not_found("key not found"))?;
    let own = p
        .user()
        .is_some_and(|u| key.created_by.as_deref() == Some(u.id.as_str()));
    if role < Role::Admin && !own {
        return Err(ApiError::forbidden(
            "only org admins can revoke keys they did not create",
        ));
    }
    Ok(Json(store.revoke_key(&key.id)?))
}

// ----------------------------------------------------------- quota, usage

async fn get_quota(
    State(s): State<AccountsState>,
    p: Caller,
    Path(project): Path<String>,
) -> Result<Json<Quota>, ApiError> {
    let p = manager(p)?;
    let store = s.store()?;
    let (project, _) = project_with_role(store, &p, &project, Role::Viewer)?;
    Ok(Json(store.quota(&project.id)?))
}

async fn set_quota(
    State(s): State<AccountsState>,
    p: Caller,
    Path(project): Path<String>,
    Json(quota): Json<Quota>,
) -> Result<Json<Quota>, ApiError> {
    let p = manager(p)?;
    if !p.is_admin() {
        return Err(ApiError::forbidden(
            "quotas are set by server administrators",
        ));
    }
    let store = s.store()?;
    let (project, _) = project_with_role(store, &p, &project, Role::Viewer)?;
    store.set_quota(&project.id, &quota)?;
    Ok(Json(quota))
}

#[derive(Deserialize)]
struct UsageQuery {
    #[serde(default)]
    days: Option<u32>,
}

async fn usage(
    State(s): State<AccountsState>,
    p: Caller,
    Path(project): Path<String>,
    Query(q): Query<UsageQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let p = manager(p)?;
    let store = s.store()?;
    let (project, _) = project_with_role(store, &p, &project, Role::Viewer)?;
    let days = q.days.unwrap_or(30).clamp(1, 366);
    Ok(Json(json!({
        "project": project.slug,
        "quota": store.quota(&project.id)?,
        "days": store.usage(&project.id, days)?,
    })))
}
