# LMStore Configuration Reference

Complete reference for all LMStore configuration options.

**Note:** Environment variables use the `LMQL_` prefix for historical reasons and backward compatibility.

## Configuration Methods

LMQL can be configured through:

1. **Environment variables** - Primary configuration method
2. **Command-line flags** - Override environment variables
3. **Configuration file** - For complex deployments (coming soon)

## Environment Variables

### Server Configuration

| Variable | Description | Default |
|----------|-------------|---------|
| `LMQL_HTTP_PORT` | HTTP API port | `8080` |
| `LMQL_OTLP_GRPC_PORT` | OTLP gRPC ingestion port | `4317` |
| `LMQL_OTLP_HTTP_PORT` | OTLP HTTP ingestion port | `4318` |
| `LMQL_LOG_LEVEL` | Log level (trace, debug, info, warn, error) | `info` |

### Storage Configuration

| Variable | Description | Default |
|----------|-------------|---------|
| `LMQL_STORAGE_PATH` | Local storage directory | `./data` |
| `LMQL_S3_ENDPOINT` | S3-compatible endpoint URL | - |
| `LMQL_S3_BUCKET` | S3 bucket name | - |
| `LMQL_S3_ACCESS_KEY` | S3 access key | - |
| `LMQL_S3_SECRET_KEY` | S3 secret key | - |
| `LMQL_S3_REGION` | S3 region | `us-east-1` |
| `LMQL_S3_ALLOW_HTTP` | Allow HTTP (non-TLS) S3 connections | `false` |

### Ingestion Configuration

| Variable | Description | Default |
|----------|-------------|---------|
| `LMQL_SEGMENT_SIZE` | Target segment size in bytes | `67108864` (64MB) |
| `LMQL_FLUSH_INTERVAL_MS` | Segment flush interval in milliseconds | `60000` (1 min) |
| `LMQL_WAL_SYNC_MODE` | WAL sync mode (sync, async) | `sync` |

### Query Configuration

| Variable | Description | Default |
|----------|-------------|---------|
| `LMQL_QUERY_TIMEOUT_MS` | Query timeout in milliseconds | `300000` (5 min) |
| `LMQL_MAX_RESULT_ROWS` | Maximum rows returned per query | `10000` |
| `LMQL_QUERY_MEMORY_LIMIT` | Memory limit per query | `1GB` |

### Distributed Mode Configuration

Enable distributed mode for horizontal scaling with separate ingest and query nodes.

| Variable | Description | Default |
|----------|-------------|---------|
| `LMQL_DISTRIBUTED_ENABLED` | Enable distributed mode (requires S3 + Redis) | `false` |
| `LMQL_DISTRIBUTED_REDIS_URL` | Redis URL for coordination | `redis://127.0.0.1:6379` |
| `LMQL_DISTRIBUTED_NODE_MODE` | Node mode: `full`, `ingest_only`, `query_only` | `full` |
| `LMQL_DISTRIBUTED_NODE_ID` | Unique node identifier (auto-generated if not set) | - |
| `LMQL_DISTRIBUTED_WAL_FLUSH_INTERVAL_MS` | Hot WAL flush interval in milliseconds | `100` |
| `LMQL_DISTRIBUTED_HOT_WINDOW_SECS` | Hot WAL retention window in seconds | `30` |
| `LMQL_DISTRIBUTED_WAL_PREFIX` | S3 prefix for WAL files | `hot-wal` |
| `LMQL_DISTRIBUTED_COMPACTION_ENABLED` | Enable background compaction | `true` |
| `LMQL_DISTRIBUTED_COMPACTION_INTERVAL_SECS` | Compaction interval in seconds | `10` |

#### Node Modes

| Mode | OTLP Receiver | HTTP API | Use Case |
|------|---------------|----------|----------|
| `full` | Yes | Yes | Single-node or small deployments |
| `ingest_only` | Yes | No | Dedicated ingest nodes behind OTLP load balancer |
| `query_only` | No | Yes | Dedicated query nodes for read scaling |

## Storage Backends

### Local Filesystem

Default storage for development and small deployments:

```bash
export LMQL_STORAGE_PATH=/var/lib/lmql/data
lmstore server
```

Data is stored in:
- `$LMQL_STORAGE_PATH/segments/` - Columnar segment files
- `$LMQL_STORAGE_PATH/wal/` - Write-ahead log
- `$LMQL_STORAGE_PATH/index/` - Index files

### AWS S3

For production deployments:

```bash
export LMQL_S3_ENDPOINT=https://s3.amazonaws.com
export LMQL_S3_BUCKET=lmql-traces
export LMQL_S3_ACCESS_KEY=AKIAIOSFODNN7EXAMPLE
export LMQL_S3_SECRET_KEY=wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY
export LMQL_S3_REGION=us-west-2
lmstore server
```

### MinIO (S3-Compatible)

For local S3-compatible storage:

```bash
# Start MinIO
docker run -p 9000:9000 -p 9001:9001 \
  -e MINIO_ROOT_USER=minioadmin \
  -e MINIO_ROOT_PASSWORD=minioadmin \
  minio/minio server /data --console-address ":9001"

# Create bucket
mc alias set local http://localhost:9000 minioadmin minioadmin
mc mb local/lmql

# Configure LMQL
export LMQL_S3_ENDPOINT=http://localhost:9000
export LMQL_S3_BUCKET=lmql
export LMQL_S3_ACCESS_KEY=minioadmin
export LMQL_S3_SECRET_KEY=minioadmin
export LMQL_S3_ALLOW_HTTP=true
lmstore server
```

### Google Cloud Storage

```bash
export LMQL_S3_ENDPOINT=https://storage.googleapis.com
export LMQL_S3_BUCKET=lmql-traces
export GOOGLE_APPLICATION_CREDENTIALS=/path/to/credentials.json
lmstore server
```

## Command-Line Reference

### lmstore server

Start the LMQL server:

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

### lmstore query

Execute a query:

```bash
lmstore query [OPTIONS] <QUERY>

Arguments:
  <QUERY>  The LMQL query to execute

Options:
  --format <FORMAT>    Output format: table, json, csv [default: table]
  --max-rows <N>       Maximum rows to display [default: 100]
  --server <URL>       Server URL [default: http://localhost:8080]
  --timeout <MS>       Query timeout in milliseconds [default: 30000]
  -h, --help           Print help

Examples:
  lmstore query "from spans() | limit 10"
  lmstore query --format json "from spans() | where span.status = 'error'"
  lmstore query --server http://lmql.example.com:8080 "from spans() | limit 5"
```

### lmstore explain

Show query execution plan:

```bash
lmstore explain [OPTIONS] <QUERY>

Arguments:
  <QUERY>  The LMQL query to explain

Options:
  --server <URL>       Server URL [default: http://localhost:8080]
  -h, --help           Print help

Examples:
  lmstore explain "from spans() | where span.duration_ms > 100"
```

### lmstore admin

Administrative commands:

```bash
lmstore admin <COMMAND>

Commands:
  status      Show server status
  compact     Trigger segment compaction
  stats       Show storage statistics
  health      Health check endpoint
```

## Sample Configurations

### Development

Minimal configuration for local development:

```bash
export LMQL_LOG_LEVEL=debug
export LMQL_STORAGE_PATH=./data
lmstore server
```

### Production (AWS)

```bash
export LMQL_HTTP_PORT=8080
export LMQL_OTLP_GRPC_PORT=4317
export LMQL_OTLP_HTTP_PORT=4318
export LMQL_LOG_LEVEL=info

export LMQL_S3_ENDPOINT=https://s3.us-west-2.amazonaws.com
export LMQL_S3_BUCKET=mycompany-lmql-traces
export LMQL_S3_REGION=us-west-2
# Use IAM role for credentials in production

export LMQL_SEGMENT_SIZE=134217728  # 128MB segments
export LMQL_QUERY_TIMEOUT_MS=600000  # 10 minute timeout

lmstore server
```

### Docker Compose

```yaml
version: '3.8'
services:
  lmql:
    image: lmql/lmql:latest
    ports:
      - "8080:8080"
      - "4317:4317"
      - "4318:4318"
    environment:
      LMQL_LOG_LEVEL: info
      LMQL_S3_ENDPOINT: http://minio:9000
      LMQL_S3_BUCKET: lmql
      LMQL_S3_ACCESS_KEY: minioadmin
      LMQL_S3_SECRET_KEY: minioadmin
      LMQL_S3_ALLOW_HTTP: "true"
    depends_on:
      - minio

  minio:
    image: minio/minio
    command: server /data --console-address ":9001"
    ports:
      - "9000:9000"
      - "9001:9001"
    environment:
      MINIO_ROOT_USER: minioadmin
      MINIO_ROOT_PASSWORD: minioadmin
```

### Distributed Mode (Docker Compose)

Scalable deployment with separate ingest and query nodes:

```yaml
version: '3.8'
services:
  # Ingest nodes - scale horizontally for write throughput
  ingest:
    image: lmql/lmql:latest
    deploy:
      replicas: 3
    ports:
      - "4317"  # OTLP gRPC (load balanced)
    environment:
      LMQL_DISTRIBUTED_ENABLED: "true"
      LMQL_DISTRIBUTED_NODE_MODE: ingest_only
      LMQL_DISTRIBUTED_REDIS_URL: redis://redis:6379
      LMQL_S3_ENDPOINT: http://minio:9000
      LMQL_S3_BUCKET: lmql
      LMQL_S3_ACCESS_KEY: minioadmin
      LMQL_S3_SECRET_KEY: minioadmin
      LMQL_S3_ALLOW_HTTP: "true"
    depends_on:
      - redis
      - minio

  # Query nodes - scale horizontally for read throughput
  query:
    image: lmql/lmql:latest
    deploy:
      replicas: 2
    ports:
      - "8080"  # HTTP API (load balanced)
    environment:
      LMQL_DISTRIBUTED_ENABLED: "true"
      LMQL_DISTRIBUTED_NODE_MODE: query_only
      LMQL_DISTRIBUTED_REDIS_URL: redis://redis:6379
      LMQL_S3_ENDPOINT: http://minio:9000
      LMQL_S3_BUCKET: lmql
      LMQL_S3_ACCESS_KEY: minioadmin
      LMQL_S3_SECRET_KEY: minioadmin
      LMQL_S3_ALLOW_HTTP: "true"
    depends_on:
      - redis
      - minio

  redis:
    image: redis:7-alpine
    ports:
      - "6379:6379"

  minio:
    image: minio/minio
    command: server /data --console-address ":9001"
    ports:
      - "9000:9000"
      - "9001:9001"
    environment:
      MINIO_ROOT_USER: minioadmin
      MINIO_ROOT_PASSWORD: minioadmin
```

## Security Configuration

### TLS

Enable TLS for the HTTP API:

```bash
export LMQL_TLS_CERT=/path/to/cert.pem
export LMQL_TLS_KEY=/path/to/key.pem
lmstore server
```

### Authentication

Enable API key authentication:

```bash
export LMQL_AUTH_ENABLED=true
export LMQL_AUTH_API_KEYS=key1,key2,key3
lmstore server
```

Clients must include the API key in requests:

```bash
curl -H "Authorization: Bearer key1" http://localhost:8080/api/query
```

## Next Steps

- [Quickstart](../getting-started/quickstart.md) - Get started with LMQL
- [Performance](performance.md) - Performance tuning guide
- [REST API](../api/rest-api.md) - API reference
