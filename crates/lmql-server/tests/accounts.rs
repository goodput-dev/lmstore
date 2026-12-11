//! End-to-end tests of accounts and tenancy: an administrator bootstrapped
//! from config signs in with a password, creates organizations, projects,
//! users and keys over the accounts API; stored ingest keys write to their
//! project; queries of users and API keys only see their projects; quotas,
//! admin-only endpoints and cross-site protection.

use lmql_core::Config;
use lmql_server::Server;
use reqwest::header::{COOKIE, ORIGIN, SET_COOKIE};
use serde_json::{json, Value};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const ADMIN_EMAIL: &str = "root@example.com";
const ADMIN_PASSWORD: &str = "correct horse battery";

struct Running {
    http: String,
    otlp_http: String,
    stop: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<lmql_core::Result<()>>,
    client: reqwest::Client,
}

fn config(data: &std::path::Path) -> Config {
    let mut config = Config::default();
    config.storage.data_dir = data.to_path_buf();
    config.server.http_address = "127.0.0.1:0".into();
    config.server.otlp_address = "127.0.0.1:0".into();
    config.server.otlp_http_address = "127.0.0.1:0".into();
    config.server.metrics_address = String::new();
    config.storage.segment_flush_interval = Duration::from_millis(100);
    config.maintenance.enabled = false;
    config.auth.enabled = true;
    config.auth.admin_email = Some(ADMIN_EMAIL.into());
    config.auth.admin_password = Some(ADMIN_PASSWORD.into());
    config
}

impl Running {
    async fn start(config: Config) -> Self {
        let bound = Server::new(config).bind().await.unwrap();
        let http = format!("http://{}", bound.http_addr().unwrap());
        let otlp_http = format!("http://{}", bound.otlp_http_addr().unwrap());
        let (stop, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(bound.run(async move {
            let _ = stop_rx.await;
        }));
        Self {
            http,
            otlp_http,
            stop,
            task,
            client: reqwest::Client::new(),
        }
    }

    async fn stop(self) {
        self.stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(30), self.task)
            .await
            .expect("server did not stop")
            .unwrap()
            .unwrap();
    }

    /// Sign in; returns the session cookie (`name=value`).
    async fn login(&self, email: &str, password: &str) -> Result<String, u16> {
        let r = self
            .client
            .post(format!("{}/api/auth/login", self.http))
            .json(&json!({ "email": email, "password": password }))
            .send()
            .await
            .unwrap();
        if !r.status().is_success() {
            return Err(r.status().as_u16());
        }
        let cookie = r.headers()[SET_COOKIE].to_str().unwrap().to_string();
        assert!(cookie.contains("HttpOnly"), "{cookie}");
        assert!(cookie.contains("SameSite=Strict"), "{cookie}");
        Ok(cookie.split(';').next().unwrap().to_string())
    }

    /// Call the API as `auth` (a cookie `lmstore_session=…` or a key).
    async fn call(
        &self,
        method: &str,
        path: &str,
        auth: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let url = format!("{}{}", self.http, path);
        let mut req = match method {
            "GET" => self.client.get(url),
            "POST" => self.client.post(url),
            "PUT" => self.client.put(url),
            "DELETE" => self.client.delete(url),
            _ => unreachable!(),
        };
        if auth.starts_with("lmstore_session=") {
            req = req.header(COOKIE, auth);
        } else if !auth.is_empty() {
            req = req.bearer_auth(auth);
        }
        if let Some(body) = body {
            req = req.json(&body);
        }
        let r = req.send().await.unwrap();
        let status = r.status().as_u16();
        let text = r.text().await.unwrap();
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    async fn query(&self, auth: &str, lmql: &str, project: Option<&str>) -> (u16, Value) {
        let mut body = json!({ "query": lmql });
        if let Some(p) = project {
            body["project"] = json!(p);
        }
        self.call("POST", "/query", auth, Some(body)).await
    }

    /// Send one span over OTLP/HTTP JSON.
    async fn ingest_span(&self, key: &str, name: &str, trace_byte: u8) -> u16 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let body = json!({
            "resourceSpans": [{
                "resource": { "attributes": [
                    { "key": "service.name", "value": { "stringValue": "accounts-test" } }
                ]},
                "scopeSpans": [{ "spans": [{
                    "traceId": format!("{:02x}", trace_byte).repeat(16),
                    "spanId": format!("{:02x}", trace_byte).repeat(8),
                    "name": name,
                    "kind": 2,
                    "startTimeUnixNano": (now - 5_000_000).to_string(),
                    "endTimeUnixNano": now.to_string(),
                }]}]
            }]
        });
        self.client
            .post(format!("{}/v1/traces", self.otlp_http))
            .bearer_auth(key)
            .header("x-lmql-project", "somewhere-else")
            .json(&body)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    }

    /// Span names visible to `auth`, polling until `expected` appear.
    async fn names_until(&self, auth: &str, project: Option<&str>, expected: usize) -> Vec<String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let (status, body) = self
                .query(auth, "from spans() | select span.name", project)
                .await;
            assert_eq!(status, 200, "{body}");
            let mut names: Vec<String> = body["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["span.name"].as_str().unwrap_or_default().to_string())
                .collect();
            names.sort();
            if names.len() >= expected || tokio::time::Instant::now() > deadline {
                return names;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

#[tokio::test]
async fn accounts_projects_keys_and_scoped_queries() {
    let dir = tempfile::tempdir().unwrap();
    let server = Running::start(config(dir.path())).await;

    // Login
    assert_eq!(server.login(ADMIN_EMAIL, "wrong password").await, Err(401));
    assert_eq!(
        server.login("nobody@example.com", ADMIN_PASSWORD).await,
        Err(401)
    );
    let admin = server.login(ADMIN_EMAIL, ADMIN_PASSWORD).await.unwrap();
    let (status, me) = server.call("GET", "/api/auth/me", &admin, None).await;
    assert_eq!(status, 200, "{me}");
    assert_eq!(me["user"]["email"], ADMIN_EMAIL);
    assert_eq!(me["admin"], true);
    assert!(me["user"].get("password_hash").is_none());
    // Without credentials
    assert_eq!(server.call("GET", "/api/auth/me", "", None).await.0, 401);
    assert_eq!(server.query("", "from spans()", None).await.0, 401);
    let (status, cfg) = server.call("GET", "/api/auth/config", "", None).await;
    assert_eq!(status, 200);
    assert_eq!(cfg["signup"], false);

    // Orgs, projects and a second user
    let (s, _) = server
        .call(
            "POST",
            "/api/orgs",
            &admin,
            Some(json!({ "slug": "acme", "name": "Acme" })),
        )
        .await;
    assert_eq!(s, 201);
    for project in ["alpha", "beta"] {
        let (s, b) = server
            .call(
                "POST",
                "/api/orgs/acme/projects",
                &admin,
                Some(json!({ "slug": project })),
            )
            .await;
        assert_eq!(s, 201, "{b}");
    }
    server
        .call(
            "POST",
            "/api/orgs",
            &admin,
            Some(json!({ "slug": "other" })),
        )
        .await;
    server
        .call(
            "POST",
            "/api/orgs/other/projects",
            &admin,
            Some(json!({ "slug": "gamma" })),
        )
        .await;
    let (s, b) = server
        .call(
            "POST",
            "/api/users",
            &admin,
            Some(json!({ "email": "bob@example.com", "password": "bobs password", "org": "acme", "role": "viewer" })),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    let (s, _) = server
        .call(
            "POST",
            "/api/orgs/acme/projects",
            &admin,
            Some(json!({ "slug": "alpha" })),
        )
        .await;
    assert_eq!(s, 409);

    // Ingest keys, one per project
    let mut ingest = std::collections::HashMap::new();
    for project in ["alpha", "beta", "gamma"] {
        let (s, b) = server
            .call(
                "POST",
                &format!("/api/projects/{project}/keys"),
                &admin,
                Some(json!({ "name": "test", "kind": "ingest" })),
            )
            .await;
        assert_eq!(s, 201, "{b}");
        let key = b["key"].as_str().unwrap().to_string();
        assert!(key.starts_with("lms_ingest_"));
        assert!(b["key_hash"].as_str().unwrap().starts_with("sha256:"));
        ingest.insert(project, key);
    }
    let (_, keys) = server
        .call("GET", "/api/projects/alpha/keys", &admin, None)
        .await;
    assert_eq!(keys.as_array().unwrap().len(), 1);
    assert!(keys[0].get("key").is_none(), "plain keys are never listed");

    assert_eq!(server.ingest_span(&ingest["alpha"], "a-span", 1).await, 200);
    assert_eq!(server.ingest_span(&ingest["beta"], "b-span", 2).await, 200);
    assert_eq!(server.ingest_span(&ingest["gamma"], "g-span", 3).await, 200);
    assert_eq!(server.ingest_span("lms_ingest_bogus", "x", 4).await, 401);

    // An admin sees everything; the ingest key pinned each span's project
    let names = server.names_until(&admin, None, 3).await;
    assert_eq!(names, ["a-span", "b-span", "g-span"]);
    let (_, body) = server
        .query(
            &admin,
            "from spans() | select span.name, span.project",
            Some("gamma"),
        )
        .await;
    assert_eq!(
        body["rows"],
        json!([{ "span.name": "g-span", "span.project": "gamma" }])
    );

    // Bob (viewer in acme) reads alpha and beta, never gamma
    let bob = server
        .login("bob@example.com", "bobs password")
        .await
        .unwrap();
    assert_eq!(server.names_until(&bob, Some("alpha"), 1).await, ["a-span"]);
    assert_eq!(server.names_until(&bob, Some("beta"), 1).await, ["b-span"]);
    let (s, b) = server.query(&bob, "from spans()", Some("gamma")).await;
    assert_eq!(s, 403, "{b}");
    let (s, b) = server
        .query(&bob, "from spans(project = \"gamma\")", Some("alpha"))
        .await;
    assert_eq!(s, 403, "{b}");
    // Two projects and none picked: must name one
    let (s, b) = server.query(&bob, "from spans()", None).await;
    assert_eq!(s, 403, "{b}");
    assert!(
        b["error"].as_str().unwrap().contains("name a project"),
        "{b}"
    );
    // A source naming an allowed project works without picking one
    let (s, b) = server
        .query(
            &bob,
            "from spans(project = \"beta\") | select span.name",
            None,
        )
        .await;
    assert_eq!(
        (s, b["rows"].clone()),
        (200, json!([{ "span.name": "b-span" }]))
    );
    // Files are not readable by scoped callers
    let (s, _) = server
        .query(&bob, "from csv(\"/etc/passwd\")", Some("alpha"))
        .await;
    assert!(s == 403 || s == 400, "{s}");
    // Viewers cannot list keys or create projects; other orgs are invisible
    assert_eq!(
        server
            .call("GET", "/api/projects/alpha/keys", &bob, None)
            .await
            .0,
        403
    );
    assert_eq!(
        server
            .call(
                "POST",
                "/api/orgs/acme/projects",
                &bob,
                Some(json!({ "slug": "nope" }))
            )
            .await
            .0,
        403
    );
    assert_eq!(
        server
            .call("GET", "/api/orgs/other/members", &bob, None)
            .await
            .0,
        404
    );
    let (_, me) = server.call("GET", "/api/auth/me", &bob, None).await;
    let slugs: Vec<&str> = me["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["slug"].as_str().unwrap())
        .collect();
    assert_eq!(slugs, ["alpha", "beta"]);
    // Admin endpoints are for admins
    assert_eq!(server.call("GET", "/admin/status", &bob, None).await.0, 403);
    assert_eq!(
        server.call("GET", "/admin/status", &admin, None).await.0,
        200
    );

    // Project API keys: scoped to their project, viewer keys cannot ingest
    let (s, b) = server
        .call(
            "POST",
            "/api/projects/alpha/keys",
            &admin,
            Some(json!({ "name": "ci", "kind": "api", "role": "viewer" })),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    let api_key = b["key"].as_str().unwrap().to_string();
    assert!(api_key.starts_with("lms_key_"));
    assert_eq!(server.names_until(&api_key, None, 1).await, ["a-span"]);
    assert_eq!(
        server.query(&api_key, "from spans()", Some("beta")).await.0,
        403
    );
    assert_eq!(server.ingest_span(&api_key, "nope", 5).await, 403);
    assert_eq!(server.call("GET", "/api/orgs", &api_key, None).await.0, 403);
    // Ingest keys cannot query
    assert_eq!(
        server.query(&ingest["alpha"], "from spans()", None).await.0,
        403
    );

    // Revoked keys stop working
    let key_id = keys[0]["id"].as_str().unwrap();
    let (s, b) = server
        .call(
            "DELETE",
            &format!("/api/projects/alpha/keys/{key_id}"),
            &admin,
            None,
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert!(b["revoked_at"].is_string());
    assert_eq!(server.ingest_span(&ingest["alpha"], "late", 6).await, 401);

    // Quotas (set by admins) are enforced per project and day
    let (s, _) = server
        .call(
            "PUT",
            "/api/projects/beta/quota",
            &bob,
            Some(json!({ "queries_per_day": 1 })),
        )
        .await;
    assert_eq!(s, 403);
    let (_, usage) = server
        .call("GET", "/api/projects/beta/usage", &bob, None)
        .await;
    let used = usage["days"][0]["queries"].as_u64().unwrap();
    assert!(used > 0);
    let (s, _) = server
        .call(
            "PUT",
            "/api/projects/beta/quota",
            &admin,
            Some(json!({ "queries_per_day": used + 2, "ingest_requests_per_day": 1 })),
        )
        .await;
    assert_eq!(s, 200);
    let mut statuses = Vec::new();
    for _ in 0..3 {
        statuses.push(
            server
                .query(&bob, "from spans() | limit 1", Some("beta"))
                .await
                .0,
        );
    }
    assert_eq!(statuses, [200, 200, 429]);
    assert_eq!(server.ingest_span(&ingest["beta"], "over", 7).await, 429);
    let (_, usage) = server
        .call("GET", "/api/projects/beta/usage?days=2", &bob, None)
        .await;
    assert_eq!(usage["days"][0]["queries"], used + 2);
    assert_eq!(usage["days"].as_array().unwrap().len(), 2);

    // Cookie-authenticated writes from another site are refused
    let r = server
        .client
        .post(format!("{}/api/orgs", server.http))
        .header(COOKIE, &admin)
        .header(ORIGIN, "https://evil.example")
        .json(&json!({ "slug": "evil" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 403);

    // Login with Goodput is a documented stub
    assert_eq!(
        server
            .call("POST", "/api/auth/device/start", "", None)
            .await
            .0,
        501
    );

    // Password change signs out; logout ends the session
    let (s, _) = server
        .call(
            "POST",
            "/api/auth/password",
            &bob,
            Some(
                json!({ "current_password": "bobs password", "new_password": "bobs new password" }),
            ),
        )
        .await;
    assert_eq!(s, 204);
    assert_eq!(server.call("GET", "/api/auth/me", &bob, None).await.0, 401);
    assert_eq!(
        server
            .call("POST", "/api/auth/logout", &admin, None)
            .await
            .0,
        204
    );
    assert_eq!(
        server.call("GET", "/api/auth/me", &admin, None).await.0,
        401
    );

    server.stop().await;

    // Accounts survive a restart
    let server = Running::start(config(dir.path())).await;
    assert!(server
        .login("bob@example.com", "bobs new password")
        .await
        .is_ok());
    server.stop().await;
}

#[tokio::test]
async fn first_user_signs_up_then_signup_closes() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.auth.admin_email = None;
    cfg.auth.admin_password = None;
    let server = Running::start(cfg).await;
    let (_, c) = server.call("GET", "/api/auth/config", "", None).await;
    assert_eq!(c["signup"], true);
    let (s, b) = server
        .call(
            "POST",
            "/api/auth/signup",
            "",
            Some(json!({ "email": "first@example.com", "password": "first password" })),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["user"]["server_admin"], true);
    let (s, _) = server
        .call(
            "POST",
            "/api/auth/signup",
            "",
            Some(json!({ "email": "second@example.com", "password": "second password" })),
        )
        .await;
    assert_eq!(s, 403);
    server.stop().await;
}

#[tokio::test]
async fn open_signup_gives_each_user_an_org() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.auth.allow_signup = true;
    let server = Running::start(cfg).await;
    let (s, _) = server
        .call(
            "POST",
            "/api/auth/signup",
            "",
            Some(json!({ "email": "carol@example.com", "password": "carols password" })),
        )
        .await;
    assert_eq!(s, 200);
    let carol = server
        .login("carol@example.com", "carols password")
        .await
        .unwrap();
    let (_, me) = server.call("GET", "/api/auth/me", &carol, None).await;
    assert_eq!(me["admin"], false);
    assert_eq!(me["orgs"][0]["slug"], "carol");
    assert_eq!(me["orgs"][0]["role"], "owner");
    assert_eq!(me["projects"][0]["slug"], "carol");
    // Carol cannot see the default project of the administrator
    assert_eq!(
        server
            .query(&carol, "from spans()", Some("default"))
            .await
            .0,
        403
    );
    assert_eq!(server.query(&carol, "from spans()", None).await.0, 200);
    server.stop().await;
}

#[tokio::test]
async fn no_auth_mode_is_open() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.auth.enabled = false;
    let server = Running::start(cfg).await;
    let (s, me) = server.call("GET", "/api/auth/me", "", None).await;
    assert_eq!(s, 200);
    assert_eq!(me["principal"], "open");
    assert_eq!(server.query("", "from spans()", None).await.0, 200);
    server.stop().await;
}
