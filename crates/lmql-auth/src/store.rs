//! The identity store: users, organizations, memberships, projects, keys,
//! sessions, quotas and usage counters, in a sled database next to the
//! server's data.

use crate::model::*;
use crate::secret;
use crate::{AuthError, Result};
use chrono::{Duration, Utc};
use serde::{de::DeserializeOwned, Serialize};
use std::path::Path;

/// The identity store. Cheap to clone (sled handles are reference counted).
#[derive(Clone)]
pub struct AuthStore {
    db: sled::Db,
    users: sled::Tree,
    users_by_email: sled::Tree,
    orgs: sled::Tree,
    orgs_by_slug: sled::Tree,
    /// `org_id \0 user_id` -> Role
    members: sled::Tree,
    projects: sled::Tree,
    projects_by_slug: sled::Tree,
    keys: sled::Tree,
    keys_by_hash: sled::Tree,
    sessions: sled::Tree,
    quotas: sled::Tree,
    /// `project_id \0 day \0 kind` -> u64 (big endian)
    usage: sled::Tree,
}

impl std::fmt::Debug for AuthStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthStore").finish_non_exhaustive()
    }
}

fn enc<T: Serialize>(v: &T) -> Result<Vec<u8>> {
    serde_json::to_vec(v).map_err(|e| AuthError::Storage(e.to_string()))
}

fn dec<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|e| AuthError::Storage(e.to_string()))
}

fn pair_key(a: &str, b: &str) -> Vec<u8> {
    let mut k = Vec::with_capacity(a.len() + b.len() + 1);
    k.extend_from_slice(a.as_bytes());
    k.push(0);
    k.extend_from_slice(b.as_bytes());
    k
}

/// Slugs: 1–64 of `a-z 0-9 - _`, starting with a letter or digit.
pub fn validate_slug(slug: &str) -> Result<()> {
    let ok = !slug.is_empty()
        && slug.len() <= 64
        && slug
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        && slug
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric());
    if ok {
        Ok(())
    } else {
        Err(AuthError::Invalid(format!(
            "{:?} is not a valid name: use 1-64 lowercase letters, digits, '-' or '_'",
            slug
        )))
    }
}

fn normalize_email(email: &str) -> Result<String> {
    let email = email.trim().to_ascii_lowercase();
    let valid = email
        .split_once('@')
        .is_some_and(|(local, domain)| !local.is_empty() && domain.contains('.'));
    if !valid || email.len() > 254 {
        return Err(AuthError::Invalid(format!(
            "{:?} is not an email address",
            email
        )));
    }
    Ok(email)
}

/// Minimum password length.
pub const MIN_PASSWORD_LEN: usize = 8;

fn today() -> String {
    Utc::now().format("%Y-%m-%d").to_string()
}

impl AuthStore {
    /// Open (or create) the store in directory `path`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let db = sled::open(path.as_ref()).map_err(|e| {
            AuthError::Storage(format!(
                "cannot open identity store {}: {}",
                path.as_ref().display(),
                e
            ))
        })?;
        Self::from_db(db)
    }

    /// A store that lives in memory only (tests).
    pub fn temporary() -> Result<Self> {
        let db = sled::Config::new()
            .temporary(true)
            .open()
            .map_err(|e| AuthError::Storage(e.to_string()))?;
        Self::from_db(db)
    }

    fn from_db(db: sled::Db) -> Result<Self> {
        let t = |name: &str| db.open_tree(name).map_err(AuthError::from);
        Ok(Self {
            users: t("users")?,
            users_by_email: t("users_by_email")?,
            orgs: t("orgs")?,
            orgs_by_slug: t("orgs_by_slug")?,
            members: t("members")?,
            projects: t("projects")?,
            projects_by_slug: t("projects_by_slug")?,
            keys: t("keys")?,
            keys_by_hash: t("keys_by_hash")?,
            sessions: t("sessions")?,
            quotas: t("quotas")?,
            usage: t("usage")?,
            db,
        })
    }

    /// Flush to disk.
    pub fn flush(&self) -> Result<()> {
        self.db.flush()?;
        Ok(())
    }

    fn get<T: DeserializeOwned>(tree: &sled::Tree, key: impl AsRef<[u8]>) -> Result<Option<T>> {
        tree.get(key)?.map(|v| dec(&v)).transpose()
    }

    fn get_id(tree: &sled::Tree, key: &str) -> Result<Option<String>> {
        Ok(tree
            .get(key.as_bytes())?
            .map(|v| String::from_utf8_lossy(&v).into_owned()))
    }

    // ---------------------------------------------------------------- users

    /// Number of users.
    pub fn user_count(&self) -> usize {
        self.users.len()
    }

    /// Create a user with a password (hashed with Argon2id).
    pub fn create_user(
        &self,
        email: &str,
        name: &str,
        password: &str,
        server_admin: bool,
    ) -> Result<User> {
        let email = normalize_email(email)?;
        if password.chars().count() < MIN_PASSWORD_LEN {
            return Err(AuthError::Invalid(format!(
                "passwords need at least {} characters",
                MIN_PASSWORD_LEN
            )));
        }
        let user = User {
            id: uuid::Uuid::new_v4().to_string(),
            name: if name.trim().is_empty() {
                email.split('@').next().unwrap_or_default().to_string()
            } else {
                name.trim().to_string()
            },
            email: email.clone(),
            server_admin,
            created_at: Utc::now(),
            password_hash: secret::hash_password(password)?,
        };
        // Claim the email first so concurrent sign-ups cannot both succeed.
        if self
            .users_by_email
            .compare_and_swap(email.as_bytes(), None::<&[u8]>, Some(user.id.as_bytes()))?
            .is_err()
        {
            return Err(AuthError::Conflict(format!(
                "a user with email {} exists",
                email
            )));
        }
        self.users.insert(user.id.as_bytes(), enc(&user)?)?;
        Ok(user)
    }

    pub fn user(&self, id: &str) -> Result<Option<User>> {
        Self::get(&self.users, id)
    }

    pub fn user_by_email(&self, email: &str) -> Result<Option<User>> {
        let Ok(email) = normalize_email(email) else {
            return Ok(None);
        };
        match Self::get_id(&self.users_by_email, &email)? {
            Some(id) => self.user(&id),
            None => Ok(None),
        }
    }

    pub fn users(&self) -> Result<Vec<User>> {
        self.users.iter().values().map(|v| dec(&v?)).collect()
    }

    /// The user with this email and password, if they match.
    pub fn verify_password(&self, email: &str, password: &str) -> Result<Option<User>> {
        match self.user_by_email(email)? {
            Some(user) if secret::verify_password(password, &user.password_hash) => Ok(Some(user)),
            Some(_) => Ok(None),
            None => {
                // Spend the same time as a real check, so response times do
                // not reveal which emails exist.
                secret::verify_password(password, secret::dummy_hash());
                Ok(None)
            }
        }
    }

    pub fn set_password(&self, user_id: &str, password: &str) -> Result<()> {
        if password.chars().count() < MIN_PASSWORD_LEN {
            return Err(AuthError::Invalid(format!(
                "passwords need at least {} characters",
                MIN_PASSWORD_LEN
            )));
        }
        let mut user = self.user(user_id)?.ok_or(AuthError::NotFound("user"))?;
        user.password_hash = secret::hash_password(password)?;
        self.users.insert(user.id.as_bytes(), enc(&user)?)?;
        // Changing the password signs out every session of the user.
        for entry in self.sessions.iter() {
            let (k, v) = entry?;
            let session: Session = dec(&v)?;
            if session.user_id == user_id {
                self.sessions.remove(k)?;
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------- sessions

    /// Start a session for `user_id`; returns the cookie token (shown once).
    pub fn create_session(&self, user_id: &str, ttl: Duration) -> Result<(String, Session)> {
        let token = secret::random_token("lms_session_");
        let now = Utc::now();
        let session = Session {
            user_id: user_id.to_string(),
            created_at: now,
            expires_at: now + ttl,
        };
        self.sessions
            .insert(secret::sha256(&token).as_bytes(), enc(&session)?)?;
        Ok((token, session))
    }

    /// The user of a live session.
    pub fn session_user(&self, token: &str) -> Result<Option<User>> {
        let key = secret::sha256(token);
        let Some(session) = Self::get::<Session>(&self.sessions, key.as_bytes())? else {
            return Ok(None);
        };
        if session.expires_at <= Utc::now() {
            self.sessions.remove(key.as_bytes())?;
            return Ok(None);
        }
        self.user(&session.user_id)
    }

    pub fn delete_session(&self, token: &str) -> Result<()> {
        self.sessions.remove(secret::sha256(token).as_bytes())?;
        Ok(())
    }

    /// Remove expired sessions; returns how many.
    pub fn purge_expired_sessions(&self) -> Result<usize> {
        let now = Utc::now();
        let mut n = 0;
        for entry in self.sessions.iter() {
            let (k, v) = entry?;
            let session: Session = dec(&v)?;
            if session.expires_at <= now {
                self.sessions.remove(k)?;
                n += 1;
            }
        }
        Ok(n)
    }

    // ----------------------------------------------------------------- orgs

    /// Create an organization owned by `owner` (if any).
    pub fn create_org(&self, slug: &str, name: &str, owner: Option<&str>) -> Result<Org> {
        validate_slug(slug)?;
        let org = Org {
            id: uuid::Uuid::new_v4().to_string(),
            slug: slug.to_string(),
            name: if name.trim().is_empty() {
                slug.to_string()
            } else {
                name.trim().to_string()
            },
            created_at: Utc::now(),
        };
        if self
            .orgs_by_slug
            .compare_and_swap(slug.as_bytes(), None::<&[u8]>, Some(org.id.as_bytes()))?
            .is_err()
        {
            return Err(AuthError::Conflict(format!(
                "an organization named {} exists",
                slug
            )));
        }
        self.orgs.insert(org.id.as_bytes(), enc(&org)?)?;
        if let Some(owner) = owner {
            self.set_member(&org.id, owner, Role::Owner)?;
        }
        Ok(org)
    }

    pub fn org(&self, id: &str) -> Result<Option<Org>> {
        Self::get(&self.orgs, id)
    }

    pub fn org_by_slug(&self, slug: &str) -> Result<Option<Org>> {
        match Self::get_id(&self.orgs_by_slug, slug)? {
            Some(id) => self.org(&id),
            None => Ok(None),
        }
    }

    pub fn orgs(&self) -> Result<Vec<Org>> {
        let mut orgs: Vec<Org> = self
            .orgs
            .iter()
            .values()
            .map(|v| dec(&v?))
            .collect::<Result<_>>()?;
        orgs.sort_by(|a, b| a.slug.cmp(&b.slug));
        Ok(orgs)
    }

    /// Delete an organization with its projects, keys and memberships. The
    /// stored data of its projects is not deleted.
    pub fn delete_org(&self, org_id: &str) -> Result<()> {
        let org = self
            .org(org_id)?
            .ok_or(AuthError::NotFound("organization"))?;
        for project in self.projects_in_org(org_id)? {
            self.delete_project(&project.id)?;
        }
        for (user_id, _) in self.members(org_id)? {
            self.members.remove(pair_key(org_id, &user_id))?;
        }
        self.orgs_by_slug.remove(org.slug.as_bytes())?;
        self.orgs.remove(org.id.as_bytes())?;
        Ok(())
    }

    /// Add a member, or change their role.
    pub fn set_member(&self, org_id: &str, user_id: &str, role: Role) -> Result<()> {
        if self.org(org_id)?.is_none() {
            return Err(AuthError::NotFound("organization"));
        }
        if self.user(user_id)?.is_none() {
            return Err(AuthError::NotFound("user"));
        }
        self.members
            .insert(pair_key(org_id, user_id), enc(&role)?)?;
        Ok(())
    }

    pub fn remove_member(&self, org_id: &str, user_id: &str) -> Result<()> {
        let owners = self
            .members(org_id)?
            .into_iter()
            .filter(|(_, r)| *r == Role::Owner)
            .count();
        if owners <= 1 && self.role_in_org(org_id, user_id)? == Some(Role::Owner) {
            return Err(AuthError::Invalid(
                "an organization needs at least one owner".into(),
            ));
        }
        self.members.remove(pair_key(org_id, user_id))?;
        Ok(())
    }

    /// The members of an organization: (user id, role).
    pub fn members(&self, org_id: &str) -> Result<Vec<(String, Role)>> {
        let mut prefix = org_id.as_bytes().to_vec();
        prefix.push(0);
        self.members
            .scan_prefix(&prefix)
            .map(|entry| {
                let (k, v) = entry?;
                let user_id = String::from_utf8_lossy(&k[prefix.len()..]).into_owned();
                Ok((user_id, dec(&v)?))
            })
            .collect()
    }

    pub fn role_in_org(&self, org_id: &str, user_id: &str) -> Result<Option<Role>> {
        Self::get(&self.members, pair_key(org_id, user_id))
    }

    /// The organizations a user belongs to, with their role.
    pub fn orgs_for_user(&self, user: &User) -> Result<Vec<(Org, Role)>> {
        let mut out = Vec::new();
        for org in self.orgs()? {
            let role = if user.server_admin {
                Some(Role::Owner)
            } else {
                self.role_in_org(&org.id, &user.id)?
            };
            if let Some(role) = role {
                out.push((org, role));
            }
        }
        Ok(out)
    }

    // ------------------------------------------------------------- projects

    /// Create a project in an organization. The slug is global: it is the
    /// storage project name.
    pub fn create_project(&self, org_id: &str, slug: &str, name: &str) -> Result<Project> {
        validate_slug(slug)?;
        if self.org(org_id)?.is_none() {
            return Err(AuthError::NotFound("organization"));
        }
        let project = Project {
            id: uuid::Uuid::new_v4().to_string(),
            org_id: org_id.to_string(),
            slug: slug.to_string(),
            name: if name.trim().is_empty() {
                slug.to_string()
            } else {
                name.trim().to_string()
            },
            created_at: Utc::now(),
        };
        if self
            .projects_by_slug
            .compare_and_swap(slug.as_bytes(), None::<&[u8]>, Some(project.id.as_bytes()))?
            .is_err()
        {
            return Err(AuthError::Conflict(format!(
                "a project named {} exists",
                slug
            )));
        }
        self.projects
            .insert(project.id.as_bytes(), enc(&project)?)?;
        Ok(project)
    }

    pub fn project(&self, id: &str) -> Result<Option<Project>> {
        Self::get(&self.projects, id)
    }

    pub fn project_by_slug(&self, slug: &str) -> Result<Option<Project>> {
        match Self::get_id(&self.projects_by_slug, slug)? {
            Some(id) => self.project(&id),
            None => Ok(None),
        }
    }

    pub fn projects(&self) -> Result<Vec<Project>> {
        let mut projects: Vec<Project> = self
            .projects
            .iter()
            .values()
            .map(|v| dec(&v?))
            .collect::<Result<_>>()?;
        projects.sort_by(|a, b| a.slug.cmp(&b.slug));
        Ok(projects)
    }

    pub fn projects_in_org(&self, org_id: &str) -> Result<Vec<Project>> {
        Ok(self
            .projects()?
            .into_iter()
            .filter(|p| p.org_id == org_id)
            .collect())
    }

    /// Delete a project and revoke its keys. Its stored data is kept (use
    /// retention or `lmstore storage` to delete data).
    pub fn delete_project(&self, project_id: &str) -> Result<()> {
        let project = self
            .project(project_id)?
            .ok_or(AuthError::NotFound("project"))?;
        for key in self.keys_for_project(project_id)? {
            self.keys_by_hash.remove(key.key_hash.as_bytes())?;
            self.keys.remove(key.id.as_bytes())?;
        }
        self.quotas.remove(project_id.as_bytes())?;
        self.projects_by_slug.remove(project.slug.as_bytes())?;
        self.projects.remove(project_id.as_bytes())?;
        Ok(())
    }

    /// A user's role in a project: their role in its organization, or
    /// owner for server admins.
    pub fn project_role(&self, user: &User, project: &Project) -> Result<Option<Role>> {
        if user.server_admin {
            return Ok(Some(Role::Owner));
        }
        self.role_in_org(&project.org_id, &user.id)
    }

    /// Every project a user can see, with their role.
    pub fn projects_for_user(&self, user: &User) -> Result<Vec<(Project, Role)>> {
        let mut out = Vec::new();
        for (org, role) in self.orgs_for_user(user)? {
            for project in self.projects_in_org(&org.id)? {
                out.push((project, role));
            }
        }
        out.sort_by(|a, b| a.0.slug.cmp(&b.0.slug));
        Ok(out)
    }

    // ----------------------------------------------------------------- keys

    /// Create a key for a project. Returns the plain key (shown once) and
    /// the stored record.
    pub fn create_key(
        &self,
        project_id: &str,
        kind: KeyKind,
        name: &str,
        created_by: Option<&str>,
    ) -> Result<(String, ApiKey)> {
        if self.project(project_id)?.is_none() {
            return Err(AuthError::NotFound("project"));
        }
        if let KeyKind::Api { role } = kind {
            if role > Role::Member {
                return Err(AuthError::Invalid(
                    "API keys can have the viewer or member role".into(),
                ));
            }
        }
        let plain = secret::random_token(kind.prefix());
        let key = ApiKey {
            id: uuid::Uuid::new_v4().to_string(),
            project_id: project_id.to_string(),
            name: if name.trim().is_empty() {
                "unnamed".into()
            } else {
                name.trim().to_string()
            },
            kind,
            display_prefix: plain.chars().take(kind.prefix().len() + 6).collect(),
            key_hash: secret::sha256(&plain),
            created_by: created_by.map(str::to_string),
            created_at: Utc::now(),
            revoked_at: None,
        };
        self.keys.insert(key.id.as_bytes(), enc(&key)?)?;
        self.keys_by_hash
            .insert(key.key_hash.as_bytes(), key.id.as_bytes())?;
        Ok((plain, key))
    }

    pub fn key(&self, id: &str) -> Result<Option<ApiKey>> {
        Self::get(&self.keys, id)
    }

    pub fn keys_for_project(&self, project_id: &str) -> Result<Vec<ApiKey>> {
        let mut keys: Vec<ApiKey> = self
            .keys
            .iter()
            .values()
            .map(|v| dec::<ApiKey>(&v?))
            .filter(|k| k.as_ref().map_or(true, |k| k.project_id == project_id))
            .collect::<Result<_>>()?;
        keys.sort_by_key(|k| std::cmp::Reverse(k.created_at));
        Ok(keys)
    }

    /// Revoke a key. Revoked keys stay listed.
    pub fn revoke_key(&self, id: &str) -> Result<ApiKey> {
        let mut key = self.key(id)?.ok_or(AuthError::NotFound("key"))?;
        if key.revoked_at.is_none() {
            key.revoked_at = Some(Utc::now());
            self.keys.insert(key.id.as_bytes(), enc(&key)?)?;
            self.keys_by_hash.remove(key.key_hash.as_bytes())?;
        }
        Ok(key)
    }

    /// Resolve a plain key to its active record and project.
    pub fn lookup_key(&self, plain: &str) -> Result<Option<(ApiKey, Project)>> {
        if !plain.starts_with("lms_") {
            return Ok(None);
        }
        let Some(id) = Self::get_id(&self.keys_by_hash, &secret::sha256(plain))? else {
            return Ok(None);
        };
        let Some(key) = self.key(&id)? else {
            return Ok(None);
        };
        if !key.is_active() {
            return Ok(None);
        }
        Ok(self.project(&key.project_id)?.map(|p| (key, p)))
    }

    // ------------------------------------------------------- quota and usage

    pub fn quota(&self, project_id: &str) -> Result<Quota> {
        Ok(Self::get(&self.quotas, project_id)?.unwrap_or_default())
    }

    pub fn set_quota(&self, project_id: &str, quota: &Quota) -> Result<()> {
        if self.project(project_id)?.is_none() {
            return Err(AuthError::NotFound("project"));
        }
        self.quotas.insert(project_id.as_bytes(), enc(quota)?)?;
        Ok(())
    }

    fn usage_key(project_id: &str, day: &str, kind: UsageKind) -> Vec<u8> {
        let mut k = pair_key(project_id, day);
        k.push(0);
        k.extend_from_slice(kind.as_str().as_bytes());
        k
    }

    fn usage_value(&self, project_id: &str, day: &str, kind: UsageKind) -> Result<u64> {
        Ok(self
            .usage
            .get(Self::usage_key(project_id, day, kind))?
            .and_then(|v| <[u8; 8]>::try_from(v.as_ref()).ok())
            .map(u64::from_be_bytes)
            .unwrap_or(0))
    }

    /// Count one use against today's quota. Fails with
    /// [`AuthError::QuotaExceeded`] (without counting) when the limit is
    /// reached.
    pub fn consume(&self, project_id: &str, kind: UsageKind) -> Result<u64> {
        let limit = kind.limit(&self.quota(project_id)?);
        let key = Self::usage_key(project_id, &today(), kind);
        let mut exceeded = None;
        let new = self.usage.update_and_fetch(&key, |old| {
            let current = old
                .and_then(|v| <[u8; 8]>::try_from(v).ok())
                .map(u64::from_be_bytes)
                .unwrap_or(0);
            match limit {
                Some(limit) if current >= limit => {
                    exceeded = Some((current, limit));
                    old.map(|v| v.to_vec())
                }
                _ => Some((current + 1).to_be_bytes().to_vec()),
            }
        })?;
        if let Some((current, limit)) = exceeded {
            return Err(AuthError::QuotaExceeded {
                kind: kind.as_str(),
                limit,
                current,
            });
        }
        Ok(new
            .and_then(|v| <[u8; 8]>::try_from(v.as_ref()).ok())
            .map(u64::from_be_bytes)
            .unwrap_or(0))
    }

    /// Usage of the last `days` days, newest first.
    pub fn usage(&self, project_id: &str, days: u32) -> Result<Vec<DailyUsage>> {
        let now = Utc::now();
        (0..days.max(1))
            .map(|i| {
                let day = (now - Duration::days(i as i64))
                    .format("%Y-%m-%d")
                    .to_string();
                Ok(DailyUsage {
                    queries: self.usage_value(project_id, &day, UsageKind::Queries)?,
                    ingest_requests: self.usage_value(
                        project_id,
                        &day,
                        UsageKind::IngestRequests,
                    )?,
                    day,
                })
            })
            .collect()
    }

    // ------------------------------------------------------------ bootstrap

    /// Make sure a server admin with this email exists, with an
    /// organization and project named `default` it owns. Does nothing to an
    /// existing user (the password is not reset). Returns the user and
    /// whether it was created.
    pub fn ensure_admin(&self, email: &str, password: &str) -> Result<(User, bool)> {
        if let Some(user) = self.user_by_email(email)? {
            return Ok((user, false));
        }
        let user = self.create_user(email, "", password, true)?;
        let org = match self.org_by_slug("default")? {
            Some(org) => org,
            None => self.create_org("default", "Default", None)?,
        };
        self.set_member(&org.id, &user.id, Role::Owner)?;
        if self.project_by_slug("default")?.is_none() {
            self.create_project(&org.id, "default", "Default")?;
        }
        Ok((user, true))
    }
}
