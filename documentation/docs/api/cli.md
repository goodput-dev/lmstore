# CLI Reference

The `lmstore` command-line tool provides commands for running LMQL queries and managing the LMStore server.

## Command Categories

| Command | Component | Purpose |
|---------|-----------|---------|
| `lmstore query` | LMQL | Execute queries |
| `lmstore explain` | LMQL | Show query plan |
| `lmstore server` | LMStore | Start server |
| `lmstore admin` | LMStore | Server administration |

## Installation

```bash
cargo build --release
./target/release/lmstore --help
```

## Commands

### lmstore server

Start the LMStore server: HTTP query API, OTLP ingest (gRPC and HTTP) and Prometheus
metrics. Stops gracefully on SIGINT/SIGTERM.

```bash
lmstore server [OPTIONS]
```

**Options**

| Option | Description | Default |
|--------|-------------|---------|
| `-c, --config <FILE>` | Config file (TOML, or JSON); env `LMQL_CONFIG` | - |
| `-d, --data-dir <PATH>` | Data directory (WAL, indexes, local segments) | `~/.lmql/data` |
| `--http-address <ADDR>` | HTTP API listen address | `0.0.0.0:8080` |
| `--otlp-address <ADDR>` | OTLP gRPC listen address | `0.0.0.0:4317` |
| `--otlp-http-address <ADDR>` | OTLP/HTTP listen address (`""` disables) | `0.0.0.0:4318` |
| `--metrics-address <ADDR>` | Prometheus metrics listen address (`""` disables) | `0.0.0.0:9090` |
| `--api-key <KEY>` | Accepted API key (repeatable) | - |
| `--ingest-key <PROJECT=KEY>` | Accepted OTLP ingest key for PROJECT (repeatable) | - |
| `--no-auth` | Disable authentication of the API and OTLP ingest (development only) | - |

Flags override `LMQL_*` environment variables, which override the config
file; see [Configuration](../reference/configuration.md). Logging follows
`RUST_LOG` (default `info`). See [OTLP Ingestion](otlp-ingest.md) for the
receivers and ingest keys.

**Examples**

```bash
# Start with defaults and one API key
lmstore server --api-key dev-secret

# Custom addresses
lmstore server --http-address 0.0.0.0:9000 --otlp-address 0.0.0.0:4320 --api-key dev-secret

# From a config file, with debug logging
RUST_LOG=debug lmstore server --config config/example.toml
```

### lmstore query

Execute an LMQL query.

```bash
lmstore query [OPTIONS] <QUERY>
```

**Options**

| Option | Description | Default |
|--------|-------------|---------|
| `--format <FORMAT>` | Output format: `table`, `json`, `csv` | `table` |
| `--max-rows <N>` | Maximum rows to display | `100` |
| `--server <URL>` | Server URL | `http://localhost:8080` |

**Examples**

```bash
# Simple query
lmstore query "from spans() | limit 10"

# JSON output
lmstore query --format json "from spans() | limit 10"

# CSV output
lmstore query --format csv "from spans() | select span.name, span.duration_ms"

# Connect to remote server
lmstore query --server http://lmql.example.com:8080 "from spans() | limit 10"

# Multi-line query
lmstore query "
  from spans()
  | where span.start_time > ago(1h)
  | summarize count() by span.resource.service_name
  | sort count desc
"
```

## Output Formats

### Table (default)

```
┌──────────────────┬─────────────┬─────────┐
│ span.name        │ duration_ms │ service │
├──────────────────┼─────────────┼─────────┤
│ http.request     │ 125         │ api     │
│ db.query         │ 45          │ api     │
│ cache.get        │ 2           │ api     │
└──────────────────┴─────────────┴─────────┘
```

### JSON

```json
[
  {"span.name": "http.request", "duration_ms": 125, "service": "api"},
  {"span.name": "db.query", "duration_ms": 45, "service": "api"}
]
```

### CSV

```csv
span.name,duration_ms,service
http.request,125,api
db.query,45,api
```

## Environment Variables

| Variable | Description |
|----------|-------------|
| `LMQL_SERVER` | Default server URL |
| `LMQL_FORMAT` | Default output format |
| `LMQL_MAX_ROWS` | Default max rows |

```bash
export LMQL_SERVER=http://lmql.example.com:8080
export LMQL_FORMAT=json
lmstore query "from spans() | limit 10"
```

## Exit Codes

| Code | Description |
|------|-------------|
| `0` | Success |
| `1` | Query error (parse error, type error) |
| `2` | Connection error |
| `3` | Timeout |

## Shell Completion

Generate shell completions:

```bash
# Bash
lmstore completions bash > /etc/bash_completion.d/lmstore

# Zsh
lmstore completions zsh > ~/.zsh/completions/_lmql

# Fish
lmstore completions fish > ~/.config/fish/completions/lmql.fish
```

## Tips

### Query from File

```bash
lmstore query "$(cat query.lmql)"
```

### Pipe to jq

```bash
lmstore query --format json "from spans() | limit 10" | jq '.[].span.name'
```

### Watch Mode

```bash
watch -n 5 'lmstore query "from spans() | where span.start_time > ago(5m) | summarize count()"'
```
