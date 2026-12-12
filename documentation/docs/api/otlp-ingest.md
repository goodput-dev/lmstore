# LMStore OTLP Ingestion

LMStore receives OpenTelemetry (OTLP) traces, logs and metrics over gRPC and
OTLP/HTTP:

- **Traces** become spans, queried with `from spans()`.
- **Logs** become events, one per log record, queried with `from events()`.
- **Metrics** become metric data points, queried with `from metrics()`.

## Endpoints

### gRPC (port 4317)

```
localhost:4317
```

Services:

- `opentelemetry.proto.collector.trace.v1.TraceService`
- `opentelemetry.proto.collector.logs.v1.LogsService`
- `opentelemetry.proto.collector.metrics.v1.MetricsService`

Gzip-compressed requests are accepted.

### OTLP/HTTP (port 4318)

| Method and path | Signal |
|-----------------|--------|
| `POST /v1/traces` | traces |
| `POST /v1/logs` | logs |
| `POST /v1/metrics` | metrics |
| `POST /k/{key}/v1/traces`, `/k/{key}/v1/logs`, `/k/{key}/v1/metrics` | the same, with the key in the path ([below](#key-in-path-endpoint)) |
| `POST /api/public/otel/v1/traces`, `POST /otel/v1/traces` | traces from the Langfuse and LangSmith SDKs ([SDK compatibility](sdk-compat.md)) |

- **Request bodies:** binary protobuf (`Content-Type: application/x-protobuf`,
  the default) or OTLP JSON (`Content-Type: application/json`).
- **Compression:** `Content-Encoding: gzip` is accepted.
- **Responses:** the matching `Export*ServiceResponse`, encoded like the
  request.
- **Errors:** a `google.rpc.Status` body:

| Status | Meaning |
|--------|---------|
| 400 | Undecodable body |
| 401 | Missing or invalid key |
| 415 | Unsupported content type |
| 429 | Ingest queue full (with `Retry-After`) |
| 503 | Storage failure |

## Configuration

| Setting | Environment variable | Flag | Default |
|---------|----------------------|------|---------|
| `server.otlp_address` (gRPC) | `LMQL_SERVER_OTLP_ADDRESS` | `--otlp-address` | `0.0.0.0:4317` |
| `server.otlp_http_address` (OTLP/HTTP; `""` disables) | `LMQL_SERVER_OTLP_HTTP_ADDRESS` | `--otlp-http-address` | `0.0.0.0:4318` |
| `auth.ingest_keys` | `LMQL_AUTH_INGEST_KEYS` | `--ingest-key PROJECT=KEY` | - |

Both receivers run in `full` and `ingest_only` node modes. TLS for both
follows `[tls]` (`LMQL_TLS_ENABLED`).

## Authentication

With authentication enabled (the default), every export must carry a key.
Senders can put it in any of these places, as an HTTP header or as gRPC
metadata:

- `Authorization: Bearer <key>`
- `x-lmstore-key: <key>`
- `x-api-key: <key>`

There are two kinds of key:

- **Ingest keys** (`auth.ingest_keys`) belong to one project. Everything sent
  with the key is stored in that project. `x-lmql-project` and the
  `lmql.project` resource attribute are ignored.
- **API keys** (`auth.api_keys`, the query API's keys) work as admin keys.
  They can write to any project, which is chosen as described under
  [Project Routing](#project-routing).

```toml
[auth]
ingest_keys = [
  { project = "claude-code", key = "lms_ingest_example" },
  # or store only the SHA-256 of the key (hex)
  { project = "ci", key_sha256 = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08" },
  # or the short form "project=key" / "project=sha256:<hex>"
  "staging=lms_ingest_staging",
]
```

Set the environment variable to a comma-separated list, such as
`LMQL_AUTH_INGEST_KEYS=claude-code=lms_ingest_example,ci=sha256:<hex>`, or
repeat `--ingest-key claude-code=lms_ingest_example`. Each `--ingest-key`
also turns authentication on.

With `--no-auth` (`auth.enabled = false`), ingest is open and the project
comes from `x-lmql-project` or the resource attributes.

A request without a key gets `401` over HTTP or `UNAUTHENTICATED` over gRPC.
Rejected requests are counted in `lmql_ingest_auth_failures_total{transport}`.

Keys created in the web UI or through `/api/projects/{project}/keys` work the
same way; see [Accounts, projects and keys](accounts.md).

### Key-in-path endpoint

Some clients take only an endpoint URL and cannot send headers: GitHub
Copilot's VS Code settings and Cline's `CLINE_OTEL_*` variables, for example.
For them, LMStore accepts the key as the first path segment:

```
http://localhost:4318/k/<key>/v1/traces
http://localhost:4318/k/<key>/v1/logs
http://localhost:4318/k/<key>/v1/metrics
```

so the OTLP endpoint to configure is `http://localhost:4318/k/<key>`. The key
in the path replaces any `Authorization` header.

Only **project ingest keys** are accepted in the path: keys from
`auth.ingest_keys` (`--ingest-key PROJECT=KEY`) and stored `lms_ingest_` keys
created in the web UI or the accounts API. Admin keys (`auth.api_keys`,
`--api-key`) and API keys (`lms_key_`, any role) get `403` with a
`PERMISSION_DENIED` status here, even though they can ingest from a header.

!!! warning "The key is part of the URL"
    URLs end up in places headers do not: the client's settings files,
    shell history, proxy and load-balancer access logs, and error messages.
    Without TLS the key also crosses the network in clear text (as a header
    key would).

    - Use a **project ingest key** created for that one client. The route
      rejects admin and API keys (`403`), so a leaked URL can at most write
      to that one project.
    - Revoke the key when the client no longer needs it.
    - Prefer headers wherever the client supports them.
    - Serve the endpoint over TLS (`[tls]`) when it leaves the machine.

## Coding agents

Claude Code, Codex, Gemini CLI, Copilot and Cline export OTLP logs, metrics
or traces. [Coding-agent telemetry](../guides/coding-agents.md) has the
settings for each and says which ones the UI understands today. For Claude
Code:

```bash
export CLAUDE_CODE_ENABLE_TELEMETRY=1
export OTEL_LOGS_EXPORTER=otlp
export OTEL_METRICS_EXPORTER=otlp
export OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf
export OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318
export OTEL_EXPORTER_OTLP_HEADERS="Authorization=Bearer lms_ingest_example"
claude
```

Then query:

```lmql
from events()
| where event.name = "claude_code.api_request"
| summarize cost = sum(event.attributes.cost_usd), n = count()
    by model = event.attributes.model
```

```lmql
from metrics()
| where metric.name = "claude_code.token.usage"
| summarize tokens = sum(metric.value) by type = metric.attributes.type
```

### Event and metric fields

`events()` rows have these fields:

| Field | Description |
|-------|-------------|
| `event.time`, `event.observed_time` | Record time and observed time |
| `event.project`, `event.service_name`, `event.scope_name` | Where the record came from |
| `event.name` | Event name: `event_name`, the `event.name` attribute or a name-like body |
| `event.severity`, `event.severity_number` | Severity text and number |
| `event.trace_id`, `event.span_id` | Hex trace context, if any |
| `event.body` | The log body; maps and lists appear as JSON text |
| `event.attributes.<key>` | A log record attribute, e.g. `event.attributes.session.id` |
| `event.resource.<key>` | A resource attribute, e.g. `event.resource.service.name` |
| `event.session_id`, `event.turn_id`, `event.harness`, `event.model`, `event.tokens_in`, `event.tokens_out`, `event.tokens_cache_read`, `event.tokens_cache_write`, `event.tokens_reasoning`, `event.cost_usd`, `event.tool_name`, `event.tool_decision`, `event.duration_ms`, `event.event_uid` | Canonical coding-agent fields, reserved for harness profiles (currently null) |

`metrics()` rows have one row per data point:

| Field | Description |
|-------|-------------|
| `metric.time`, `metric.start_time` | Data point time and start time |
| `metric.project`, `metric.service_name`, `metric.scope_name` | Where the point came from |
| `metric.name`, `metric.description`, `metric.unit` | Metric metadata |
| `metric.kind` | `gauge`, `sum`, `histogram`, `exponential_histogram` or `summary` |
| `metric.temporality`, `metric.is_monotonic` | `delta` or `cumulative`, and monotonicity (sums and histograms) |
| `metric.value` | Gauge or sum value |
| `metric.count`, `metric.sum`, `metric.min`, `metric.max` | Histogram and summary statistics |
| `metric.bucket_counts`, `metric.explicit_bounds` | Histogram buckets, as JSON text |
| `metric.raw` | Exponential histogram buckets and summary quantiles, as JSON text |
| `metric.attributes.<key>`, `metric.resource.<key>` | Point and resource attributes |
| `metric.session_id`, `metric.harness`, `metric.model`, `metric.type` | Canonical coding-agent fields, reserved for harness profiles (currently null) |

Events and metrics support `where`, `select`, `sort`, `summarize ... by` and
`limit`. SQL can read them as the tables `events` and `metrics`. Trace
operators, such as `traces()` and pattern matching, apply to spans only.

## OpenTelemetry Collector

Configure the OpenTelemetry Collector to export to LMStore:

```yaml
# otel-collector-config.yaml
receivers:
  otlp:
    protocols:
      grpc:
        endpoint: 0.0.0.0:4317
      http:
        endpoint: 0.0.0.0:4318

exporters:
  otlp/lmql:
    endpoint: "lmstore:4317"
    headers:
      authorization: "Bearer lms_ingest_example"
    tls:
      insecure: true

service:
  pipelines:
    traces:
      receivers: [otlp]
      exporters: [otlp/lmql]
    logs:
      receivers: [otlp]
      exporters: [otlp/lmql]
    metrics:
      receivers: [otlp]
      exporters: [otlp/lmql]
```

## SDK Configuration

### Python

```python
from opentelemetry import trace
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import BatchSpanProcessor
from opentelemetry.exporter.otlp.proto.grpc.trace_exporter import OTLPSpanExporter

# Configure OTLP exporter
exporter = OTLPSpanExporter(
    endpoint="localhost:4317",
    insecure=True
)

# Set up tracer provider
provider = TracerProvider()
provider.add_span_processor(BatchSpanProcessor(exporter))
trace.set_tracer_provider(provider)

# Use tracer
tracer = trace.get_tracer(__name__)
with tracer.start_as_current_span("my-operation"):
    # Your code here
    pass
```

### JavaScript/Node.js

```javascript
const { NodeTracerProvider } = require('@opentelemetry/sdk-trace-node');
const { OTLPTraceExporter } = require('@opentelemetry/exporter-trace-otlp-grpc');
const { BatchSpanProcessor } = require('@opentelemetry/sdk-trace-base');

const exporter = new OTLPTraceExporter({
  url: 'http://localhost:4317',
});

const provider = new NodeTracerProvider();
provider.addSpanProcessor(new BatchSpanProcessor(exporter));
provider.register();
```

### Go

```go
import (
    "go.opentelemetry.io/otel"
    "go.opentelemetry.io/otel/exporters/otlp/otlptrace/otlptracegrpc"
    "go.opentelemetry.io/otel/sdk/trace"
)

func initTracer() (*trace.TracerProvider, error) {
    exporter, err := otlptracegrpc.New(
        context.Background(),
        otlptracegrpc.WithEndpoint("localhost:4317"),
        otlptracegrpc.WithInsecure(),
    )
    if err != nil {
        return nil, err
    }

    tp := trace.NewTracerProvider(
        trace.WithBatcher(exporter),
    )
    otel.SetTracerProvider(tp)
    return tp, nil
}
```

## Project Routing

A project-scoped ingest key decides the project of everything sent with it.
Without authentication, or with an admin (API) key, the project is chosen in
this order:

1. The `x-lmql-project` header or metadata.
2. The `service.namespace` resource attribute.
3. The `lmql.project` resource attribute.
4. The `service.name` resource attribute.
5. `default`.

Resource attributes can be set in a collector or in the SDK:

```yaml
# In collector config
processors:
  attributes:
    actions:
      - key: lmql.project
        value: "my-project"
        action: insert
```

Or set in your SDK:

```python
from opentelemetry.sdk.resources import Resource

resource = Resource.create({
    "service.name": "my-service",
    "lmql.project": "my-project"
})
```

## Response Format

### Success

```json
{
  "partial_success": {
    "rejected_spans": 0
  }
}
```

### Partial Success

Spans with invalid trace or span ids, and metrics without data points, are
dropped and reported:

```json
{
  "partial_success": {
    "rejected_spans": 5,
    "error_message": "5 spans with invalid trace or span ids"
  }
}
```

## Troubleshooting

### Connection Refused

Ensure LMQL server is running and ports are accessible:

```bash
# Check the gRPC and OTLP/HTTP ports
nc -zv localhost 4317
nc -zv localhost 4318

# Check the server
curl http://localhost:8080/health
```

### TLS Issues

For development, use insecure mode:

```yaml
exporters:
  otlp:
    endpoint: "localhost:4317"
    tls:
      insecure: true
```

For production, configure proper TLS certificates.
