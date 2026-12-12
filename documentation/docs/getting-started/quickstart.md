# Quickstart

Get LMStore running and execute your first query in 5 minutes.

## 1. Start LMStore

Build the `lmstore` binary ([Installation](installation.md)) and start the
server with an API key for the HTTP API:

```bash
lmstore server --api-key dev-secret
```

LMStore starts with:

- **HTTP API** on port 8080 (`/query`, `/query/explain`, `/health`, `/status`, `/metrics`, `/admin/...`)
- **OTLP gRPC** on port 4317 and **OTLP/HTTP** on port 4318 (`/v1/traces`,
  `/v1/logs`, `/v1/metrics`)
- **Prometheus metrics** on port 9090 (`/metrics`, also served on port 8080)

Data goes to `~/.lmql/data` (the directory `lmstore query` reads); change it
with `--data-dir`. `lmstore server --help` lists all flags, and
[Configuration](configuration.md) covers config files and `LMQL_*`
environment variables. Ctrl+C (SIGINT) or SIGTERM stops the server after
flushing pending spans.

!!! note "Ingest keys"
    OTLP exports need a key like queries do: send it as
    `Authorization: Bearer <key>`. An API key (here `dev-secret`) can ingest
    into any project. A project-scoped ingest key
    (`--ingest-key my-project=<key>`) can ingest only into its own project.
    See [OTLP Ingestion](../api/otlp-ingest.md#authentication).

Check that it is up:

```bash
curl http://localhost:8080/health
# {"status":"ok"}
```

Or run it with Docker:

```bash
docker build -t lmstore .
docker run --rm -p 8080:8080 -p 4317:4317 -p 4318:4318 -p 9090:9090 \
  -e LMQL_AUTH_API_KEYS=dev-secret \
  -v lmstore-data:/var/lib/lmql/data \
  lmstore
```

## 2. Ingest Traces

Send traces over OTLP (gRPC or HTTP) from any OpenTelemetry SDK or
collector. A collector exporting to LMStore:

```yaml
# otel-collector-config.yaml
exporters:
  otlp:
    endpoint: "localhost:4317"
    headers:
      authorization: "Bearer dev-secret"
    tls:
      insecure: true

service:
  pipelines:
    traces:
      exporters: [otlp]
```

To try it without an application, send a test trace with `telemetrygen`
(Linux; on macOS or Windows drop `--network host` and use
`host.docker.internal:4317`):

```bash
docker run --rm --network host \
  ghcr.io/open-telemetry/opentelemetry-collector-contrib/telemetrygen:latest \
  traces --otlp-insecure --otlp-endpoint localhost:4317 \
  --otlp-header 'authorization="Bearer dev-secret"' \
  --traces 1 --service quickstart-demo
```

Spans become queryable when the server writes them to a segment, every
`storage.segment_flush_interval` (default 10s,
`LMQL_STORAGE_SEGMENT_FLUSH_INTERVAL`).

## 3. Run Your First Query

Query spans from the last hour:

=== "HTTP API"

    ```bash
    curl -X POST http://localhost:8080/query \
      -H "Authorization: Bearer dev-secret" \
      -H "Content-Type: application/json" \
      -d '{"query": "from spans() | where span.start_time > ago(1h) | limit 10"}'
    ```

=== "CLI"

    ```bash
    lmstore query "from spans() | where span.start_time > ago(1h) | limit 10"
    ```

    `lmstore query` reads the local data directory (`~/.lmql/data`, or
    `--data-dir`) directly rather than going through the server.

## Example Queries

### Filter by Service

```lmql
from spans()
| where span.resource.service_name = "quickstart-demo"
| limit 100
```

### Aggregate Latencies

```lmql
from spans()
| where span.start_time > ago(24h)
| summarize
    total = count(),
    avg_latency = avg(span.duration_ms),
    p95_latency = p95(span.duration_ms)
  by span.resource.service_name
| sort p95_latency desc
```

### Find Slow Traces

```lmql
from spans()
| where span.start_time > ago(1h)
| toTraces
| where trace.duration_ms > 1000
| select trace.trace_id, trace.duration_ms, trace.span_count
| sort trace.duration_ms desc
| limit 20
```

## Open the Web UI

With a binary built with `--features ui` ([Installation](installation.md#with-the-web-ui)),
start the server with an administrator and open `http://localhost:8080/ui/`:

```bash
LMQL_AUTH_ADMIN_PASSWORD='choose-a-long-one' \
  lmstore server --admin-email you@example.com --api-key dev-secret
```

Create projects and their keys under **Projects & keys**. See
[Web UI](../guides/web-ui.md) and [Accounts, projects and keys](../api/accounts.md).

## Next Steps

- [Coding agents](../guides/coding-agents.md) - Send Claude Code, Codex, Gemini CLI, Copilot or Cline telemetry
- [Langfuse and LangSmith SDKs](../api/sdk-compat.md) - Point an existing SDK at LMStore

- [Language Overview](../language/overview.md) - Learn LMQL syntax
- [Configuration](configuration.md) - Configure storage backends
- [Filtering Guide](../guides/filtering-spans.md) - Common filter patterns
