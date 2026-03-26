# Quickstart

Get LMQL + LMStore running and execute your first query in 5 minutes.

## 1. Start LMStore

Start the LMStore server with default settings:

```bash
lmql server
```

LMStore starts with:

- **HTTP API** on port 8080
- **OTLP gRPC** on port 4317
- **OTLP HTTP** on port 4318

## 2. Ingest Traces

Send traces using any OpenTelemetry-compatible collector or SDK. Configure your collector to export to LMStore:

```yaml
# otel-collector-config.yaml
exporters:
  otlp:
    endpoint: "localhost:4317"
    tls:
      insecure: true

service:
  pipelines:
    traces:
      exporters: [otlp]
```

## 3. Run Your First Query

Query spans from the last hour:

=== "CLI"

    ```bash
    lmql query "from spans() | where span.start_time > ago(1h) | limit 10"
    ```

=== "HTTP API"

    ```bash
    curl -X POST http://localhost:8080/api/query \
      -H "Content-Type: application/json" \
      -d '{"query": "from spans() | where span.start_time > ago(1h) | limit 10"}'
    ```

## Example Queries

### Filter by Service

```lmql
from spans()
| where span.resource.service_name = "api-gateway"
| limit 100
```

### Aggregate Latencies

```lmql
from spans()
| where span.start_time > ago(24h)
| summarize
    count() as total,
    avg(span.duration_ms) as avg_latency,
    p95(span.duration_ms) as p95_latency
  by span.resource.service_name
| sort p95_latency desc
```

### Find Slow Traces

```lmql
from spans()
| where span.duration_ms > 1000
| to traces
| select trace.trace_id, trace.duration_ms, trace.span_count
| sort trace.duration_ms desc
| limit 20
```

## Next Steps

- [Language Overview](../language/overview.md) - Learn LMQL syntax
- [Configuration](configuration.md) - Configure storage backends
- [Filtering Guide](../guides/filtering-spans.md) - Common filter patterns
