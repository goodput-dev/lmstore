# LMStore Configuration Reference

Complete reference for the `lmstore server` configuration.

**Note:** Environment variables use the `LMQL_` prefix, and the default data
paths (`~/.lmql/data`, `/var/lib/lmql/data` in the container image) keep their
pre-rename names, for backward compatibility.

## Configuration Methods

In increasing priority:

1. **Defaults** (below)
2. **Configuration file** — `lmstore server --config <file>` (or `LMQL_CONFIG`).
   TOML, or JSON when the file ends in `.json`. Every section and key is
   optional. See [`config/example.toml`](https://github.com/goodput-dev/lmstore/blob/main/config/example.toml).
3. **Environment variables** — `LMQL_<SECTION>_<KEY>` for `[section] key`
   (e.g. `LMQL_SERVER_HTTP_ADDRESS`). Lists are comma separated; durations
   take `ms`, `s`, `m`, `h` or `d`.
4. **Command-line flags** — see [lmstore server](#lmstore-server).

## Settings

### `[server]`

| Key | Environment variable | Default |
|-----|----------------------|---------|
| `http_address` | `LMQL_SERVER_HTTP_ADDRESS` | `0.0.0.0:8080` |
| `otlp_address` (OTLP gRPC) | `LMQL_SERVER_OTLP_ADDRESS` | `0.0.0.0:4317` |
| `otlp_http_address` (OTLP/HTTP; `""` disables) | `LMQL_SERVER_OTLP_HTTP_ADDRESS` | `0.0.0.0:4318` |
| `metrics_address` (`""` disables; `/metrics` is also on the HTTP API) | `LMQL_SERVER_METRICS_ADDRESS` | `0.0.0.0:9090` |

Both OTLP receivers accept traces, logs and metrics (see
[OTLP Ingestion](../api/otlp-ingest.md)).

### `[storage]`

| Key | Environment variable | Default |
|-----|----------------------|---------|
| `data_dir` | `LMQL_STORAGE_DATA_DIR` | `./data` in the file format, `~/.lmql/data` for `lmstore server` without a config file |
| `segment_flush_interval` | `LMQL_STORAGE_SEGMENT_FLUSH_INTERVAL` | `10s` |
| `max_segment_size_bytes` | `LMQL_STORAGE_MAX_SEGMENT_SIZE_BYTES` | `67108864` |
| `hot_retention` | `LMQL_STORAGE_HOT_RETENTION` | `12h` |
| `warm_retention` | `LMQL_STORAGE_WARM_RETENTION` | `7d` |
| `[storage.backend] type` | `LMQL_STORAGE_BACKEND` (`local`, `s3`, `memory`) | `LocalFs` |
| `[storage.backend] bucket` | `LMQL_STORAGE_S3_BUCKET` / `LMQL_S3_BUCKET` | - |
| `[storage.backend] region` | `LMQL_STORAGE_S3_REGION` / `LMQL_S3_REGION` | `us-east-1` |
| `[storage.backend] endpoint` | `LMQL_STORAGE_S3_ENDPOINT` / `LMQL_S3_ENDPOINT` | - |
| `[storage.backend] access_key_id` | `LMQL_STORAGE_S3_ACCESS_KEY_ID` / `LMQL_S3_ACCESS_KEY` / `AWS_ACCESS_KEY_ID` | - |
| `[storage.backend] secret_access_key` | `LMQL_STORAGE_S3_SECRET_ACCESS_KEY` / `LMQL_S3_SECRET_KEY` / `AWS_SECRET_ACCESS_KEY` | - |

With the local backend, segments are stored under `data_dir`. With S3,
segments go to the bucket while the WAL (`data_dir/wal`) and indexes
(`data_dir/indexes`) stay local. An `http://` endpoint allows plain HTTP.

### `[ingest]`

| Key | Environment variable | Default |
|-----|----------------------|---------|
| `max_batch_size` | `LMQL_INGEST_MAX_BATCH_SIZE` | `10000` |
| `channel_buffer_size` | `LMQL_INGEST_CHANNEL_BUFFER_SIZE` | `100000` |
| `wal_sync_mode` (`Always`, `Periodic`, `Never`) | `LMQL_INGEST_WAL_SYNC_MODE` | `Periodic` |
| `max_wal_size_bytes` | `LMQL_INGEST_MAX_WAL_SIZE_BYTES` | `268435456` |
| `profiles` (normalise agent and LLM-library telemetry with [harness profiles](../guides/harness-profiles.md)) | `LMQL_INGEST_PROFILES` | `true` |
| `profiles_dir` (extra or replacement profile files, `*.toml`) | `LMQL_INGEST_PROFILES_DIR` | - |
| `dedupe_window` (recent event ids remembered to drop repeated deliveries; `0` = off) | `LMQL_INGEST_DEDUPE_WINDOW` | `200000` |

### `[auth]`

| Key | Environment variable | Default |
|-----|----------------------|---------|
| `enabled` | `LMQL_AUTH_ENABLED` | `true` |
| `api_keys` (plain or `sha256:<hex>`) | `LMQL_AUTH_API_KEYS` | - |
| `ingest_keys` (project-scoped OTLP keys) | `LMQL_AUTH_INGEST_KEYS` | - |
| `public_paths` | `LMQL_AUTH_PUBLIC_PATHS` | `/health,/metrics` |
| `accounts` (users, orgs, projects, stored keys) | `LMQL_AUTH_ACCOUNTS` | `true` |
| `admin_email` | `LMQL_AUTH_ADMIN_EMAIL` | - |
| `admin_password` | `LMQL_AUTH_ADMIN_PASSWORD` | - |
| `allow_signup` | `LMQL_AUTH_ALLOW_SIGNUP` | `false` |
| `session_ttl_hours` | `LMQL_AUTH_SESSION_TTL_HOURS` | `168` |

Authentication applies to the HTTP API and to both OTLP receivers.

- **Ingest keys:** an `ingest_keys` entry is `{ project = "p", key = "..." }`,
  `{ project = "p", key_sha256 = "<hex>" }` or the string `"p=key"` /
  `"p=sha256:<hex>"`. In the environment variable, separate entries with
  commas. An ingest key can only write to its project and cannot query.
- **API keys:** `api_keys` work for queries and as admin ingest keys, which
  may write to any project.

- **Accounts:** users sign in with email and password. Organizations, projects and
  stored keys (`lms_ingest_…`, `lms_key_…`) are managed in the UI or the accounts
  API, and queries only read the caller's projects. See
  [Accounts and Keys](../api/accounts.md).

See [OTLP Ingestion](../api/otlp-ingest.md#authentication).

### `[tls]`

| Key | Environment variable | Default |
|-----|----------------------|---------|
| `enabled` (HTTP and gRPC) | `LMQL_TLS_ENABLED` | `false` |
| `cert_path` | `LMQL_TLS_CERT_PATH` | `/etc/lmql/certs/server.crt` |
| `key_path` | `LMQL_TLS_KEY_PATH` | `/etc/lmql/certs/server.key` |
| `ca_cert_path` | `LMQL_TLS_CA_CERT_PATH` | - |
| `require_client_cert` | `LMQL_TLS_REQUIRE_CLIENT_CERT` | `false` |

### `[distributed]`

| Key | Environment variable | Default |
|-----|----------------------|---------|
| `enabled` (requires S3 + Redis) | `LMQL_DISTRIBUTED_ENABLED` | `false` |
| `redis_url` | `LMQL_DISTRIBUTED_REDIS_URL` | `redis://127.0.0.1:6379` |
| `node_mode` (`full`, `ingest_only`, `query_only`) | `LMQL_DISTRIBUTED_NODE_MODE` | `full` |
| `node_id` | `LMQL_DISTRIBUTED_NODE_ID` | random UUID |
| `wal_flush_interval` | `LMQL_DISTRIBUTED_WAL_FLUSH_INTERVAL` | `100ms` |
| `hot_window` | `LMQL_DISTRIBUTED_HOT_WINDOW` | `30s` |
| `wal_prefix` | `LMQL_DISTRIBUTED_WAL_PREFIX` | `hot-wal` |
| `compaction_enabled` | `LMQL_DISTRIBUTED_COMPACTION_ENABLED` | `true` |
| `compaction_interval` | `LMQL_DISTRIBUTED_COMPACTION_INTERVAL` | `10s` |

#### Node Modes

| Mode | OTLP Receiver | HTTP API | Use Case |
|------|---------------|----------|----------|
| `full` | Yes | Yes | Single-node or small deployments |
| `ingest_only` | Yes | No | Dedicated ingest nodes behind OTLP load balancer |
| `query_only` | No | Yes | Dedicated query nodes for read scaling |

### `[compaction]`, `[index]`, `[maintenance]`

See the comments in `config/example.toml` and
[segment format v2](https://github.com/goodput-dev/lmstore/blob/main/docs/segment-format-v2.md)
for `[maintenance]`. Each key has an `LMQL_<SECTION>_<KEY>` variable, e.g.
`LMQL_MAINTENANCE_ENABLED=false`.

### `[query]`

| Key | Default | Description |
|-----|---------|-------------|
| `file_source_roots` | `[]` | Directories whose files SQL queries may read with `csv(...)`, `parquet(...)` and `vortex(...)` |

File sources are disabled in the server unless `file_source_roots` lists at
least one directory (`--file-source-root DIR`, repeatable, or
`LMQL_QUERY_FILE_SOURCE_ROOTS=/a,/b`). A requested path is resolved (`..` and
symlinks) and must name a file inside one of the directories; a relative path
is taken relative to the first one, and URLs are refused. Keys scoped to
projects can never read files. `lmstore query`, which reads a local data
directory without a server, is not restricted.

## Command-Line Reference

### lmstore server

```text
lmstore server [OPTIONS]

  -c, --config <CONFIG>          Config file [env: LMQL_CONFIG]
  -d, --data-dir <DATA_DIR>      Data directory
      --http-address <ADDR>      HTTP API listen address
      --otlp-address <ADDR>      OTLP gRPC listen address
      --otlp-http-address <ADDR> OTLP/HTTP listen address ("" disables)
      --metrics-address <ADDR>   Prometheus metrics listen address ("" disables)
      --api-key <KEY>            Accepted API key (repeatable)
      --ingest-key <PROJECT=KEY> Accepted OTLP ingest key for PROJECT (repeatable)
      --no-auth                  Disable authentication (HTTP API and OTLP)
      --file-source-root <DIR>   Directory file sources may read (repeatable)
```

The server stops gracefully on SIGINT or SIGTERM: it stops accepting
requests, ingests the spans already received, writes pending spans to a
segment and flushes the indexes. Logging follows `RUST_LOG` (default `info`).

### lmstore query

Runs a query against a local data directory (not through the server):

```text
lmstore query [OPTIONS] <QUERY>

  -d, --data-dir <DATA_DIR>   Data directory [default: ~/.lmql/data]
      --explain               Show the plan without executing
      --profile               Execute with detailed timing
      --estimate              Estimate cost without executing
  -f, --format <FORMAT>       table, json or csv [default: table]
      --max-rows <MAX_ROWS>   [default: 100]
```

To query a running server, use the [REST API](../api/rest-api.md).

### lmstore admin

`lmstore admin <status|list-workers|stats|...> --server http://localhost:8080`
calls the server's admin API. Run `lmstore admin --help` for the list.

## Sample Configurations

### Development

```bash
RUST_LOG=debug lmstore server --data-dir ./data --no-auth
```

### Production (AWS)

```bash
export LMQL_AUTH_API_KEYS=sha256:<hex>          # ./scripts/generate-api-key.sh --hash
export LMQL_STORAGE_BACKEND=s3
export LMQL_STORAGE_S3_BUCKET=mycompany-lmql-traces
export LMQL_STORAGE_S3_REGION=us-west-2
# Credentials from AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY
export LMQL_STORAGE_MAX_SEGMENT_SIZE_BYTES=134217728  # 128MB segments
lmstore server --data-dir /var/lib/lmql/data
```

### Docker Compose

```yaml
services:
  lmstore:
    build: .
    ports:
      - "8080:8080"
      - "4317:4317"
      - "4318:4318"
      - "9090:9090"
    environment:
      LMQL_AUTH_API_KEYS: dev-secret
      LMQL_STORAGE_BACKEND: s3
      LMQL_S3_ENDPOINT: http://minio:9000
      LMQL_S3_BUCKET: lmql
      LMQL_S3_ACCESS_KEY: minioadmin
      LMQL_S3_SECRET_KEY: minioadmin
    depends_on:
      minio:
        condition: service_healthy

  minio:
    image: bitnamilegacy/minio:2025.7.23-debian-12-r5
    ports:
      - "9000:9000"
      - "9001:9001"
    environment:
      MINIO_ROOT_USER: minioadmin
      MINIO_ROOT_PASSWORD: minioadmin
      MINIO_DEFAULT_BUCKETS: lmql
    healthcheck:
      test: ["CMD", "curl", "-f", "http://localhost:9000/minio/health/live"]
      interval: 5s
      retries: 10
```

The repository's `docker-compose.yml` runs the full stack (LMStore, Redis,
MinIO, Prometheus, Grafana).

## Security Configuration

### TLS

```bash
export LMQL_TLS_ENABLED=true
export LMQL_TLS_CERT_PATH=/path/to/cert.pem
export LMQL_TLS_KEY_PATH=/path/to/key.pem
lmstore server
```

### Authentication

```bash
export LMQL_AUTH_API_KEYS=key1,key2,key3
lmstore server
```

Clients send a key with each request:

```bash
curl -X POST http://localhost:8080/query \
  -H "Authorization: Bearer key1" \
  -H "Content-Type: application/json" \
  -d '{"query": "from spans() | limit 10"}'
```

## Next Steps

- [Quickstart](../getting-started/quickstart.md) - Get started with LMQL
- [Performance](performance.md) - Performance tuning guide
- [REST API](../api/rest-api.md) - API reference
