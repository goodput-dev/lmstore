# LMStore OTLP Ingestion

LMStore supports native OpenTelemetry Protocol (OTLP) ingestion for traces.

## Endpoints

### gRPC

```
localhost:4317
```

Service: `opentelemetry.proto.collector.trace.v1.TraceService`

### HTTP

OTLP/HTTP (`POST /v1/traces` on port 4318) is **not implemented yet**. Use
gRPC; an OpenTelemetry Collector can receive OTLP/HTTP from applications and
forward it over gRPC (below).

## Configuration

| Setting | Environment variable | Flag | Default |
|---------|----------------------|------|---------|
| `server.otlp_address` | `LMQL_SERVER_OTLP_ADDRESS` | `--otlp-address` | `0.0.0.0:4317` |

TLS for the receiver follows `[tls]` (`LMQL_TLS_ENABLED`). The receiver does
not check API keys.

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
    tls:
      insecure: true

service:
  pipelines:
    traces:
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

LMQL supports routing spans to different projects based on resource attributes:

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

```json
{
  "partial_success": {
    "rejected_spans": 5,
    "error_message": "Rate limit exceeded for some spans"
  }
}
```

## Troubleshooting

### Connection Refused

Ensure LMQL server is running and ports are accessible:

```bash
# Check the gRPC port
nc -zv localhost 4317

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
