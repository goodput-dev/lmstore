# Troubleshooting Guide

## Common Issues

### Server Won't Start

**Symptom:** Server fails to start with configuration error.

**Check:**
```bash
# Start in the foreground: configuration errors (invalid TOML, bad LMQL_*
# values, ports in use) are reported before it serves
RUST_LOG=info lmstore server --config config.toml

# Check file permissions
ls -la /var/lib/lmql/data
```

**Solutions:**
- Ensure data directory exists and is writable
- Verify TOML syntax in config file
- Check port availability (8080, 4317, 9090)

### Redis Connection Failed

**Symptom:** "Failed to connect to Redis" error in distributed mode.

**Check:**
```bash
# Test Redis connectivity
redis-cli -u redis://redis:6379 ping
```

**Solutions:**
- Verify Redis URL format: `redis://host:port`
- Check network connectivity between nodes
- Ensure Redis is running and accessible

### S3 Connection Failed

**Symptom:** Storage operations fail with S3 errors.

**Check:**
```bash
# Test AWS credentials
aws s3 ls s3://your-bucket/

# Check MinIO connectivity
curl http://minio:9000/minio/health/live
```

**Solutions:**
- Verify S3 credentials (AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY)
- Check bucket exists and is accessible
- For MinIO, ensure endpoint URL is correct

### High Memory Usage

**Symptom:** Process memory grows continuously.

**Check:**
```bash
# Monitor memory
curl http://localhost:8080/admin/stats | jq '.storage'

# Check segment count
curl http://localhost:8080/admin/stats | jq '.storage.segment_count'
```

**Solutions:**
- Enable compaction in distributed mode
- Increase segment flush interval
- Add more query workers to distribute load
- Consider upgrading to Stage 2 (multi-node)

### Slow Queries

**Symptom:** Queries take longer than expected.

**Check:**
```bash
# Profile a query
lmstore query --profile "traces | where duration > 1s | take 10"

# Check index hit ratio
curl http://localhost:8080/admin/stats | jq '.index.hit_ratio'
```

**Solutions:**
- Add time range filters to queries
- Ensure indexes are warmed up
- Add query workers for parallel execution
- Consider query optimization (see EXPLAIN output)

### Ingest Queue Backlog

**Symptom:** Spans not appearing in queries, queue depth high.

**Check:**
```bash
# Check ingest stats
curl http://localhost:8080/admin/stats | jq '.ingest'

# Check scale status
lmstore admin scale-status
```

**Solutions:**
- Add ingest workers
- Increase channel buffer size
- Check for validation errors (rejected spans)
- Verify OTLP endpoint is receiving data

### WAL Recovery Failed

**Symptom:** "WAL recovery failed" error on startup.

**Check:**
```bash
# Check WAL directory
ls -la /var/lib/lmql/data/wal/

# Check disk space
df -h /var/lib/lmql/data
```

**Solutions:**
- Ensure sufficient disk space
- Check file permissions
- For distributed mode, WAL is in S3 (no local recovery needed)

## Diagnostic Commands

### Health Check

```bash
# Basic health
curl http://localhost:8080/health

# Detailed status
curl http://localhost:8080/admin/status | jq
```

### Statistics

```bash
# All stats
curl http://localhost:8080/admin/stats | jq

# Specific sections
curl http://localhost:8080/admin/stats | jq '.ingest'
curl http://localhost:8080/admin/stats | jq '.query'
curl http://localhost:8080/admin/stats | jq '.index'
```

### Configuration

```bash
# View active configuration
curl http://localhost:8080/admin/config | jq
```

### Workers (Distributed Mode)

```bash
# List workers
lmstore admin list-workers --server http://coordinator:8080

# Check specific worker
lmstore admin ready --server http://worker:8080
```

## Logs

### Enable Debug Logging

```bash
# Set log level
export RUST_LOG=lmql=debug

# Or in config
[logging]
level = "debug"
```

### Important Log Messages

| Message | Meaning | Action |
|---------|---------|--------|
| "Connected to Redis" | Coordination ready | None |
| "WAL recovery complete" | Server ready | None |
| "Segment flush failed" | Storage issue | Check disk/S3 |
| "Heartbeat failed" | Redis issue | Check connectivity |
| "Span validation failed" | Invalid data | Check OTLP client |

### Log Locations

- Systemd: `journalctl -u lmstore-server`
- Docker: `docker logs <container>`
- File: Check `logging.file` config

## Recovery Procedures

### Recover from Corrupted Segment

```bash
# List segments
lmstore storage list --data-dir /var/lib/lmql/data

# Verify segment
lmstore storage verify --segment segment_id

# If corrupted, remove from manifest (requires manual intervention)
```

### Reset Index

```bash
# Stop server
systemctl stop lmstore-server

# Remove index files (will rebuild on start)
rm -rf /var/lib/lmql/data/indexes/*

# Start server
systemctl start lmstore-server
```

### Full Data Recovery (Distributed Mode)

In distributed mode, all data is in S3:

```bash
# Stop all workers
# Delete local data directories
rm -rf /var/lib/lmql/data/*

# Restart workers - they will sync from S3
systemctl start lmstore-server
```

## Performance Tuning

### Memory

```toml
[ingest]
channel_buffer_size = 10000  # Increase for high ingest
max_batch_size = 5000        # Batch size for segment writes
```

### Query

```toml
[query]
max_concurrent_queries = 10  # Per worker
query_timeout = "60s"
```

### Storage

```toml
[storage]
max_segment_size_bytes = 134217728  # 128MB
segment_flush_interval = "5m"
```

### Distributed

```toml
[distributed]
wal_flush_interval = "1s"    # Trade-off: latency vs durability
hot_window = "30s"           # Time for hot WAL queries
compaction_interval = "5m"   # How often to compact
```

## Getting Help

If you're still experiencing issues:

1. Check the [GitHub Issues](https://github.com/anthropics/lmql/issues)
2. Enable debug logging and collect relevant logs
3. Include configuration (sanitize secrets)
4. Describe the expected vs actual behavior
5. Provide reproduction steps if possible
