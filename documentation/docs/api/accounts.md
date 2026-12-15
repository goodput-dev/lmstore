# Accounts, projects and keys

LMStore keeps an identity store next to its data (`<data_dir>/auth`). It holds:

- **users**, who sign in to the LMStore UI with an email and password;
- **organizations** and their members;
- **projects**, which belong to an organization;
- **keys**, which belong to a project.

Each project's name (its *slug*) is the `project` value of the spans, events and metrics stored for it. Queries only ever read the projects the caller can access.

Passwords are hashed with Argon2id. Keys and session tokens are random (about 238 bits), and only their SHA-256 is stored. A plain key is shown once, when it is created.

## Roles

A user's role in an organization applies to all its projects. Each role includes everything the roles above it in this table can do.

| Role | Can |
|---|---|
| `viewer` | query the organization's projects, see usage and quotas |
| `member` | create keys for the organization's projects, revoke keys they created |
| `admin` | create and delete projects, add and remove members, revoke any key |
| `owner` | manage admins and owners |

**Server administrators** can do everything in every organization, set quotas, create users and call `/admin/*`. They are created by bootstrap (below) or by another administrator. Keys in `auth.api_keys` (`--api-key`) also act as server administrators.

## Keys

| Key | Prefix | Ingest | Query |
|---|---|---|---|
| Ingest key | `lms_ingest_` | into its project only | no (403) |
| API key, `viewer` | `lms_key_` | no (403) | its project only |
| API key, `member` | `lms_key_` | into its project only | its project only |
| Config ingest key (`--ingest-key P=K`) | any | into project P | no |
| Config API key (`--api-key K`) | any | any project (`x-lmql-project`) | every project |

Send a key as `Authorization: Bearer <key>`, `X-API-Key: <key>`, or, for OTLP, `x-lmstore-key: <key>`. Data sent with a project key always lands in that key's project. Neither `x-lmql-project` nor resource attributes can override it.

## Sign-in

The UI signs in with `POST /api/auth/login`. On success the response sets a session cookie, `lmstore_session`. The cookie is `HttpOnly` and `SameSite=Strict`, and it is `Secure` when TLS is on. It lasts `auth.session_ttl_hours` (7 days by default).

LMStore refuses cookie-authenticated writes whose `Origin` is another site. Changing your password signs out all of your sessions.

### Creating the first administrator

There are two ways:

- **Bootstrap from config:** pass `--admin-email` and set `LMQL_AUTH_ADMIN_PASSWORD`. Equivalently, set `auth.admin_email` and `auth.admin_password`, or `LMQL_AUTH_ADMIN_EMAIL` and `LMQL_AUTH_ADMIN_PASSWORD`.
  - If that user does not exist, LMStore creates it, together with an organization and a project, both named `default`.
  - If the user already exists, LMStore leaves it unchanged; the password is not reset.

  ```bash
  LMQL_AUTH_ADMIN_PASSWORD='choose-a-long-one' \
    lmstore server --admin-email you@example.com
  ```
- **First sign-up:** on a server with no users, the first `POST /api/auth/signup` creates a server administrator. Prefer the bootstrap on servers that are reachable before you sign up.

Further users are created by an administrator (`POST /api/users`), or by sign-up when `auth.allow_signup` (`--allow-signup`) is on. Each user who signs up gets an organization and a project named after them.

### Login with Goodput

*Planned.* Signing in with a Goodput account will use the OAuth device authorization flow (RFC 8628), so it also works on headless servers and from the CLI. The interface is in place:

- In code: `lmql_auth::device::DeviceAuthProvider`.
- Over HTTP: `POST /api/auth/device/start` and `POST /api/auth/device/poll`.

For now, both endpoints answer `501 Not Implemented`.

## Querying a project

A query reads the caller's projects:

- **API key:** the key's project. Naming another project returns 403.
- **User:** every project in the user's organizations. Pick one of three ways:
  - `"project": "alpha"` in the `/query` body;
  - the `x-lmql-project: alpha` header;
  - naming it in the source, as in `from spans(project = "alpha")`.

  If the user can read more than one project and the query names none, it is refused with a message listing their projects.
- **Admin key or server admin:** every project. A picked project becomes the default for the query.

Scoped callers cannot read files (`from csv(...)`, `parquet(...)`, `vortex(...)`) or registered tables. Unscoped callers can read files only inside the directories listed in `query.file_source_roots` (none by default; see [Configuration](../reference/configuration.md#query)).

```bash
curl -X POST http://localhost:8080/query \
  -H "Authorization: Bearer lms_key_..." -H "Content-Type: application/json" \
  -d '{"query": "from spans() | limit 10"}'
```

## Quotas

A server administrator can set daily limits per project with `PUT /api/projects/{project}/quota`:

```json
{ "queries_per_day": 10000, "ingest_requests_per_day": 1000000 }
```

When a limit is reached:

- queries get `429 QUOTA_EXCEEDED`;
- OTLP/HTTP exports get `429`;
- OTLP gRPC exports get `RESOURCE_EXHAUSTED`.

The limits apply to stored keys and signed-in users. Keys from the config are not counted. `GET /api/projects/{project}/usage?days=30` returns the daily counts.

## Endpoints

| Method | Path | Who |
|---|---|---|
| GET | `/api/auth/config` | anyone: whether auth is on, whether sign-up is open |
| POST | `/api/auth/login` `{email, password}` | anyone |
| POST | `/api/auth/logout` | anyone |
| POST | `/api/auth/signup` `{email, password, name?}` | the first user, or anyone with `allow_signup` |
| POST | `/api/auth/device/start`, `/api/auth/device/poll` | 501 for now |
| GET | `/api/auth/me` | signed in: user, organizations, projects and roles |
| POST | `/api/auth/password` `{current_password, new_password}` | users |
| GET, POST | `/api/users` `{email, password, name?, server_admin?, org?, role?}` | server admins |
| GET, POST | `/api/orgs` `{slug, name?}` | users (the creator becomes owner) |
| GET, PUT | `/api/orgs/{org}/members` `{email, role}` | viewers (PUT: admins) |
| DELETE | `/api/orgs/{org}/members/{user_id}` | admins |
| GET, POST | `/api/orgs/{org}/projects` `{slug, name?}` | viewers (POST: admins) |
| DELETE | `/api/projects/{project}` | admins (stored data is kept) |
| GET, POST | `/api/projects/{project}/keys` `{name, kind: ingest\|api, role?}` | members |
| DELETE | `/api/projects/{project}/keys/{id}` | admins, or the key's creator |
| GET, PUT | `/api/projects/{project}/quota` | viewers (PUT: server admins) |
| GET | `/api/projects/{project}/usage?days=N` | viewers |

Project API keys cannot call the accounts endpoints.

## Configuration

| Setting | Env | Default |
|---|---|---|
| `auth.accounts` | `LMQL_AUTH_ACCOUNTS` | `true` (off: only config keys authenticate) |
| `auth.admin_email` | `LMQL_AUTH_ADMIN_EMAIL` | none |
| `auth.admin_password` | `LMQL_AUTH_ADMIN_PASSWORD` | none |
| `auth.allow_signup` | `LMQL_AUTH_ALLOW_SIGNUP` | `false` |
| `auth.session_ttl_hours` | `LMQL_AUTH_SESSION_TTL_HOURS` | `168` |

The identity store is local to each server. In distributed deployments, run accounts on the query nodes and use config ingest keys on ingest-only nodes. A shared identity store is planned.
