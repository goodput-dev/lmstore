# LMStore Configuration

`lmstore server` takes its configuration from, in increasing priority:

1. built-in defaults,
2. a config file (`--config <file>` or `LMQL_CONFIG`; TOML, or JSON with a
   `.json` extension) — see [`config/example.toml`](https://github.com/goodput-dev/lmstore/blob/main/config/example.toml),
3. `LMQL_*` environment variables,
4. command-line flags.

Environment variables keep the `LMQL_` prefix from before the LMStore rename,
and the default paths (`~/.lmql/data`, `/var/lib/lmql/data` in the container
image) are unchanged, so existing deployments keep working.

## Command-Line Flags

```text
lmstore server [OPTIONS]

  -c, --config <CONFIG>                    Config file [env: LMQL_CONFIG]
  -d, --data-dir <DATA_DIR>                WAL, indexes and local segments
                                           [default: config file's storage.data_dir,
                                            else LMQL_STORAGE_DATA_DIR, else ~/.lmql/data]
      --http-address <ADDR>                HTTP API [default: 0.0.0.0:8080]
      --otlp-address <ADDR>                OTLP gRPC [default: 0.0.0.0:4317]
      --otlp-http-address <ADDR>           OTLP/HTTP ("" disables) [default: 0.0.0.0:4318]
      --metrics-address <ADDR>             Prometheus /metrics ("" disables) [default: 0.0.0.0:9090]
      --api-key <KEY>                      Accepted API key (repeatable)
      --ingest-key <PROJECT=KEY>           Accepted OTLP ingest key for PROJECT (repeatable)
      --no-auth                            Disable authentication of the API and OTLP (development only)
      --file-source-root <DIR>             Directory that csv()/parquet()/vortex() may read (repeatable; none: disabled)
```

Logging follows `RUST_LOG` (default `info` for the server).

## Environment Variables

Any setting of the config file can be set as `LMQL_<SECTION>_<KEY>`, matching
`[section] key = ...`. Lists are comma separated, durations use `ms`, `s`,
`m`, `h` or `d` (`250ms`, `10s`). The most common ones:

| Variable | Description | Default |
|----------|-------------|---------|
| `LMQL_SERVER_HTTP_ADDRESS` | HTTP API listen address | `0.0.0.0:8080` |
| `LMQL_SERVER_OTLP_ADDRESS` | OTLP gRPC listen address | `0.0.0.0:4317` |
| `LMQL_SERVER_OTLP_HTTP_ADDRESS` | OTLP/HTTP listen address (`""` disables) | `0.0.0.0:4318` |
| `LMQL_SERVER_METRICS_ADDRESS` | Prometheus metrics listen address (`""` disables) | `0.0.0.0:9090` |
| `LMQL_STORAGE_DATA_DIR` | WAL, indexes and (local backend) segments | `~/.lmql/data` |
| `LMQL_STORAGE_SEGMENT_FLUSH_INTERVAL` | How often pending spans are written to a segment | `10s` |
| `LMQL_INGEST_MAX_BATCH_SIZE` | Spans per segment before an early flush | `10000` |
| `LMQL_AUTH_ENABLED` | Authentication of the HTTP API and OTLP ingest | `true` |
| `LMQL_AUTH_API_KEYS` | Accepted API keys (plain or `sha256:<hex>`); also admin ingest keys | - |
| `LMQL_AUTH_INGEST_KEYS` | Project-scoped OTLP ingest keys (`project=key` or `project=sha256:<hex>`) | - |
| `LMQL_TLS_ENABLED` / `LMQL_TLS_CERT_PATH` / `LMQL_TLS_KEY_PATH` | TLS for HTTP and gRPC | `false` |
| `LMQL_MAINTENANCE_ENABLED` | Scheduled compaction, retention, GC | `true` |
| `LMQL_DISTRIBUTED_ENABLED` | Distributed mode (S3 + Redis) | `false` |
| `LMQL_DISTRIBUTED_REDIS_URL` | Redis URL for coordination | `redis://127.0.0.1:6379` |
| `LMQL_DISTRIBUTED_NODE_MODE` | `full`, `ingest_only` or `query_only` | `full` |

The storage backend has its own variables:

| Variable | Description | Default |
|----------|-------------|---------|
| `LMQL_STORAGE_BACKEND` | `local`, `s3` or `memory` | `local` |
| `LMQL_STORAGE_S3_BUCKET` (or `LMQL_S3_BUCKET`) | S3 bucket (required for `s3`) | - |
| `LMQL_STORAGE_S3_REGION` (or `LMQL_S3_REGION`) | S3 region | `us-east-1` |
| `LMQL_STORAGE_S3_ENDPOINT` (or `LMQL_S3_ENDPOINT`) | S3-compatible endpoint; `http://` allows plain HTTP | AWS |
| `LMQL_STORAGE_S3_ACCESS_KEY_ID` (or `LMQL_S3_ACCESS_KEY`, `AWS_ACCESS_KEY_ID`) | Access key | - |
| `LMQL_STORAGE_S3_SECRET_ACCESS_KEY` (or `LMQL_S3_SECRET_KEY`, `AWS_SECRET_ACCESS_KEY`) | Secret key | - |

## Storage Backends

### Local Filesystem

The default. Segments, WAL and indexes live in the data directory:

```bash
lmstore server --data-dir /var/lib/lmql/data --api-key dev-secret
```

### S3-Compatible Storage

Segments go to the bucket; the WAL and indexes stay in the data directory.

```bash
export LMQL_STORAGE_BACKEND=s3
export LMQL_STORAGE_S3_BUCKET=lmql-traces
export LMQL_STORAGE_S3_REGION=us-west-2
export AWS_ACCESS_KEY_ID=your-access-key
export AWS_SECRET_ACCESS_KEY=your-secret-key
lmstore server --api-key dev-secret
```

### MinIO (Local S3)

```bash
# Start MinIO with a bucket named "lmql"
docker run -d -p 9000:9000 -p 9001:9001 \
  -e MINIO_ROOT_USER=minioadmin \
  -e MINIO_ROOT_PASSWORD=minioadmin \
  -e MINIO_DEFAULT_BUCKETS=lmql \
  bitnamilegacy/minio:2025.7.23-debian-12-r5

export LMQL_STORAGE_BACKEND=s3
export LMQL_S3_ENDPOINT=http://localhost:9000
export LMQL_S3_BUCKET=lmql
export LMQL_S3_ACCESS_KEY=minioadmin
export LMQL_S3_SECRET_KEY=minioadmin
lmstore server --api-key dev-secret
```

`lmstore query` and the offline `lmstore storage` commands read the local data
directory only; with S3 storage, query through the HTTP API.

## Distributed Mode

For production deployments requiring horizontal scaling, LMStore supports a distributed architecture with:

- **Separate ingest and query nodes**: Scale reads and writes independently
- **Hot WAL on S3**: Sub-second query visibility for recently ingested spans
- **Redis coordination**: Lightweight metadata coordination between nodes

```bash
export LMQL_DISTRIBUTED_ENABLED=true
export LMQL_DISTRIBUTED_REDIS_URL=redis://localhost:6379
export LMQL_DISTRIBUTED_NODE_MODE=full   # or ingest_only, query_only

# S3 storage is required in distributed mode
export LMQL_STORAGE_BACKEND=s3
export LMQL_S3_ENDPOINT=http://localhost:9000
export LMQL_S3_BUCKET=lmql
export LMQL_S3_ACCESS_KEY=minioadmin
export LMQL_S3_SECRET_KEY=minioadmin

lmstore server --api-key dev-secret
```

See the [Distributed Deployment Guide](../guides/distributed-deployment.md) for full documentation.

## Next Steps

- [Quickstart](quickstart.md) - Run your first query
- [REST API](../api/rest-api.md) - API reference
- [Configuration Reference](../reference/configuration.md) - All configuration options
- [Distributed Deployment](../guides/distributed-deployment.md) - Horizontal scaling guide
