# LMStore Configuration

LMStore is configured through environment variables and command-line flags.

## Environment Variables

### Storage

| Variable | Description | Default |
|----------|-------------|---------|
| `LMQL_STORAGE_PATH` | Local storage directory | `./data` |
| `LMQL_S3_ENDPOINT` | S3-compatible endpoint URL | - |
| `LMQL_S3_BUCKET` | S3 bucket name | - |
| `LMQL_S3_ACCESS_KEY` | S3 access key | - |
| `LMQL_S3_SECRET_KEY` | S3 secret key | - |
| `LMQL_S3_REGION` | S3 region | `us-east-1` |

### Server

| Variable | Description | Default |
|----------|-------------|---------|
| `LMQL_HTTP_PORT` | HTTP API port | `8080` |
| `LMQL_OTLP_GRPC_PORT` | OTLP gRPC port | `4317` |
| `LMQL_OTLP_HTTP_PORT` | OTLP HTTP port | `4318` |
| `LMQL_LOG_LEVEL` | Log level (trace, debug, info, warn, error) | `info` |

### Ingestion

| Variable | Description | Default |
|----------|-------------|---------|
| `LMQL_SEGMENT_SIZE` | Target segment size in bytes | `67108864` (64MB) |
| `LMQL_FLUSH_INTERVAL_MS` | Segment flush interval | `60000` (1 min) |

## Storage Backends

### Local Filesystem

Default storage for development:

```bash
export LMQL_STORAGE_PATH=/var/lib/lmql/data
lmstore server
```

### S3-Compatible Storage

For production deployments with MinIO, AWS S3, or compatible services:

```bash
export LMQL_S3_ENDPOINT=https://s3.amazonaws.com
export LMQL_S3_BUCKET=lmql-traces
export LMQL_S3_ACCESS_KEY=your-access-key
export LMQL_S3_SECRET_KEY=your-secret-key
export LMQL_S3_REGION=us-west-2
lmstore server
```

### MinIO (Local S3)

For local S3-compatible storage:

```bash
# Start MinIO
docker run -p 9000:9000 -p 9001:9001 \
  -e MINIO_ROOT_USER=minioadmin \
  -e MINIO_ROOT_PASSWORD=minioadmin \
  minio/minio server /data --console-address ":9001"

# Configure LMQL
export LMQL_S3_ENDPOINT=http://localhost:9000
export LMQL_S3_BUCKET=lmql
export LMQL_S3_ACCESS_KEY=minioadmin
export LMQL_S3_SECRET_KEY=minioadmin
export LMQL_S3_ALLOW_HTTP=true
lmstore server
```

## Command-Line Flags

### Server Command

```bash
lmstore server [OPTIONS]

Options:
  --http-port <PORT>       HTTP API port [default: 8080]
  --otlp-grpc-port <PORT>  OTLP gRPC port [default: 4317]
  --otlp-http-port <PORT>  OTLP HTTP port [default: 4318]
  --data-dir <PATH>        Data directory [default: ./data]
  -v, --verbose            Enable verbose logging
  -h, --help               Print help
```

### Query Command

```bash
lmstore query [OPTIONS] <QUERY>

Options:
  --format <FORMAT>    Output format: table, json, csv [default: table]
  --max-rows <N>       Maximum rows to display [default: 100]
  --server <URL>       Server URL [default: http://localhost:8080]
  -h, --help           Print help
```

## Distributed Mode

For production deployments requiring horizontal scaling, LMQL supports a distributed architecture with:

- **Separate ingest and query nodes**: Scale reads and writes independently
- **Hot WAL on S3**: Sub-second query visibility for recently ingested spans
- **Redis coordination**: Lightweight metadata coordination between nodes

Quick start for distributed mode:

```bash
# Enable distributed mode
export LMQL_DISTRIBUTED_ENABLED=true
export LMQL_DISTRIBUTED_REDIS_URL=redis://localhost:6379

# Configure S3 storage (required for distributed mode)
export LMQL_S3_ENDPOINT=http://localhost:9000
export LMQL_S3_BUCKET=lmql
export LMQL_S3_ACCESS_KEY=minioadmin
export LMQL_S3_SECRET_KEY=minioadmin
export LMQL_S3_ALLOW_HTTP=true

# Set node mode (full, ingest_only, or query_only)
export LMQL_DISTRIBUTED_NODE_MODE=full

lmstore server
```

See the [Distributed Deployment Guide](../guides/distributed-deployment.md) for full documentation.

## Next Steps

- [Quickstart](quickstart.md) - Run your first query
- [REST API](../api/rest-api.md) - API reference
- [Configuration Reference](../reference/configuration.md) - All configuration options
- [Distributed Deployment](../guides/distributed-deployment.md) - Horizontal scaling guide
