<div align="center">

# LMStore

**See what your models and coding agents actually did: store every LLM trace, agent event and token count over OpenTelemetry, browse it in a web UI, and ask it questions in LMQL.**

[![Test](https://github.com/goodput-dev/lmstore/actions/workflows/test.yml/badge.svg)](https://github.com/goodput-dev/lmstore/actions/workflows/test.yml)
[![Licence: Apache-2.0](https://img.shields.io/badge/licence-Apache--2.0-blue.svg)](LICENSE)
[![Docs](https://img.shields.io/badge/docs-lmstore.goodput.dev-c6ef3a.svg)](https://lmstore.goodput.dev)
[![Rust 1.95+](https://img.shields.io/badge/rust-1.95+-orange.svg)](https://www.rust-lang.org)

[Website](https://lmstore.goodput.dev) · [Docs](documentation/docs/index.md) · [Quickstart](#quickstart-in-60-seconds) · [Part of Goodput OSS](https://github.com/goodput-dev)

</div>

LMStore is an open-source trace store for AI observability. It takes OpenTelemetry traces, logs and metrics over OTLP gRPC and OTLP/HTTP, and the Langfuse and LangSmith SDKs' own APIs. It keeps them in columnar segments on local disk or object storage, per project, behind accounts and keys. You read them in a web UI, from VS Code, or with **LMQL**, a query language that knows what a trace is: "an LLM call followed by a failed tool call within 10 seconds" is one `match` stage, not a self-join.

<p align="center">
  <img src="docs/assets/ui-trace.png" alt="LMStore web UI, trace view of an invoke_agent support-bot run: stat tiles for duration, 5 spans, tokens in and out and 1 error above a waterfall of two chat gpt-4o-mini calls and two execute_tool calls, the failed refund_order call shown in red; a side panel shows the selected chat span's model, tokens and GenAI attributes" width="860">
</p>

## Why LMStore

- **Answer "what happened in that agent run" in one query:** sequence (`->`, `within`) and parent/child patterns run per trace, and the spans they bind come back as columns.
- **See what your coding agents cost:** Claude Code's events and metrics land as queryable rows, with sessions, tokens, cache reads, cost and rejected tool decisions in the UI.
- **Keep the instrumentation you have:** any OpenTelemetry SDK or collector works unchanged, and Langfuse or LangSmith SDKs need only a new host and key.
- **Give each team its own project:** users, organizations, roles, and project-scoped ingest and API keys; queries only ever read what the caller may see.
- **Run it yourself:** one Rust binary with the UI built in, data on local disk or S3-compatible storage, no hosted service in the loop.

## Install

```bash
curl -fsSL https://raw.githubusercontent.com/goodput-dev/lmstore/main/install.sh | sh   # Linux, macOS
brew install goodput-dev/tap/lmstore                                                     # Homebrew
docker run --rm -p 127.0.0.1:8080:8080 -p 127.0.0.1:4317:4317 -p 127.0.0.1:4318:4318 \
  ghcr.io/goodput-dev/lmstore:latest --no-auth                                           # local try-out
```

`--no-auth` turns authentication off, so the `docker run` line publishes the ports on `127.0.0.1` only. Use API keys (see below) before exposing the server on a network. SQL file sources (`csv(...)`, `parquet(...)`, `vortex(...)`) are off in the server unless you list the directories they may read with `--file-source-root`.

Prebuilt binaries (web UI included) and the VS Code extension `.vsix` are on [Releases](https://github.com/goodput-dev/lmstore/releases); see [Installing LMStore](documentation/docs/getting-started/installation.md) for every method.

## Quickstart in 60 seconds

Build the server with the web UI (Rust 1.95+, Node 20.19+) and start it with an administrator, a query key and an ingest key for the `default` project:

```bash
git clone https://github.com/goodput-dev/lmstore && cd lmstore
npm --prefix ui ci && npm --prefix ui run build
cargo build --release -p lmql-cli --features ui
LMQL_AUTH_ADMIN_PASSWORD='choose-a-password' ./target/release/lmstore server \
  --admin-email you@example.com --api-key dev-secret --ingest-key default=lms_ingest_quickstart
```

It listens on **8080** (web UI at `/ui/`, HTTP query and accounts API), **4317** (OTLP gRPC), **4318** (OTLP/HTTP, Langfuse and LangSmith APIs) and **9090** (Prometheus metrics), and stores data in `~/.lmql/data`.

In a second terminal, send 40 agent runs with OpenTelemetry GenAI spans (`chat` and `execute_tool`, some failing):

```bash
uv run --with opentelemetry-sdk --with opentelemetry-exporter-otlp-proto-grpc \
  scripts/screenshots/genai_spans.py --endpoint localhost:4317 --key lms_ingest_quickstart
```

Open <http://localhost:8080/ui/> and sign in, or query over HTTP once the spans are flushed to a segment (every 10s by default):

```bash
curl -s -X POST http://localhost:8080/query \
  -H "Authorization: Bearer dev-secret" -H "Content-Type: application/json" \
  -d '{"project": "default", "query": "from spans() | where span.status matches \"^error\" | select span.name, span.status | limit 5"}'
```

`./target/release/lmstore query '...'` reads the same data directory directly. Tokens by model:

```lmql
from spans(project = "default")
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

## Web UI

Sign in, pick a project, and browse traces as a waterfall, follow coding-agent sessions step by step, run LMQL in a console, see tokens and spend by model, and manage projects, keys and members. The UI uses the same `/query` API as the CLI.

<p align="center">
  <img src="docs/assets/ui-session.png" alt="LMStore web UI, session view: a Codex CLI session with tiles for duration, model calls, tool calls with one rejection, and tokens and cost, above a step table of the user prompt, the API request, the model call with tokens, tool decisions (shell accepted, apply_patch rejected), a tool result and the turn cost" width="430">
  <img src="docs/assets/ui-spend.png" alt="LMStore web UI, spend view: tiles for model calls, input and output tokens and reported cost, then bar lists of cost by agent (Cline, Cursor, Codex, Claude Code) and tokens by agent (Copilot, Gemini CLI, Codex, Qwen Code, OpenCode, Cursor, Goose, Cline and LLM apps), and tokens and cost by model" width="430">
</p>

More: [sign-in](docs/assets/ui-login.png), [traces](docs/assets/ui-traces.png), [sessions](docs/assets/ui-sessions.png), [LMQL console](docs/assets/ui-query.png), [projects and keys](docs/assets/ui-projects.png). Without `--features ui`, `/ui/` explains how to build it. Guide: [Web UI](documentation/docs/guides/web-ui.md).

## Send data

| Source | Endpoint | Guide |
|---|---|---|
| OpenTelemetry SDKs and collectors | OTLP gRPC `:4317`, OTLP/HTTP `:4318/v1/{traces,logs,metrics}` (protobuf or JSON, gzip) | [OTLP ingest](documentation/docs/api/otlp-ingest.md) |
| Langfuse SDK (v2 batch API, v3+ OpenTelemetry) | `LANGFUSE_HOST=http://host:4318`, ingest key as the secret key | [SDK compatibility](documentation/docs/api/sdk-compat.md) |
| LangSmith SDK | `LANGSMITH_ENDPOINT=http://host:4318`, ingest key as the API key | [SDK compatibility](documentation/docs/api/sdk-compat.md) |
| Coding agents | `lmstore connect <agent>`; see below | [Coding agents](documentation/docs/guides/coding-agents.md) |
| LLM SDKs and frameworks (OpenInference, OpenLLMetry, OTel GenAI) | OTLP/HTTP `:4318` with an ingest key | [LLM SDKs and frameworks](documentation/docs/guides/llm-frameworks.md) |
| ultrallm gateway | `success_callback: ["lmstore"]` with `LMSTORE_ENDPOINT=http://host:4318`, `LMSTORE_API_KEY=lms_ingest_...` | [LLM SDKs and frameworks](documentation/docs/guides/llm-frameworks.md#gateways) |
| LiteLLM | `callbacks: ["otel"]` with `OTEL_ENDPOINT=http://host:4318/v1/traces` | [LLM SDKs and frameworks](documentation/docs/guides/llm-frameworks.md#gateways) |

Traces become rows of `from spans()`, OTLP logs of `from events()`, OTLP metrics of `from metrics()`. With authentication on (the default), every export needs a key (`Authorization: Bearer`, `x-lmstore-key` or `x-api-key`). A project **ingest key** always writes into its own project.

Clients that take only a URL and cannot send headers can put the key in the path: `http://host:4318/k/<key>/v1/traces` (and `/v1/logs`, `/v1/metrics`). The key then shows up in settings files and in proxy logs, so the route accepts only project ingest keys (admin and API keys get `403`); give each such client its own ingest key ([details](documentation/docs/api/otlp-ingest.md#key-in-path-endpoint)).

## Coding agents

Coding agents already export OpenTelemetry. LMStore's [harness profiles](documentation/docs/guides/harness-profiles.md) map each agent's own events, metrics and traces onto one schema (session, model, tokens, cost, tool decisions), so the **Sessions** and **Spend** pages and the same LMQL work for every agent. `lmstore connect` writes or prints the exact config:

```bash
lmstore connect claude-code --endpoint http://localhost:4318 --key lms_ingest_...          # print
lmstore connect claude-code --endpoint http://localhost:4318 --key lms_ingest_... --write  # apply
```

| Agent | `connect` | What you get |
|---|---|---|
| Claude Code, Claude Agent SDK | `~/.claude/settings.json` / SDK `env` | sessions, model calls, tokens, cost, tool decisions |
| Codex CLI | `~/.codex/config.toml` | sessions, tokens (cached, reasoning), cost per turn, tool decisions |
| Gemini CLI, Qwen Code | `settings.json` (+ env file for Qwen) | sessions, tokens, tool decisions |
| GitHub Copilot CLI, Copilot in VS Code | env file / VS Code settings | sessions, model calls, tokens, tool calls |
| OpenCode, Goose | env file | sessions, model calls, tokens (OpenCode: cost) |
| Cline | env file | tasks, tokens, cost, tool approvals |
| Cursor, Kiro (enterprise cloud push) | dashboard / AWS steps | sessions, model calls, tokens (Kiro: credits) |

Every agent is tested with golden OTLP payloads in its documented format (Claude Code also with recorded ones). Guide: [Coding agents](documentation/docs/guides/coding-agents.md).

## LLM SDKs and frameworks

Libraries traced with OTel GenAI conventions, OpenInference or OpenLLMetry need no LMStore SDK. Point their OTLP exporter at `:4318` and model calls, tokens, cost and sessions are mapped. [`examples/`](examples/) has a runnable example for each library below, and CI runs every one against [simllm](https://github.com/goodput-dev/simllm), checking what LMStore stored:

- OpenAI and Anthropic SDKs (Python and TypeScript)
- LangChain and LangGraph, LlamaIndex, OpenAI Agents SDK
- Pydantic AI, DSPy, CrewAI, Haystack
- LiteLLM (`otel` callback), Traceloop SDK
- Vercel AI SDK, Mastra

Guide: [LLM SDKs and frameworks](documentation/docs/guides/llm-frameworks.md). For how this compares with Langfuse, Braintrust, LangSmith, Phoenix and Helicone, see [docs/INTEGRATIONS.md](docs/INTEGRATIONS.md).

## LMQL at a glance

A query starts with `from spans()`, `from traces()`, `from events()` or `from metrics()` and passes rows through `|` stages. Span fields are `span.`-prefixed: `span.name`, `span.status`, `span.duration_ms`, `span.start_time`, `span.attributes.<key>`, `span.resource.<key>`.

Agent runs where an LLM call is followed by a failed tool call within 10 seconds:

```lmql
from spans(project = "support")
| toTraces
| match {
    llm: span(span.name matches "^chat")
    -> failed: span(span.status matches "^error") within 10s
  }
| select trace.trace_id, llm.name, failed.name, failed.status
| limit 20
```

What each coding agent spent per model this week:

```lmql
from events(project = "coding-agents")
| where event.time > ago(7d) and event.attributes.agent.event.kind = "llm_call"
| summarize calls = count(), cost = sum(event.cost_usd), input = sum(event.tokens_in)
  by event.harness, event.model
```

Every ```lmql block in this README, [`docs/language.md`](docs/language.md) and `documentation/docs/` is parsed in CI. `--explain` (or `POST /query/explain`) shows the plan, the time range and the predicates pushed into the segment scan. The [language reference](docs/language.md) covers the grammar, fields, functions and limitations.

## VS Code extension

[`extensions/vscode`](extensions/vscode/) shows recent traces and agent sessions of your project in the editor, opens them in the web UI, and with **LMStore: Connect This Editor's Agents** sends GitHub Copilot and Cline telemetry to LMStore. It is not on the Marketplace yet: install `lmstore-vscode-<version>.vsix` from [Releases](https://github.com/goodput-dev/lmstore/releases) with `code --install-extension`, or build one with `npm ci && npm run package`. Guide: [VS Code extension](documentation/docs/guides/vscode.md).

<p align="center">
  <img src="docs/assets/vscode.png" alt="VS Code with the LMStore extension: the Traces view lists recent traces with duration, span count and errors, one invoke_agent trace expanded to its chat and execute_tool spans with a failed refund_order call; the Agent sessions view lists three claude-code sessions with events, tokens and cost; the selected chat span's attributes are open as JSON in the editor" width="760">
</p>

## Scoring spans

`lmstore eval` runs [Rhai](https://rhai.rs) scorers over the spans of a query: six built in (`length`, `relevance`, `safety`, `coherence`, `errors`, `latency`) or your own `.rhai` files. It prints a score per span and a summary per scorer, and `--emit` stores the scores back as `lmstore.score` events linked to their spans.

<p align="center">
  <img src="docs/assets/eval.png" alt="Terminal: lmstore eval against a running server scores chat and execute_tool spans with the errors and latency scorers; a failed execute_tool refund_order span scores 0 with label timeout; the summary shows 40 spans per scorer, errors 88 percent pass and latency 100 percent" width="760">
</p>

The content scorers are heuristics for flagging outliers, not a judge of quality. In CI, `--min-pass-rate` and `--min-mean scorer=value` make `lmstore eval` exit non-zero on a regression, and the [`actions/eval`](actions/eval/action.yml) GitHub Action wraps it. Guide: [Scoring spans](documentation/docs/guides/scorers.md).

## Features

| Area | What exists today |
|---|---|
| **Ingest** | OTLP gRPC and OTLP/HTTP (protobuf and JSON, gzip) for traces, logs and metrics, with a write-ahead log; key-in-path route for header-less clients |
| **SDK compatibility** | Langfuse (OpenTelemetry and batch ingestion) and LangSmith (runs API); OTel GenAI, OpenInference, OpenLLMetry and Vercel AI SDK conventions mapped onto one schema |
| **Coding agents** | Harness profiles for 12 agents, `lmstore connect`, dedupe of repeated cloud pushes |
| **Accounts** | Users (Argon2id passwords), organizations, roles (`viewer`, `member`, `admin`, `owner`), projects, ingest and API keys (stored hashed), daily quotas per project |
| **Web UI** | Traces and waterfall, coding-agent sessions, LMQL console, tokens and spend, projects, keys and members (`--features ui`) |
| **Query language** | `where`, `select`, `summarize ... by` (`count`, `count(distinct)`, `sum`, `avg`, `min`, `max`, `p50`/`p90`/`p95`/`p99`), `sort`, `limit`, `toTraces`, `match` with `->`/`within`, `not`, `parent_of`/`child_of`/`ancestor_of`/`descendant_of`, `let` + `exists`, `window tumble/hop`, `diff ... vs ...`, regex and full-text; SQL `SELECT` is also accepted |
| **Query surfaces** | HTTP `POST /query` and `/query/explain`; `lmstore query` with `--explain`, `--profile`, `--estimate` and table, JSON or CSV output; the VS Code extension |
| **Scorers** | `lmstore eval` with built-in and custom Rhai scorers; scores stored as events; CI gate flags and a GitHub Action |
| **Storage** | Vortex columnar segments with per-range checksums, scan pushdown (time, project, name, service, status, kind, GenAI model and token columns), local disk or S3-compatible object storage, hot/archive tiers and retention |
| **Operations** | Prometheus metrics (including model calls, tokens, cost and tool decisions by project, agent and model), `/health` and `/status`, admin API, compaction, index repair, retention and blob GC; `lmstore storage ...` |
| **Configuration** | TOML file (`--config`, see [`config/example.toml`](config/example.toml)), `LMQL_*` environment variables, flags |

## Roadmap

- Alerts and webhooks, Slack and generic ([#22](https://github.com/goodput-dev/lmstore/issues/22))
- Export to S3/GCS as Parquet or JSONL, and a warehouse export ([#23](https://github.com/goodput-dev/lmstore/issues/23))
- Datasets and experiments: REST API, Python `Eval()` SDK and the UI ([#24](https://github.com/goodput-dev/lmstore/issues/24))
- Cost estimated from a price table for agents that report none ([#26](https://github.com/goodput-dev/lmstore/issues/26))
- A stored `sessions()` source, local session-file importers, Continue, Aider ([#27](https://github.com/goodput-dev/lmstore/issues/27)); capture through [ultrallm](https://github.com/goodput-dev/ultrallm) ([#25](https://github.com/goodput-dev/lmstore/issues/25))
- Login with a Goodput account (the device-flow endpoints answer `501` for now) and a shared identity store for distributed deployments
- `sort` and `where` over aggregated rows ([known limitations](docs/language.md#12-known-limitations))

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

LMStore is where the suite's traces land: turn on ultrallm's `lmstore` callback (ultrallm 0.2.0 and later) to store one span per gateway request with tokens and cost, use simllm as an offline upstream to generate traffic in tests, send lmdistill's held-out evals with `lmdistill-train eval --lmstore-otlp`, and query the stored runs to pick the workloads lmdistill should work on. route-switch has no OpenTelemetry export of its own; point it at ultrallm and its requests reach LMStore through the same callback (route-switch → ultrallm → LMStore).

## Docs and configuration

- **Getting started:** [installation](documentation/docs/getting-started/installation.md), [quickstart](documentation/docs/getting-started/quickstart.md), [configuration](documentation/docs/getting-started/configuration.md).
- **Using LMStore:** [web UI](documentation/docs/guides/web-ui.md), [accounts, projects and keys](documentation/docs/api/accounts.md), [OTLP ingest](documentation/docs/api/otlp-ingest.md), [Langfuse and LangSmith](documentation/docs/api/sdk-compat.md), [coding agents](documentation/docs/guides/coding-agents.md), [VS Code](documentation/docs/guides/vscode.md), [scorers](documentation/docs/guides/scorers.md).
- **LMQL:** [language reference](docs/language.md), [guides](documentation/docs/guides/), [use cases](documentation/docs/use-cases/index.md).
- **APIs and internals:** [REST API](documentation/docs/api/rest-api.md), [CLI](documentation/docs/api/cli.md), [architecture](docs/architecture.md), [segment format v2](docs/segment-format-v2.md), [performance](docs/performance.md).

The docs site sources are in [`documentation/`](documentation/) (MkDocs), published at [lmstore.goodput.dev](https://lmstore.goodput.dev).

## Development

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cd ui && npm ci && npm run typecheck && npm test && npm run build
```

Screenshots are regenerated from a real server: `scripts/screenshots/run.sh` (terminal captures) and `scripts/screenshots/ui.sh` (web UI, `lmstore eval`, and the VS Code extension with `LMSTORE_SHOT_VSCODE`). They need `uv`, `jq` and a headless Chromium.

### Releasing

1. Move the `[Unreleased]` entries in [CHANGELOG.md](CHANGELOG.md) under a new `## [X.Y.Z] - YYYY-MM-DD` heading, and bump the workspace and `extensions/vscode/package.json` versions (the release checks that the tag matches the extension version).
2. Tag `vX.Y.Z` on main and push the tag (`git tag vX.Y.Z && git push origin vX.Y.Z`).
3. The release workflow builds and publishes; the GitHub Release notes are that CHANGELOG.md section. If the section is missing, the release job fails and the crates.io and VS Code publish jobs after it do not run.

## Contributing, security, licence

Issues and pull requests are welcome; run the checks above before opening one. Report security problems privately through GitHub's "Report a vulnerability", not in a public issue (see [SECURITY.md](SECURITY.md)).

[Apache-2.0](LICENSE). © Goodput.
