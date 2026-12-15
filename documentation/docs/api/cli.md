# CLI Reference

The `lmstore` binary runs the server and works with its data.

## Commands

| Command | Purpose |
|---------|---------|
| `lmstore server` | Run the server: HTTP API and web UI, OTLP gRPC and OTLP/HTTP ingest, metrics |
| `lmstore query` | Run an LMQL query over a local data directory |
| `lmstore eval` | Score spans with Rhai scorers, locally or against a server |
| `lmstore connect` | Point a coding agent's OpenTelemetry export at LMStore |
| `lmstore storage` | Segment maintenance: list, verify, migrate, retention, compaction, project deletion |
| `lmstore index` | Index lookups |
| `lmstore admin` | Server and cluster status through the admin API |

`lmstore <command> --help` lists every option.

## Installation

```bash
cargo build --release -p lmql-cli                  # add --features ui for the web UI
./target/release/lmstore --help
```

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
| `--file-source-root <DIR>` | Directory whose files SQL `csv(...)`, `parquet(...)` and `vortex(...)` may read (repeatable); without it the server reads no files | - |
| `--admin-email <EMAIL>` | Create this server administrator on start if missing (password from `LMQL_AUTH_ADMIN_PASSWORD`), with an organization and project named `default` | - |
| `--allow-signup` | Let anyone create an account in the web UI | off |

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

# With a web UI administrator (binary built with --features ui)
LMQL_AUTH_ADMIN_PASSWORD='choose-a-long-one' lmstore server --admin-email you@example.com

# From a config file, with debug logging
RUST_LOG=debug lmstore server --config config/example.toml
```

### lmstore query

Run an LMQL query. `lmstore query` reads the data directory directly
(`~/.lmql/data` by default, the directory `lmstore server` writes); it does
not go through a server. To query a server, use `POST /query`
([REST API](rest-api.md)).

```bash
lmstore query [OPTIONS] <QUERY>
```

**Options**

| Option | Description | Default |
|--------|-------------|---------|
| `-d, --data-dir <PATH>` | Data directory | `~/.lmql/data` |
| `-f, --format <FORMAT>` | Output format: `table`, `json`, `csv` | `table` |
| `--max-rows <N>` | Maximum rows to display | `100` |
| `--explain` | Show the plan without running the query | - |
| `--profile` | Run the query with per-operator timings | - |
| `--estimate` | Estimate the query's cost without running it | - |

**Examples**

```bash
lmstore query "from spans() | limit 10"
lmstore query --format json "from spans() | limit 10"
lmstore query --format csv "from spans() | select span.name, span.duration_ms"
lmstore query --explain 'from spans() | where span.start_time > ago(1h) | summarize n = count() by span.name'
lmstore query "$(cat query.lmql)"
```

### lmstore eval

Run scorers over the spans of a query and print a score per span and a
summary per scorer. See [Scoring spans](../guides/scorers.md).

| Option | Description | Default |
|--------|-------------|---------|
| `-q, --query <LMQL>` | Spans to score | spans with a model, last 24 hours, at most 1000 |
| `-s, --scorers <PATH>` | Scorer file or directory of `*.rhai` files (repeatable) | - |
| `--only <NAME>` | Run only these scorers (repeatable) | all |
| `--no-builtin` | Leave out the built-in scorers | - |
| `--list` | List the scorers and exit | - |
| `-d, --data-dir <PATH>` | Data directory to query (ignored with `--server`) | `~/.lmql/data` |
| `--server <URL>` | Query a running server instead | - |
| `--api-key <KEY>` | API key for `--server`; env `LMSTORE_API_KEY` | - |
| `-p, --project <NAME>` | Project to query and to send scores to | - |
| `--emit <URL>` | Send scores to this OTLP/HTTP endpoint as `lmstore.score` events | - |
| `--ingest-key <KEY>` | Ingest key for `--emit`; env `LMSTORE_INGEST_KEY` | - |
| `-f, --format <FORMAT>` | `table` or `json` | `table` |
| `--max-rows <N>` | Score rows to print (the summary covers all) | `50` |

### lmstore connect

```bash
lmstore connect <harness> [--endpoint URL] [--key lms_ingest_...] \
  [--content off|prompts|full] [--traces] [--scope user|managed] [--write]
```

Prints the exact settings that send the agent's telemetry to LMStore. With
`--write`, it merges them into the agent's own config file (keeping every
other setting and a `.bak` copy) or writes an environment file under
`~/.config/lmstore/connect/` (mode 0600). Harnesses: `claude-code`,
`claude-agent-sdk`, `codex`, `gemini-cli`, `qwen-code`, `copilot-cli`,
`copilot-vscode`, `opencode`, `goose`, `cline`, `cursor`, `kiro`. Details per
harness are in [Coding agents](../guides/coding-agents.md).

`--endpoint` defaults to `http://localhost:4318` (`LMSTORE_OTLP_ENDPOINT`),
`--key` to `LMSTORE_INGEST_KEY`. Content export stays off unless `--content`
asks for it.

### lmstore storage

Maintenance commands. They run through a reachable server's admin API
(`--server`, env `LMQL_SERVER`, default `http://localhost:8080`, with
`--api-key` / `LMQL_API_KEY`), or directly on the data directory with
`--offline`.

| Subcommand | Purpose |
|------------|---------|
| `list` | List segments |
| `verify [--segment S]` | Verify segment integrity |
| `migrate [--dry-run] [--checksums]` | Rewrite legacy segments as format v2 |
| `retention ...` | Move old segments to the archive tier and delete expired ones |
| `gc-blobs` | Delete media blobs no segment references |
| `repair-indexes` | Finish or undo operations interrupted by a crash |
| `backfill-trace-index` | Index segments the trace index does not cover yet |
| `compact` | Merge small segments |
| `delete-project <PROJECT> [--dry-run]` | Delete all data of a project |

### lmstore admin

`status`, `list-workers`, `stats`, `config`, `drain-worker`, `ready`,
`scale-status` and `recommend`, each against `--server` (default
`http://localhost:8080`).
