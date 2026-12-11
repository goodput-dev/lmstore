# Deployment Guide

## Single-Node Deployment (Stage 0)

The simplest deployment uses local file storage.

### Prerequisites

- Rust toolchain (for building from source)
- 4GB RAM minimum
- SSD storage recommended

### Installation

```bash
# Build from source
cargo build --release

# Run the server
./target/release/lmstore server --config config.toml
```

### Configuration

```toml
[server]
http_address = "0.0.0.0:8080"
otlp_address = "0.0.0.0:4317"
metrics_address = "0.0.0.0:9090"

[storage]
data_dir = "/var/lib/lmql/data"
max_segment_size_bytes = 134217728  # 128MB
segment_flush_interval = "5m"
```

## Single-Node with S3 (Stage 1)

For durable storage without multi-node complexity.

### Prerequisites

- S3-compatible object storage (AWS S3, MinIO, etc.)
- S3 credentials configured

### Configuration

```toml
[storage]
backend = "s3"

[storage.s3]
bucket = "lmql-data"
region = "us-east-1"
# endpoint = "http://minio:9000"  # For MinIO
```

### Environment Variables

```bash
export AWS_ACCESS_KEY_ID=your-access-key
export AWS_SECRET_ACCESS_KEY=your-secret-key
```

## Multi-Node Deployment (Stage 2)

For horizontal scaling and high availability.

### Prerequisites

- Redis for coordination
- S3 storage backend
- Load balancer (optional but recommended)

### Architecture

```
┌─────────────────┐
│  Load Balancer  │
└────────┬────────┘
         │
    ┌────┴────┬─────────┐
    ▼         ▼         ▼
┌───────┐ ┌───────┐ ┌───────┐
│ Full  │ │Ingest │ │Query  │
│ Node  │ │ Only  │ │ Only  │
└───┬───┘ └───┬───┘ └───┬───┘
    └─────────┼─────────┘
              ▼
        ┌─────────┐
        │  Redis  │
        └────┬────┘
             ▼
        ┌─────────┐
        │   S3    │
        └─────────┘
```

### Coordinator Node Configuration

```toml
[distributed]
enabled = true
redis_url = "redis://redis:6379"
node_mode = "full"

[storage]
backend = "s3"

[storage.s3]
bucket = "lmql-data"
region = "us-east-1"
```

### Ingest-Only Node Configuration

```toml
[distributed]
enabled = true
redis_url = "redis://redis:6379"
node_mode = "ingest_only"

[storage]
backend = "s3"

[storage.s3]
bucket = "lmql-data"
region = "us-east-1"
```

### Query-Only Node Configuration

```toml
[distributed]
enabled = true
redis_url = "redis://redis:6379"
node_mode = "query_only"

[storage]
backend = "s3"

[storage.s3]
bucket = "lmql-data"
region = "us-east-1"
```

## Kubernetes Deployment

### Helm Values Example

```yaml
replicaCount:
  coordinator: 1
  ingestWorkers: 3
  queryWorkers: 2

redis:
  enabled: true

storage:
  backend: s3
  s3:
    bucket: lmql-data
    region: us-east-1

resources:
  coordinator:
    requests:
      memory: "4Gi"
      cpu: "2"
  workers:
    requests:
      memory: "2Gi"
      cpu: "1"

ingress:
  enabled: true
  host: lmql.example.com
```

### Readiness and Liveness Probes

```yaml
livenessProbe:
  httpGet:
    path: /health
    port: 8080
  initialDelaySeconds: 10
  periodSeconds: 30

readinessProbe:
  httpGet:
    path: /admin/ready
    port: 8080
  initialDelaySeconds: 5
  periodSeconds: 5
```

## Docker Compose Example

```yaml
services:
  redis:
    image: redis:7
    ports:
      - "6379:6379"

  minio:
    image: bitnamilegacy/minio:2025.7.23-debian-12-r5
    environment:
      MINIO_ROOT_USER: minio
      MINIO_ROOT_PASSWORD: minio123
      MINIO_DEFAULT_BUCKETS: lmql-data
    ports:
      - "9000:9000"

  lmql-coordinator:
    build: .
    depends_on:
      - redis
      - minio
    environment:
      LMQL_DISTRIBUTED_ENABLED: "true"
      LMQL_DISTRIBUTED_REDIS_URL: "redis://redis:6379"
      LMQL_STORAGE_BACKEND: "s3"
      LMQL_S3_BUCKET: "lmql-data"
      LMQL_S3_ENDPOINT: "http://minio:9000"
      LMQL_S3_ACCESS_KEY: "minio"
      LMQL_S3_SECRET_KEY: "minio123"
      LMQL_AUTH_API_KEYS: "change-me"
    ports:
      - "8080:8080"
      - "4317:4317"

  lmql-ingest-worker:
    build: .
    depends_on:
      - redis
      - minio
      - lmql-coordinator
    environment:
      LMQL_DISTRIBUTED_ENABLED: "true"
      LMQL_DISTRIBUTED_NODE_MODE: "ingest_only"
      LMQL_DISTRIBUTED_REDIS_URL: "redis://redis:6379"
      LMQL_STORAGE_BACKEND: "s3"
      LMQL_S3_BUCKET: "lmql-data"
      LMQL_S3_ENDPOINT: "http://minio:9000"
      LMQL_S3_ACCESS_KEY: "minio"
      LMQL_S3_SECRET_KEY: "minio123"
      LMQL_AUTH_API_KEYS: "change-me"
    deploy:
      replicas: 2
```

## Next Steps

- [Scaling](scaling.md) - Learn about scaling strategies
- [Rolling Restarts](rolling-restarts.md) - Zero-downtime deployments
- [Troubleshooting](troubleshooting.md) - Common issues and solutions
