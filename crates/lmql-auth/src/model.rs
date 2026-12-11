//! Records kept by the identity store.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// A person who signs in to the LMStore UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    /// Lowercased email; unique.
    pub email: String,
    pub name: String,
    /// Server administrators see and manage every organization.
    pub server_admin: bool,
    pub created_at: DateTime<Utc>,
    /// Argon2id PHC string. Never serialized to API responses.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(crate) password_hash: String,
}

impl User {
    /// The user without secret fields, for API responses.
    pub fn public(&self) -> User {
        User {
            password_hash: String::new(),
            ..self.clone()
        }
    }
}

/// An organization: a group of users that owns projects.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Org {
    pub id: String,
    /// Unique, URL-safe name.
    pub slug: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
}

/// A project: the unit data is stored and queried in. Its `slug` is the
/// `project` value of stored spans, events and metrics.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub org_id: String,
    /// Unique, URL-safe name; the storage project.
    pub slug: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
}

/// A member's role in an organization (and so in its projects). Ordered:
/// each role can do everything the roles below it can.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Query the organization's projects.
    Viewer,
    /// Also ingest, and create keys for the organization's projects.
    Member,
    /// Also create projects, manage members and revoke keys.
    Admin,
    /// Also manage admins and delete the organization.
    Owner,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Viewer => "viewer",
            Role::Member => "member",
            Role::Admin => "admin",
            Role::Owner => "owner",
        }
    }

    pub fn parse(s: &str) -> Option<Role> {
        match s.trim().to_ascii_lowercase().as_str() {
            "viewer" => Some(Role::Viewer),
            "member" => Some(Role::Member),
            "admin" => Some(Role::Admin),
            "owner" => Some(Role::Owner),
            _ => None,
        }
    }
}

/// What a stored key may do. Every stored key belongs to one project.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", tag = "kind")]
pub enum KeyKind {
    /// OTLP and SDK ingest only (`lms_ingest_…`). Cannot query.
    Ingest,
    /// Programmatic API access (`lms_key_…`) with a role in the project:
    /// `viewer` queries, `member` also ingests.
    Api { role: Role },
}

impl KeyKind {
    pub fn prefix(self) -> &'static str {
        match self {
            KeyKind::Ingest => "lms_ingest_",
            KeyKind::Api { .. } => "lms_key_",
        }
    }

    pub fn can_ingest(self) -> bool {
        match self {
            KeyKind::Ingest => true,
            KeyKind::Api { role } => role >= Role::Member,
        }
    }

    pub fn can_query(self) -> bool {
        matches!(self, KeyKind::Api { .. })
    }
}

/// A stored key. Only its SHA-256 is kept; the plain key is shown once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiKey {
    pub id: String,
    pub project_id: String,
    pub name: String,
    #[serde(flatten)]
    pub kind: KeyKind,
    /// The first characters of the key, to recognise it in lists.
    pub display_prefix: String,
    /// `sha256:<hex>` of the key.
    pub key_hash: String,
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
}

impl ApiKey {
    pub fn is_active(&self) -> bool {
        self.revoked_at.is_none()
    }
}

/// A browser session (the UI's login cookie). Stored by token hash.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub user_id: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

/// Daily limits per project. `None` means unlimited.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quota {
    #[serde(default)]
    pub queries_per_day: Option<u64>,
    #[serde(default)]
    pub ingest_requests_per_day: Option<u64>,
}

/// What a quota counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageKind {
    Queries,
    IngestRequests,
}

impl UsageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            UsageKind::Queries => "queries",
            UsageKind::IngestRequests => "ingest_requests",
        }
    }

    pub fn limit(self, quota: &Quota) -> Option<u64> {
        match self {
            UsageKind::Queries => quota.queries_per_day,
            UsageKind::IngestRequests => quota.ingest_requests_per_day,
        }
    }
}

/// One day's usage of a project.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyUsage {
    pub day: String,
    pub queries: u64,
    pub ingest_requests: u64,
}
