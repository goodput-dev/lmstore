# Rolling Restarts

LMQL supports zero-downtime deployments through worker draining.

## How Draining Works

1. **Initiate Drain** - Server stops accepting new connections
2. **Readiness Probe Returns 503** - Load balancer stops routing to this worker
3. **Complete In-Flight Requests** - Existing requests continue to completion
4. **Safe Shutdown** - Server can be safely stopped

```
                    ┌─────────────┐
                    │   Active    │
                    └──────┬──────┘
                           │
                  POST /admin/drain
                           │
                    ┌──────▼──────┐
                    │  Draining   │
                    │             │
                    │ ready=false │
                    │ in-flight>0 │
                    └──────┬──────┘
                           │
               in-flight=0 or timeout
                           │
                    ┌──────▼──────┐
                    │   Drained   │
                    │             │
                    │ safe to     │
                    │ shutdown    │
                    └─────────────┘
```

## CLI Commands

### Drain a Worker

```bash
# Drain with 60 second timeout, wait for completion
lmstore admin drain-worker --server http://localhost:8080 --timeout 60 --wait
```

Options:
- `--server` - Worker URL (default: http://localhost:8080)
- `--timeout` - Seconds to wait for in-flight requests (default: 60)
- `--wait` - Block until drain completes

### Check Readiness

```bash
# Check if worker is ready
lmstore admin ready --server http://localhost:8080
```

Returns exit code 0 if ready, 1 if draining/drained.

## API Endpoints

### GET /admin/ready

Returns worker readiness for load balancer health checks.

**Response (ready):**
```json
{
  "ready": true,
  "state": "active",
  "in_flight": 5
}
```
Status: 200 OK

**Response (draining):**
```json
{
  "ready": false,
  "state": "draining",
  "in_flight": 3
}
```
Status: 503 Service Unavailable

### POST /admin/drain

Initiates worker draining.

**Request:**
```json
{
  "timeout_secs": 60,
  "wait": true
}
```

**Response (wait=false):**
```json
{
  "success": true,
  "state": "draining",
  "message": "Drain initiated with 60s timeout",
  "in_flight_at_start": 10
}
```
Status: 202 Accepted

**Response (wait=true):**
```json
{
  "success": true,
  "state": "drained",
  "message": "Drain completed",
  "in_flight_at_start": 10,
  "result": {
    "in_flight_completed": 10,
    "in_flight_timed_out": 0,
    "drain_duration_ms": 5230
  }
}
```
Status: 200 OK

## Rolling Restart Procedure

### Single Worker

```bash
#!/bin/bash
WORKER_URL="http://localhost:8080"

# 1. Drain the worker
echo "Draining worker..."
lmstore admin drain-worker --server "$WORKER_URL" --timeout 60 --wait

# 2. Verify drained
if ! lmstore admin ready --server "$WORKER_URL" 2>/dev/null; then
  echo "Worker drained successfully"
else
  echo "Warning: Worker still ready"
  exit 1
fi

# 3. Restart the worker
echo "Restarting..."
systemctl restart lmstore-server

# 4. Wait for ready
echo "Waiting for ready..."
for i in {1..30}; do
  if lmstore admin ready --server "$WORKER_URL" 2>/dev/null; then
    echo "Worker ready"
    exit 0
  fi
  sleep 1
done

echo "Timeout waiting for ready"
exit 1
```

### Multiple Workers

```bash
#!/bin/bash
WORKERS=(
  "http://worker1:8080"
  "http://worker2:8080"
  "http://worker3:8080"
)

for worker in "${WORKERS[@]}"; do
  echo "Rolling restart: $worker"

  # Drain
  lmstore admin drain-worker --server "$worker" --timeout 60 --wait

  # Restart (assumes SSH access)
  ssh "$worker" "systemctl restart lmstore-server"

  # Wait for ready
  for i in {1..30}; do
    if lmstore admin ready --server "$worker" 2>/dev/null; then
      echo "$worker is ready"
      break
    fi
    sleep 1
  done
done

echo "Rolling restart complete"
```

## Kubernetes Integration

### Pod Disruption Budget

```yaml
apiVersion: policy/v1
kind: PodDisruptionBudget
metadata:
  name: lmql-pdb
spec:
  minAvailable: 2
  selector:
    matchLabels:
      app: lmql
```

### PreStop Hook

```yaml
spec:
  containers:
  - name: lmql
    lifecycle:
      preStop:
        exec:
          command:
          - /bin/sh
          - -c
          - |
            curl -X POST http://localhost:8080/admin/drain \
              -H "Content-Type: application/json" \
              -d '{"timeout_secs": 30, "wait": true}'
```

### Readiness Probe

```yaml
readinessProbe:
  httpGet:
    path: /admin/ready
    port: 8080
  initialDelaySeconds: 5
  periodSeconds: 5
  failureThreshold: 1
```

## Drain Timeout Considerations

The drain timeout should be set based on your workload:

| Workload Type | Recommended Timeout |
|---------------|---------------------|
| Fast queries (< 1s) | 30 seconds |
| Medium queries (1-10s) | 60 seconds |
| Long queries (> 10s) | 120+ seconds |

If requests consistently timeout during drain:
1. Increase the timeout
2. Check for stuck queries
3. Consider query cancellation (future feature)

## Monitoring During Rolling Restart

Key metrics to watch:
- `lmql_query_in_flight` - Should decrease to 0 during drain
- HTTP 503 responses - Expected during drain
- Request latency - Should remain stable
- Error rate - Should not spike

## Troubleshooting

### Drain Stuck with In-Flight Requests

```bash
# Check what's in flight
curl http://localhost:8080/admin/stats | jq '.query.in_flight'

# Force timeout (be careful - may interrupt queries)
lmstore admin drain-worker --server http://localhost:8080 --timeout 5 --wait
```

### Worker Not Becoming Ready

```bash
# Check server logs
journalctl -u lmstore-server -f

# Check health endpoint
curl http://localhost:8080/health

# Check Redis connectivity (distributed mode)
redis-cli ping
```

## Next Steps

- [Troubleshooting](troubleshooting.md) - Common issues and solutions
- [Deployment](deployment.md) - Deployment options
