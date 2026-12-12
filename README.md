<div align="center">

# LMStore

**See what your models actually did: store every LLM and agent trace over OpenTelemetry, and ask it questions in LMQL.**

[![Test](https://github.com/goodput-dev/lmstore/actions/workflows/test.yml/badge.svg)](https://github.com/goodput-dev/lmstore/actions/workflows/test.yml)
[![Licence: Apache-2.0](https://img.shields.io/badge/licence-Apache--2.0-blue.svg)](LICENSE)
[![Docs](https://img.shields.io/badge/docs-lmstore.goodput.dev-c6ef3a.svg)](https://lmstore.goodput.dev)
[![Rust 1.95+](https://img.shields.io/badge/rust-1.95+-orange.svg)](https://www.rust-lang.org)

[Website](https://lmstore.goodput.dev) · [Docs](documentation/docs/index.md) · [Quickstart](#quickstart-in-60-seconds) · [Part of Goodput OSS](https://github.com/goodput-dev)

</div>

LMStore is an open-source trace store and query engine for AI observability. It ingests OpenTelemetry traces over OTLP gRPC, keeps them in columnar segments on local disk or object storage, and answers queries written in **LMQL**, its trace-native query language. LMQL reads left to right like a shell pipeline and knows what a trace is, so "an LLM call followed by a failed tool call within 10 seconds" is one `match` stage rather than a self-join.

<p align="center">
  <img src="docs/assets/hero.png" alt="Terminal: lmstore server starts and reports its HTTP API, OTLP gRPC and metrics listeners; a Python script sends 40 agent traces with OpenTelemetry GenAI spans over OTLP gRPC; lmstore query then runs an LMQL match query that finds traces where a chat span is followed within 10 seconds by a failed tool call, and prints a table of trace IDs, the chat model span and the failed execute_tool refund_order span with status 'error: upstream timeout'" width="860">
</p>

## Why LMStore

- **Answer "what happened in that agent run" in one query:** sequence (`->`, `within`) and parent/child patterns run per trace, and the spans they bind come back as columns.
- **Keep every token count you already emit:** GenAI semantic-convention attributes (`gen_ai.request.model`, `gen_ai.usage.*`) are plain fields you can filter, group and sum, and the common ones are pushed down into the segment scan.
- **Point your existing instrumentation at it:** any OpenTelemetry SDK or collector that exports OTLP over gRPC works unchanged; projects come from `service.namespace` or `service.name`.
- **Run it yourself:** one Rust binary, data on local disk or S3-compatible storage, and no hosted service in the loop.
- **See what a query will cost before it runs:** `--explain` and `POST /query/explain` show the plan, the time range and the predicates pushed into the scan.

## Quickstart in 60 seconds

Build from source (Rust 1.95+) and start the server with an API key for the HTTP API:

```bash
git clone https://github.com/goodput-dev/lmstore && cd lmstore
cargo build --release -p lmql-cli
./target/release/lmstore server --api-key dev-secret
```

It listens on **8080** (HTTP query API: `/query`, `/query/explain`, `/health`, `/status`, `/metrics`, `/admin/...`), **4317** (OTLP gRPC) and **9090** (Prometheus metrics), and stores data in `~/.lmql/data`. OTLP/HTTP on 4318 is not implemented yet: export over gRPC.

In a second terminal, send a test trace (Linux; elsewhere drop `--network host` and use `host.docker.internal:4317`):

```bash
docker run --rm --network host \
  ghcr.io/open-telemetry/opentelemetry-collector-contrib/telemetrygen:latest \
  traces --otlp-insecure --otlp-endpoint localhost:4317 --traces 1 --service quickstart-demo
```

Spans become queryable when the server writes them to a segment (every 10s by default). Query over HTTP, or read the data directory directly with the CLI:

```bash
curl -X POST http://localhost:8080/query \
  -H "Authorization: Bearer dev-secret" -H "Content-Type: application/json" \
  -d '{"query": "from spans() | where span.start_time > ago(1h) | limit 10"}'

./target/release/lmstore query 'from spans() | where span.start_time > ago(1h)
  | select span.name, span.service, span.duration_ms | limit 10'
```

For LLM traffic, send real GenAI spans instead: [`scripts/screenshots/genai_spans.py`](scripts/screenshots/genai_spans.py) uses the OpenTelemetry Python SDK to emit agent runs with `chat` and `execute_tool` spans. Then ask for tokens by model:

```lmql
from spans(project = "support")
| where span.attributes.gen_ai.operation.name = "chat"
| summarize
    calls = count(),
    input_tokens = sum(span.attributes.gen_ai.usage.input_tokens),
    output_tokens = sum(span.attributes.gen_ai.usage.output_tokens),
    p95_ms = p95(span.duration_ms)
  by span.attributes.gen_ai.request.model
```

<p align="center">
  <img src="docs/assets/tokens.png" alt="Terminal: lmstore query summarizing chat spans by gen_ai.request.model, returning calls, input_tokens, output_tokens and p95_ms for gpt-4o-mini, gpt-4o and claude-sonnet-4" width="760">
</p>

## LMQL at a glance

A query starts with `from spans()` or `from traces()` and passes rows through `|` stages. Fields are `span.`-prefixed: `span.name`, `span.status`, `span.duration_ms`, `span.start_time`, `span.service`, `span.attributes.<key>`, `span.resource.<key>`.

Failed tool calls in the last hour, slowest first:

```lmql
from spans(project = "support")
| where span.start_time > ago(1h) and span.status matches "^error"
| sort span.duration_ms desc
| select span.trace_id, span.name, span.status, span.duration_ms
| limit 20
```

Agent runs where a failed span sits directly under the agent span:

```lmql
from spans(project = "support")
| toTraces
| match {
    parent_of(span(span.name matches "^invoke_agent"), span(span.status matches "^error"))
  }
| limit 20
```

Compare two models' latency side by side:

```lmql
diff (
  from spans() | where span.attributes.gen_ai.request.model = "gpt-4o"
  | summarize p95_ms = p95(span.duration_ms) by span.service
) vs (
  from spans() | where span.attributes.gen_ai.request.model = "gpt-4o-mini"
  | summarize p95_ms = p95(span.duration_ms) by span.service
)
```

Every ```lmql block in this README, [`docs/language.md`](docs/language.md) and `documentation/docs/` is parsed in CI (`crates/lmql-query/tests/doc_examples.rs`). The [language reference](docs/language.md) covers the grammar, fields, functions and current limitations.

`--explain` (or `POST /query/explain`) shows the plan before you run it, including the time range and the predicates pushed into the segment scan:

<p align="center">
  <img src="docs/assets/explain.png" alt="Terminal: curl POST /query/explain for a query filtering the last hour and gen_ai.request.model = gpt-4o, piped to jq; the plan shows Aggregate over Filter over SpanScan with project=support, a time_range and pushdown of start_time and request_model in (gpt-4o)" width="860">
</p>

## Web UI

`lmstore server` can serve a web UI at `/ui/`: sign in, pick a project, browse traces as a waterfall, follow coding-agent sessions step by step, run LMQL in a console and see tokens and spend by model. It talks to the same `/query` API as the CLI and only reads the projects your account can see.

<p align="center">
  <img src="docs/assets/ui-trace.png" alt="LMStore web UI, trace view: stat tiles for duration, span count, tokens and errors above a waterfall of an invoke_agent span with two chat gpt-4o-mini calls and two tool calls, one of them failed and shown in red; a side panel shows the selected span's model, tokens and attributes" width="860">
</p>

<p align="center">
  <img src="docs/assets/ui-session.png" alt="LMStore web UI, session view: a coding-agent session with tiles for duration, 13 model calls, 13 tool decisions with one rejected, and tokens and cost, above a step table of user prompts, API requests with model, tokens, duration and cost, and tool decisions such as Read accept and Bash accept" width="430">
  <img src="docs/assets/ui-spend.png" alt="LMStore web UI, spend view: tiles for model calls, input and output tokens and reported cost, bar lists of tokens by model and cost by model, and a table by model and source" width="430">
</p>

More: [traces](docs/assets/ui-traces.png), [LMQL console](docs/assets/ui-query.png), [projects and keys](docs/assets/ui-projects.png).

The UI is a Vue app in [`ui/`](ui/), embedded into the binary with the `ui` feature:

```bash
npm --prefix ui ci && npm --prefix ui run build
cargo build --release -p lmql-cli --features ui
LMQL_AUTH_ADMIN_EMAIL=you@example.com LMQL_AUTH_ADMIN_PASSWORD='choose-a-password' \
  ./target/release/lmstore server      # then open http://localhost:8080/ui/
```

Without the feature, `/ui/` explains how to build it. Accounts, projects and keys are described in [Accounts and keys](documentation/docs/api/accounts.md).

## Features

| Area | What exists today |
|---|---|
| **Ingest** | OTLP gRPC (`:4317`) with a write-ahead log; project from `service.namespace`, `lmql.project` or `service.name` (or the `x-lmql-project` header) |
| **SDK compatibility** | Langfuse (OpenTelemetry and batch ingestion) and LangSmith (runs API) SDKs send to LMStore with only a host and key change ([guide](documentation/docs/api/sdk-compat.md)) |
| **Query language** | `where`, `select`, `summarize ... by` (`count`, `count(distinct)`, `sum`, `avg`, `min`, `max`, `p50`/`p90`/`p95`/`p99`), `sort`, `limit`, `toTraces`, `match` with `->`/`within`, `not`, `parent_of`/`child_of`/`ancestor_of`/`descendant_of`, `let` + `exists`, `window tumble/hop`, `diff ... vs ...`, regex (`matches`) and full-text (`match`); SQL `SELECT` is also accepted |
| **Web UI** | Traces and waterfall, coding-agent sessions, LMQL console, tokens and spend, projects and keys (`--features ui`) |
| **VS Code** | [Extension](extensions/vscode/) with recent traces and agent sessions, and one command to send GitHub Copilot and Cline telemetry to LMStore |
| **Scorers** | `lmstore eval` runs Rhai scorers (length, relevance, safety, coherence, errors, latency, or your own) over a query's spans and can store the scores as `lmstore.score` events ([guide](documentation/docs/guides/scorers.md)) |
| **Query surfaces** | HTTP `POST /query` and `/query/explain` with API-key auth; `lmstore query` with `--explain`, `--profile`, `--estimate` and table, JSON or CSV output |
| **Storage** | Vortex columnar segments with per-range checksums, scan pushdown (time, project, name, service, status, kind, GenAI model and token columns, attributes), local disk or S3-compatible object storage, hot/archive tiers and retention |
| **Indexes** | Trace index, time buckets, numeric range and full-text (Tantivy) indexes |
| **Operations** | Prometheus metrics, `/health` and `/status`, admin API, scheduled compaction, index repair, retention and blob GC; `lmstore storage verify / migrate / compact / delete-project ...` |
| **Configuration** | TOML file (`--config`, see [`config/example.toml`](config/example.toml)), `LMQL_*` environment variables, flags |

## Roadmap

- Telemetry from coding agents (Claude Code, Codex, Gemini CLI, Copilot, …): one-command connection, OTLP logs and metrics, one schema across harnesses ([design](docs/design/coding-harness-telemetry.md))
- OTLP over HTTP (port 4318)
- Evals, datasets and experiments on top of stored traces: scores in the web UI, datasets built from queries, and experiment comparisons (scorers exist: `lmstore eval`)
- `sort` and `where` over aggregated rows, and null-safe comparisons on missing attributes ([known limitations](docs/language.md#11-known-limitations))

Longer notes: [docs/roadmap.md](docs/roadmap.md).

## How it fits

LMStore is part of Goodput OSS. Each tool stands on its own; they work best together.

| tool | what it does | site |
|---|---|---|
| **[ultrallm](https://github.com/goodput-dev/ultrallm)** | Run every LLM provider behind one gateway your security team will approve: OpenAI-compatible, virtual keys, budgets, caching, guardrails, tamper-evident audit and signed builds. | [ultrallm.goodput.dev](https://ultrallm.goodput.dev) |
| **LMStore** (this repo) | See what your models actually did: store every trace over OTLP and query it with **LMQL**, a query language built for LLM traces. | [lmstore.goodput.dev](https://lmstore.goodput.dev) |
| **[simllm](https://github.com/goodput-dev/simllm)** | Test your LLM stack without paying for tokens: a synthetic provider with realistic streaming, latency, refusals and errors, fully offline. | [simllm.goodput.dev](https://simllm.goodput.dev) |
| **[lmdistill](https://github.com/goodput-dev/lmdistill)** | Research automated distillation end to end: find the workloads worth distilling, generate data from a teacher, train a student and check it before it ships. | [lmdistill.goodput.dev](https://lmdistill.goodput.dev) |
| **[route-switch](https://github.com/goodput-dev/route-switch)** | Route across providers and let prompts improve themselves: an OpenAI-compatible router with MIPROv2 prompt optimisation and per-route analytics. | [route-switch.goodput.dev](https://route-switch.goodput.dev) |
| **[goodput](https://github.com/goodput-dev/goodput)** | Drive Goodput from your terminal or scripts: workloads, receipts, guards, estimates and chat. | [docs.goodput.dev](https://docs.goodput.dev) |

LMStore is where the suite's traces land: point ultrallm's or route-switch's OpenTelemetry export at its OTLP port, use simllm as an offline upstream to generate traffic in tests, and query the stored runs to pick the workloads lmdistill should work on.

## Docs and configuration

- **Getting started:** [installation](documentation/docs/getting-started/installation.md), [quickstart](documentation/docs/getting-started/quickstart.md), [configuration](documentation/docs/getting-started/configuration.md) (config file and `LMQL_*` variables).
- **LMQL:** [language reference](docs/language.md), [guides](documentation/docs/guides/), [use cases](documentation/docs/use-cases/index.md).
- **APIs:** [REST API](documentation/docs/api/rest-api.md), [CLI](documentation/docs/api/cli.md), [OTLP ingest](documentation/docs/api/otlp-ingest.md), [Langfuse and LangSmith SDKs](documentation/docs/api/sdk-compat.md).
- **Internals:** [architecture](docs/architecture.md), [segment format v2](docs/segment-format-v2.md), [performance](docs/performance.md).

The docs site sources are in [`documentation/`](documentation/) (MkDocs), published at [lmstore.goodput.dev](https://lmstore.goodput.dev).

## Development

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

`scripts/screenshots/run.sh` regenerates the images in `docs/assets/` from a real server, real OTLP spans and real queries (it needs `uv`, `jq` and a headless Chromium). `scripts/screenshots/ui_shots.py` captures the web UI from a running server; `agent_events.py` sends sample coding-agent sessions for it.

The web UI has its own checks:

```bash
cd ui && npm ci && npm run typecheck && npm test && npm run build
```

## Contributing, security, licence

Issues and pull requests are welcome; run the three commands above before opening one. Report security problems privately through GitHub's "Report a vulnerability", not in a public issue.

[Apache-2.0](LICENSE). Copyright 2026 Goodput.
