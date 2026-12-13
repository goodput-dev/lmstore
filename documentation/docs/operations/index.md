# Operations Guide

This guide covers deploying, scaling, and operating LMQL in production environments.

## Overview

LMQL supports multiple deployment modes:

| Stage | Description | Use Case |
|-------|-------------|----------|
| Stage 0 | Single-node local mode | Development, small workloads |
| Stage 1 | Single-node with S3 backend | Durable storage, moderate workloads |
| Stage 2 | Multi-node with coordinator | Horizontal scaling, high availability |
| Stage 3 | Sharded distributed deployment | Very large workloads |

## Documentation

- [Deployment](deployment.md) - Installation and deployment options
- [Scaling](scaling.md) - Scaling strategies and automation
- [Rolling Restarts](rolling-restarts.md) - Zero-downtime deployments
- [Troubleshooting](troubleshooting.md) - Common issues and solutions

## Quick Reference

### Health Checks

```bash
# Check if server is ready to accept requests
curl http://localhost:8080/admin/ready

# Get server status
curl http://localhost:8080/admin/status
```

### Scaling Status

```bash
# Check scale triggers
lmstore admin scale-status --server http://localhost:8080

# Get scaling recommendations
lmstore admin recommend --server http://localhost:8080 --detailed
```

### Rolling Restart

```bash
# Drain a worker before shutdown
lmstore admin drain-worker --server http://localhost:8080 --timeout 60 --wait

# Check worker readiness
lmstore admin ready --server http://localhost:8080
```

## Monitoring

LMQL exposes Prometheus metrics on the configured metrics address (default: `:9090`):

- `lmql_ingest_spans_total` - Total spans ingested
- `lmql_query_latency_seconds` - Query execution time histogram
- `lmql_segments_total` - Number of segments
- `lmql_query_in_flight` - Currently executing queries
- `lmql_llm_calls_total`, `lmql_llm_tokens_total`, `lmql_llm_cost_usd_total`,
  `lmql_tool_decisions_total` - model calls, tokens, cost and tool decisions
  by project, agent and model (see [Prometheus and Grafana](../guides/prometheus.md))

## Key Configuration

| Setting | Default | Description |
|---------|---------|-------------|
| `server.http_address` | `0.0.0.0:8080` | HTTP API address |
| `server.otlp_address` | `0.0.0.0:4317` | OTLP gRPC address |
| `storage.data_dir` | `./data` | Data directory |
| `distributed.enabled` | `false` | Enable distributed mode |
| `distributed.redis_url` | - | Redis URL for coordination |

See [Configuration Reference](../reference/configuration.md) for complete options.
