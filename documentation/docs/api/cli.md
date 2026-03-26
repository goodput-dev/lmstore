# CLI Reference

The `lmql` command-line tool provides commands for running LMQL queries and managing the LMStore server.

## Command Categories

| Command | Component | Purpose |
|---------|-----------|---------|
| `lmql query` | LMQL | Execute queries |
| `lmql explain` | LMQL | Show query plan |
| `lmql server` | LMStore | Start server |
| `lmql admin` | LMStore | Server administration |

## Installation

```bash
cargo build --release
./target/release/lmql --help
```

## Commands

### lmql server

Start the LMStore server.

```bash
lmql server [OPTIONS]
```

**Options**

| Option | Description | Default |
|--------|-------------|---------|
| `--http-port <PORT>` | HTTP API port | `8080` |
| `--otlp-grpc-port <PORT>` | OTLP gRPC port | `4317` |
| `--otlp-http-port <PORT>` | OTLP HTTP port | `4318` |
| `--data-dir <PATH>` | Data directory | `./data` |
| `-v, --verbose` | Enable verbose logging | - |

**Examples**

```bash
# Start with defaults
lmql server

# Custom ports
lmql server --http-port 9000 --otlp-grpc-port 4320

# With verbose logging
lmql server -v
```

### lmql query

Execute an LMQL query.

```bash
lmql query [OPTIONS] <QUERY>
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
lmql query "from spans() | limit 10"

# JSON output
lmql query --format json "from spans() | limit 10"

# CSV output
lmql query --format csv "from spans() | select span.name, span.duration_ms"

# Connect to remote server
lmql query --server http://lmql.example.com:8080 "from spans() | limit 10"

# Multi-line query
lmql query "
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
lmql query "from spans() | limit 10"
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
lmql completions bash > /etc/bash_completion.d/lmql

# Zsh
lmql completions zsh > ~/.zsh/completions/_lmql

# Fish
lmql completions fish > ~/.config/fish/completions/lmql.fish
```

## Tips

### Query from File

```bash
lmql query "$(cat query.lmql)"
```

### Pipe to jq

```bash
lmql query --format json "from spans() | limit 10" | jq '.[].span.name'
```

### Watch Mode

```bash
watch -n 5 'lmql query "from spans() | where span.start_time > ago(5m) | summarize count()"'
```
