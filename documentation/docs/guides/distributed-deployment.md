# LMStore Distributed Deployment

This guide covers deploying LMStore in distributed mode for horizontal scaling and high availability.

## When to Use Distributed Mode

Consider distributed mode when:

- **High ingest volume**: >10,000 spans/second requires multiple ingest nodes
- **Low query latency**: Sub-second visibility for recently ingested data
- **Independent scaling**: Scale ingest and query capacity separately
- **High availability**: No single point of failure

## Architecture Overview

```
┌─────────────────────────────────────────────────────────────────┐
│                     Load Balancer (OTLP)                        │
└──────────────────────────┬──────────────────────────────────────┘
                           │
         ┌─────────────────┼─────────────────┐
         │                 │                 │
         ▼                 ▼                 ▼
   ┌───────────┐     ┌───────────┐     ┌───────────┐
   │  Ingest   │     │  Ingest   │     │  Ingest   │
   │  Node 1   │     │  Node 2   │     │  Node N   │  ← ingest_only mode
   └─────┬─────┘     └─────┬─────┘     └─────┬─────┘
         │                 │                 │
         └─────────────────┼─────────────────┘
                           │
              ┌────────────┴────────────┐
              │                         │
       ┌──────▼──────┐          ┌───────▼───────┐
       │    Redis    │          │      S3       │
       │ (metadata)  │          │  (WAL+Segs)   │
       └──────┬──────┘          └───────┬───────┘
              │                         │
              └────────────┬────────────┘
                           │
         ┌─────────────────┼─────────────────┐
         │                 │                 │
         ▼                 ▼                 ▼
   ┌───────────┐     ┌───────────┐     ┌───────────┐
   │  Query    │     │  Query    │     │  Query    │  ← query_only mode
   │  Node 1   │     │  Node 2   │     │  Node M   │
   └───────────┘     └───────────┘     └───────────┘
         ▲                 ▲                 ▲
         │                 │                 │
         └─────────────────┴─────────────────┘
                     Load Balancer (HTTP)
```

### Key Components

| Component | Purpose |
|-----------|---------|
| **Ingest Nodes** | Receive OTLP traces, write to S3 hot WAL |
| **Query Nodes** | Handle HTTP queries, read from S3 |
| **Redis** | Coordinate WAL file metadata across nodes |
| **S3** | Store hot WAL files and cold segments |

## Prerequisites

### S3-Compatible Storage

Any S3-compatible object storage:
- AWS S3
- MinIO (self-hosted)
- Google Cloud Storage (S3 compatibility mode)
- DigitalOcean Spaces

### Redis

Redis 6.0+ for coordination:
- Stores WAL file metadata
- Enables scatter-gather queries
- No data persistence required (metadata only)

### Network Requirements

| Port | Protocol | Purpose |
|------|----------|---------|
| 4317 | gRPC | OTLP trace ingestion |
| 8080 | HTTP | Query API |
| 6379 | TCP | Redis coordination |
| 9000 | HTTP | S3 API |

## Configuration

### Node Modes

LMStore supports three node modes for flexible deployment:

#### Full Mode (Default)

Runs both OTLP receiver and HTTP API. Use for single-node deployments or development.

```bash
export LMQL_DISTRIBUTED_ENABLED=true
export LMQL_DISTRIBUTED_NODE_MODE=full
export LMQL_DISTRIBUTED_REDIS_URL=redis://localhost:6379
```

#### Ingest-Only Mode

Runs OTLP receiver only. No HTTP API. Use for dedicated ingest nodes.

```bash
export LMQL_DISTRIBUTED_ENABLED=true
export LMQL_DISTRIBUTED_NODE_MODE=ingest_only
export LMQL_DISTRIBUTED_REDIS_URL=redis://redis:6379
```

#### Query-Only Mode

Runs HTTP API only. No OTLP receiver. Use for dedicated query nodes.

```bash
export LMQL_DISTRIBUTED_ENABLED=true
export LMQL_DISTRIBUTED_NODE_MODE=query_only
export LMQL_DISTRIBUTED_REDIS_URL=redis://redis:6379
```

### Essential Configuration

```bash
# Enable distributed mode
export LMQL_DISTRIBUTED_ENABLED=true

# Redis for coordination
export LMQL_DISTRIBUTED_REDIS_URL=redis://redis:6379

# S3 storage (required)
export LMQL_STORAGE_BACKEND=s3
export LMQL_S3_ENDPOINT=https://s3.amazonaws.com
export LMQL_S3_BUCKET=lmql-traces
export LMQL_S3_REGION=us-west-2

# Node mode
export LMQL_DISTRIBUTED_NODE_MODE=full  # or ingest_only, query_only
```

### Performance Tuning

```bash
# WAL flush interval (lower = faster visibility, higher = better throughput)
export LMQL_DISTRIBUTED_WAL_FLUSH_INTERVAL=100ms

# Hot window (how long spans stay in hot WAL before compaction)
export LMQL_DISTRIBUTED_HOT_WINDOW=30s

# Enable/disable compaction
export LMQL_DISTRIBUTED_COMPACTION_ENABLED=true
export LMQL_DISTRIBUTED_COMPACTION_INTERVAL=10s
```

## Deployment Patterns

### Single Distributed Node

For testing distributed mode or small deployments:

```bash
# Start Redis
docker run -d --name redis -p 6379:6379 redis:7-alpine

# Start MinIO
docker run -d --name minio -p 9000:9000 \
  -e MINIO_ROOT_USER=minioadmin \
  -e MINIO_ROOT_PASSWORD=minioadmin \
  -e MINIO_DEFAULT_BUCKETS=lmql \
  bitnamilegacy/minio:2025.7.23-debian-12-r5

# Start LMQL in full mode
export LMQL_DISTRIBUTED_ENABLED=true
export LMQL_DISTRIBUTED_REDIS_URL=redis://localhost:6379
export LMQL_S3_ENDPOINT=http://localhost:9000
export LMQL_S3_BUCKET=lmql
export LMQL_S3_ACCESS_KEY=minioadmin
export LMQL_S3_SECRET_KEY=minioadmin
export LMQL_STORAGE_BACKEND=s3
lmstore server
```

### Multi-Node Cluster

See the Docker Compose example in [Configuration Reference](../reference/configuration.md#distributed-mode-docker-compose).

### Kubernetes

Basic Kubernetes deployment:

```yaml
apiVersion: apps/v1
kind: Deployment
metadata:
  name: lmql-ingest
spec:
  replicas: 3
  selector:
    matchLabels:
      app: lmql
      role: ingest
  template:
    metadata:
      labels:
        app: lmql
        role: ingest
    spec:
      containers:
      - name: lmql
        image: lmql/lmql:latest
        ports:
        - containerPort: 4317
        env:
        - name: LMQL_DISTRIBUTED_ENABLED
          value: "true"
        - name: LMQL_DISTRIBUTED_NODE_MODE
          value: "ingest_only"
        - name: LMQL_DISTRIBUTED_REDIS_URL
          value: "redis://redis:6379"
        # Add S3 configuration...
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: lmql-query
spec:
  replicas: 2
  selector:
    matchLabels:
      app: lmql
      role: query
  template:
    metadata:
      labels:
        app: lmql
        role: query
    spec:
      containers:
      - name: lmql
        image: lmql/lmql:latest
        ports:
        - containerPort: 8080
        env:
        - name: LMQL_DISTRIBUTED_ENABLED
          value: "true"
        - name: LMQL_DISTRIBUTED_NODE_MODE
          value: "query_only"
        - name: LMQL_DISTRIBUTED_REDIS_URL
          value: "redis://redis:6379"
        # Add S3 configuration...
```

## Scaling

### Scaling Ingest Capacity

Add more ingest-only nodes behind a load balancer:

1. Deploy additional ingest nodes with `node_mode=ingest_only`
2. Configure load balancer to distribute OTLP traffic
3. Each node writes independently to S3
4. Redis coordinates WAL file discovery

**Scaling triggers:**
- OTLP queue depth increasing
- Ingest latency exceeding SLO
- CPU utilization >80% on ingest nodes

### Scaling Query Capacity

Add more query-only nodes behind a load balancer:

1. Deploy additional query nodes with `node_mode=query_only`
2. Configure load balancer to distribute HTTP traffic
3. Each node reads from S3 independently
4. No coordination needed between query nodes

**Scaling triggers:**
- Query latency exceeding SLO
- Query queue depth increasing
- CPU utilization >80% on query nodes

## Monitoring

### Key Metrics

| Metric | Description | Alert Threshold |
|--------|-------------|-----------------|
| `lmql_spans_received_total` | Total spans ingested | - |
| `lmql_server_uptime_seconds` | Node uptime | <60s (restart loop) |
| `lmql_segments_total` | Total segments | - |
| `lmql_query_latency_seconds` | Query p95 latency | >5s |

### Health Endpoints

Check node health and mode:

```bash
# Query node health
curl http://query-node:8080/health
# {"status":"ok"}

# Query node status (includes node_mode)
curl http://query-node:8080/status
# {"status":"running","version":"0.2.1","node_mode":"query_only",...}
```

### Redis Monitoring

Monitor Redis for:
- Connection count from LMQL nodes
- Memory usage (should be minimal)
- Command latency

## Troubleshooting

### Spans Not Visible

1. Check ingest node logs for errors
2. Verify S3 connectivity: `aws s3 ls s3://bucket/hot-wal/`
3. Check Redis connectivity: `redis-cli ping`
4. Verify WAL flush interval (default 100ms)

### High Query Latency

1. Check query node CPU/memory
2. Verify S3 read latency
3. Consider adding more query nodes
4. Check for large time range queries

### Redis Connection Errors

1. Verify Redis is running: `redis-cli ping`
2. Check network connectivity between nodes and Redis
3. Verify Redis URL in configuration

### S3 Permission Errors

1. Verify S3 credentials
2. Check bucket policy allows read/write
3. For MinIO, ensure bucket exists

## Next Steps

- [Configuration Reference](../reference/configuration.md) - All configuration options
- [Architecture Overview](../architecture/overview.md) - System architecture details
- [Performance Tuning](../reference/performance.md) - Optimization guide
