# Scaling Guide

## Scale Stages

LMQL uses a staged approach to scaling:

| Stage | Description | Typical Scale |
|-------|-------------|---------------|
| 0 | Single-node local | < 100K spans/day |
| 1 | Single-node S3 | < 1M spans/day |
| 2 | Multi-node | < 100M spans/day |
| 3 | Sharded | > 100M spans/day |

## Monitoring Scale Triggers

LMQL monitors three key metrics to determine when scaling is needed:

| Trigger | Threshold | Description |
|---------|-----------|-------------|
| Memory Usage | 80% | Process memory utilization |
| Query Latency P95 | 5000ms | 95th percentile query time |
| Ingest Queue | 1000 | Pending spans in queue |

### Checking Scale Status

```bash
# Get current scale status
lmstore admin scale-status --server http://localhost:8080
```

Output example:
```
LMQL Scale Status
=================

Current Stage: stage0
Assessment:    [OK] stable

Summary: System is operating within normal parameters.

Current Metrics:
  Memory Usage:     45.2%
  Query P95:        1200ms
  Ingest Queue:     50

Trigger Status:
┌─────────────────────┬────────┬─────────┬───────────┬────────────────┐
│ Trigger             │ State  │ Current │ Threshold │ % of Threshold │
├─────────────────────┼────────┼─────────┼───────────┼────────────────┤
│ memory_usage        │ OK     │ 0.5     │ 0.8       │ 56.5%          │
│ query_latency_p95   │ OK     │ 1200.0  │ 5000.0    │ 24.0%          │
│ ingest_queue_depth  │ OK     │ 50.0    │ 1000.0    │ 5.0%           │
└─────────────────────┴────────┴─────────┴───────────┴────────────────┘
```

## Getting Recommendations

```bash
# Get scaling recommendations
lmstore admin recommend --server http://localhost:8080 --detailed
```

Output example:
```
LMQL Scaling Recommendations
============================

Current Assessment: scale_up_recommended
Recommendations:    2

1. Memory usage at 95% of threshold. Current: 4.0GB
   Priority: medium
   Impact:   Increase memory from 4.0GB to 6.0GB to handle current load.

   Commands:
     # Increase memory allocation to 6GB
     # For Kubernetes: kubectl set resources deployment/lmql --limits=memory=...
     # For Docker: docker update --memory=... container

2. Current single-node local setup is reaching capacity.
   Priority: medium
   Impact:   Stage 1 provides durable storage and prepares for multi-node deployment.

   Commands:
     # Configure S3 backend for durable storage
     export LMQL_STORAGE_BACKEND=s3
     export LMQL_S3_BUCKET=your-bucket
     export LMQL_S3_REGION=us-east-1
     lmstore server --config config.toml
```

## Stage Transitions

### Stage 0 → Stage 1 (Add S3 Storage)

When to transition:
- Memory usage consistently > 70%
- Need durable storage
- Planning for multi-node deployment

Steps:
1. Set up S3-compatible storage
2. Update configuration to use S3 backend
3. Restart server

```bash
# Update config
cat >> config.toml << EOF
[storage.backend]
type = "S3"
bucket = "lmql-data"
region = "us-east-1"
EOF

# Restart
lmstore server --config config.toml
```

### Stage 1 → Stage 2 (Add Workers)

When to transition:
- Single node at capacity
- Need horizontal scaling
- Require high availability

Steps:
1. Deploy Redis for coordination
2. Start coordinator node
3. Add ingest and query workers

```bash
# Shared settings (plus S3 storage: LMQL_STORAGE_BACKEND=s3, LMQL_S3_BUCKET, ...)
export LMQL_DISTRIBUTED_ENABLED=true
export LMQL_DISTRIBUTED_REDIS_URL=redis://redis:6379

# Start coordinator
LMQL_DISTRIBUTED_NODE_MODE=full lmstore server

# Add ingest workers
LMQL_DISTRIBUTED_NODE_MODE=ingest_only lmstore server

# Add query workers
LMQL_DISTRIBUTED_NODE_MODE=query_only lmstore server
```

### Adding Workers

**Add Ingest Worker:**
```bash
LMQL_DISTRIBUTED_ENABLED=true \
LMQL_DISTRIBUTED_NODE_MODE=ingest_only \
LMQL_DISTRIBUTED_REDIS_URL=redis://redis:6379 \
LMQL_STORAGE_BACKEND=s3 LMQL_S3_BUCKET=lmql-data \
  lmstore server
```

**Add Query Worker:**
```bash
LMQL_DISTRIBUTED_ENABLED=true \
LMQL_DISTRIBUTED_NODE_MODE=query_only \
LMQL_DISTRIBUTED_REDIS_URL=redis://redis:6379 \
LMQL_STORAGE_BACKEND=s3 LMQL_S3_BUCKET=lmql-data \
  lmstore server
```

### Removing Workers

Use the drain procedure for graceful removal:

```bash
# 1. Drain the worker
lmstore admin drain-worker --server http://worker:8080 --timeout 60 --wait

# 2. Verify ready returns 503
curl http://worker:8080/admin/ready
# Should return 503 Service Unavailable

# 3. Stop the worker
kill $WORKER_PID
```

## Capacity Planning

### Memory Requirements

| Workload | Memory per Node |
|----------|-----------------|
| Light (< 100K spans/day) | 2 GB |
| Moderate (< 1M spans/day) | 4 GB |
| Heavy (< 10M spans/day) | 8 GB |
| Very Heavy (> 10M spans/day) | 16+ GB |

### Storage Requirements

Estimate: ~200 bytes per span (compressed)

| Spans/Day | Daily Storage | 30-Day Retention |
|-----------|---------------|------------------|
| 100K | ~20 MB | ~600 MB |
| 1M | ~200 MB | ~6 GB |
| 10M | ~2 GB | ~60 GB |
| 100M | ~20 GB | ~600 GB |

### Worker Counts

**Ingest Workers:**
- 1 worker per 10M spans/day (sustained)
- Consider peak load (typically 2-3x average)

**Query Workers:**
- 1 worker per 100 concurrent queries
- Consider query complexity

## Auto-Scaling Integration

### Kubernetes HPA Example

```yaml
apiVersion: autoscaling/v2
kind: HorizontalPodAutoscaler
metadata:
  name: lmql-query-workers
spec:
  scaleTargetRef:
    apiVersion: apps/v1
    kind: Deployment
    name: lmql-query-worker
  minReplicas: 2
  maxReplicas: 10
  metrics:
  - type: Pods
    pods:
      metric:
        name: lmql_query_in_flight
      target:
        type: AverageValue
        averageValue: 10
```

### Prometheus Alerting Rules

```yaml
groups:
- name: lmql-scaling
  rules:
  - alert: LMQLHighMemory
    expr: process_resident_memory_bytes / process_virtual_memory_bytes > 0.8
    for: 5m
    labels:
      severity: warning
    annotations:
      summary: "LMQL memory usage above 80%"
      description: "Consider scaling up memory or adding workers"

  - alert: LMQLHighQueryLatency
    expr: histogram_quantile(0.95, rate(lmql_query_duration_seconds_bucket[5m])) > 5
    for: 5m
    labels:
      severity: warning
    annotations:
      summary: "LMQL query P95 latency above 5s"
      description: "Consider adding query workers"
```

## Next Steps

- [Rolling Restarts](rolling-restarts.md) - Zero-downtime deployments
- [Troubleshooting](troubleshooting.md) - Common issues and solutions
