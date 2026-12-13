# Design: telemetry from coding agents in LMStore

Status: in progress (profile engine, profiles and deduplication built; `lmstore connect` in progress; session stitcher and importers not built) · Owner: LMStore · Last updated: 2026-12-12

## 1. Why

Coding agents such as Claude Code, Codex, Gemini CLI and Copilot are now the largest single source of LLM traffic for most engineering teams. Almost all of them already export OpenTelemetry. Teams want answers to a short list of questions:

- What does each developer, repo or team spend, and on which models?
- How much of the context is served from cache?
- Which tool calls get rejected?
- What does an *accepted* change cost?

Today each harness ships its own dashboard, or none at all.

LMStore should be the place these streams land without extra setup. That means one command to connect a harness, one schema across all of them, and LMQL queries that work the same whichever agent produced the data.

**Goal:** connecting any supported harness takes one command and under a minute, and the canonical queries in §7 return correct numbers for every harness listed in §3 tier 1.

**Non-goals for now:**
- Building a UI. LMQL, Grafana and the coming LMStore UI consume the data.
- Changing the harnesses themselves.

## 2. What the harnesses actually send

Research summary, December 2026. Per-harness detail is in Appendix A.

| Harness | Signals | Transport | Naming |
|---|---|---|---|
| Claude Code | **logs (events)** and metrics; traces in beta, off by default | OTLP gRPC, HTTP/protobuf (default for http endpoints), or HTTP/JSON | `claude_code.*` |
| Codex CLI | logs, metrics, traces | gRPC, or HTTP binary/JSON | `codex.*` |
| Gemini CLI | logs, metrics, traces | gRPC or HTTP | `gemini_cli.*` plus `gen_ai.*` (older metric names) |
| Qwen Code | logs, metrics, traces | gRPC (default) or HTTP **JSON** | `qwen-code.*` plus `gen_ai.*` |
| GitHub Copilot (CLI, VS Code) | traces with span events, metrics | HTTP **JSON** (CLI default) or protobuf; VS Code also gRPC | **GenAI semconv v0.1** plus `github.copilot.*` |
| Cursor (Enterprise) | metrics and logs, **pushed from Cursor's servers** | HTTP/protobuf only | `cursor.*` |
| Kiro / Amazon Q (Enterprise) | daily metrics and real-time logs, server push | gRPC or HTTP/protobuf | `kiro.*` |
| OpenCode | traces and logs (plus Vercel AI SDK spans) | HTTP | `opencode.*`, `ai.*` |
| Goose | traces, metrics, logs | HTTP | `gen_ai.*` |
| Cline | logs (plus metrics) | gRPC or HTTP | `task.*` |
| Continue | no OTel; JSON POST or JSONL files | HTTP JSON | camelCase events |
| Aider | no OTel; PostHog events and history files | PostHog-compatible HTTP | custom |
| Amp, Roo Code, Windsurf | no OTel; stream-json, local task files, analytics REST API | n/a | custom |

Five facts drive the design:

1. **The data is mostly events, not spans.** Claude Code, Codex, Gemini, Qwen, Cline and Cursor put tokens, cost, tool decisions and prompts on OTLP *log records*, plus metrics. A span-only store loses nearly everything.
2. **Every transport appears.** We need gRPC, HTTP/protobuf and HTTP/JSON, all three.
3. **No two harnesses use the same names.** GenAI semconv v0.1.0 is the best common target, but only Copilot (and partly Gemini, Qwen and Goose) emit it. The semconv also has nothing for **cost** or for a **human accept/reject decision**.
4. **Some harnesses push from the vendor's cloud.** Cursor and Kiro need an internet-reachable, authenticated endpoint and deduplication, because delivery is at-least-once.
5. **Session identity uses a different key in each harness:**
   - `session.id` (Claude Code, Gemini)
   - `conversation.id` (Codex)
   - `gen_ai.conversation.id` (Copilot)
   - `cursor.conversation.id` (Cursor)
   - `task_id` (Cline)

## 3. Support tiers

- **Tier 1 (P0): native OTLP from the client:** Claude Code (including the Agent SDK), Codex, Gemini CLI, GitHub Copilot.
- **Tier 2 (P1):**
  - Qwen Code, OpenCode, Goose and Cline (native OTLP);
  - Cursor and Kiro (enterprise server push);
  - Continue (JSON receiver);
  - importing local session files for Claude Code, Codex and Gemini history.
- **Tier 3 (P2):**
  - Aider (PostHog-compatible receiver);
  - pollers for the Copilot usage-metrics API, Cursor Admin API and Windsurf Analytics API;
  - Amp `--stream-json` ingest;
  - Roo Code (proxy only).
- **Any harness with a configurable base URL** can also be captured through the **ultrallm proxy path** (§6.2). That path gives full-fidelity request data even when the harness has no telemetry.

## 4. Architecture

```text
 harness (client OTLP) ─┐
 vendor push (Cursor) ──┤   ┌──────────── LMStore ingest ────────────┐
 ultrallm proxy (OTLP) ─┼──►│ receivers: gRPC 4317 · HTTP 4318        │
 Continue / PostHog ────┤   │   /v1/{traces,logs,metrics} pb + JSON   │
 importers & pollers ───┘   │ auth: project-scoped ingest keys        │
                            │ dedupe · temporality normalisation      │
                            │ harness profiles → canonical schema     │──► spans · events · metrics
                            │ session stitcher → sessions, turns      │──► sessions (derived)
                            └─────────────────────────────────────────┘
                                             │
                     LMQL: from events() / metrics() / spans() / sessions()
```

### 4.1 Receivers (lmstore-ingest)

- **OTLP gRPC on 4317:** add `LogsService` and `MetricsService` next to the existing `TraceService`.
  - Turn on the `logs` and `metrics` features of `opentelemetry-proto` (`Cargo.toml`).
  - Today the receiver is `otlp/service.rs`, wired at `lmql-server/src/lib.rs` `start_otlp_receiver`.
- **OTLP/HTTP on 4318:** `POST /v1/traces`, `/v1/logs` and `/v1/metrics`.
  - Accept `application/x-protobuf` and `application/json`; JSON needs the `with-serde` feature.
  - Accept gzip.
  - Respond with `Export*ServiceResponse` including `partial_success`.
- **Shared handler:** the gRPC and HTTP receivers call one `handle_export(signal, request, ingest_ctx)`, so both paths behave the same.
- **Compatibility aliases:**
  - `POST /api/public/otel/v1/*` (Langfuse path), so tools that only speak "Langfuse OTel" work too.
  - `POST /ingest/continue` (Continue `data:` destination, schema 0.2.0).
  - `POST /ingest/posthog/{batch,capture}` (P2, Aider).

### 4.2 Ingest auth and tenancy

- **Problem:** today gRPC ingest is unauthenticated, and any caller can pick a project with `x-lmql-project`. That is not acceptable once vendor clouds push to us over the internet.
- **Ingest keys:** add **ingest keys**, each scoped to one project and the `ingest` permission only.
  - They are accepted as `Authorization: Bearer lms_ingest_…`, or as the `x-lmstore-key` header and gRPC metadata.
  - Every harness can send custom headers: `OTEL_EXPORTER_OTLP_HEADERS`, Codex `headers`, Gemini `otlpHeaders`, the Cursor console header field.
- **Project resolution:** the project comes from the key and the request cannot override it. `x-lmql-project` is honoured only for admin keys.
- **Local mode:** `--no-auth` keeps working for local single-user use, as now.
- **Query side:** API keys are scoped to projects too, and every query runs inside the key's projects.

### 4.3 Storage and data model (event-first)

Add two record kinds alongside spans. They share the segment format, the manifest and retention.

| Kind | Columns (promoted) | Rest |
|---|---|---|
| `events` (OTLP log records) | `time`, `observed_time`, `project`, `service_name`, `event_name`, `severity`, `trace_id`, `span_id`, `session_id`, `turn_id`, `harness`, `model`, `tokens_in`, `tokens_out`, `tokens_cache_read`, `tokens_cache_write`, `tokens_reasoning`, `cost_usd`, `tool_name`, `tool_decision`, `duration_ms`, `event_uid` | `attributes`, `resource_attributes`, `body` |
| `metrics` (data points) | `time`, `start_time`, `project`, `service_name`, `metric`, `kind` (sum/gauge/histogram), `temporality`, `value` / histogram buckets, `session_id`, `harness`, `model`, `type` | `attributes`, `resource_attributes` |

Spans gain the same promoted GenAI columns. The new ones are cache tokens, reasoning tokens, `cost_usd`, `session_id` and `harness`; the existing ones are `gen_ai_request_model` and the input/output token counts.

**Content handling.** Prompt and response content is never promoted. It goes into a separate `content` column group with its own retention (default 7 days), and it can be turned off per project (§8).

**Metric temporality.** Delta and cumulative series are both stored as they arrive, together with their `temporality`. At query time, `rate()`, `increase()` and `sum()` convert cumulative series to deltas, using per-series state at ingest to handle resets. Claude Code and Cursor default to delta; others send cumulative.

**Deduplication.** The `event_uid` key is chosen by the profile, for example:
- `cursor.event.id`
- Claude Code `(session.id, event.sequence, event.timestamp)`: the sequence restarts in each process, and a resumed session keeps its id
- Codex `(conversation.id, event.timestamp, event.name)`

Duplicates seen within a 24-hour window are dropped at ingest (a bloom filter plus an exact check against the hot index). Late duplicates are removed at compaction.

### 4.4 Harness profiles (the normalisation layer)

A profile is a declarative mapping file, built in and overridable per project, applied in `Pipeline::ingest` before validation. It does four things:

1. **Detects** the harness from resource and record attributes: `service.name`, event name prefix and instrumentation scope.
2. **Maps** vendor names to the **canonical schema** (§5). Profiles can rename, convert units, coerce types, combine fields, and derive the session and turn keys.
3. **Marks** the cost basis: `estimate` (Claude Code and Cursor are client-side or list-price estimates), `billed` or `multiplier` (Copilot's `github.copilot.cost`).
4. **Keeps the original attributes** unchanged next to the canonical fields, so nothing is lost and profiles can be re-applied at compaction.

```toml
# profiles/claude-code.toml (abridged)
[detect]
service_name = ["claude-code"]
event_prefix = "claude_code."

[session]
id = "session.id"
turn = "prompt.id"
order = "event.sequence"

[[event]]
match = "claude_code.api_request"
kind  = "llm_call"
model = "model"
tokens = { input = "input_tokens", output = "output_tokens", cache_read = "cache_read_tokens", cache_write = "cache_creation_tokens" }
cost  = { usd = "cost_usd", basis = "estimate" }
latency_ms = "duration_ms"
ttft_ms = "ttft_ms"

[[event]]
match = "claude_code.tool_decision"
kind  = "tool_decision"
tool  = "tool_name"
decision = { field = "decision", accept = ["accept"], reject = ["reject"] }
decision_source = "source"

[[metric]]
match = "claude_code.token.usage"
canonical = "agent.tokens"
dimension_map = { type = { input = "input", output = "output", cacheRead = "cache_read", cacheCreation = "cache_write" } }
```

**Profiles shipped in P0:**
- `claude-code`, `codex`, `gemini-cli` and `copilot`;
- generic `gen-ai-semconv`, which accepts both the v0.1 names and the older pre-v0.1 names (e.g. `gen_ai.client.token.usage`, and `cache_creation` before it was renamed `cache_write`);
- `openinference`, `openllmetry` and `langfuse`, so non-coding LLM traffic normalises the same way.

**P1 profiles:** `qwen-code`, `opencode`, `goose`, `cline`, `cursor`, `kiro`, `continue`.

### 4.5 Session stitcher

Most harnesses send flat events. LMStore derives two higher-level records from them:

- **`sessions`** (one row per session): `session_id`, `harness`, `user`, `repo` (from `vcs.repository.*` or `cwd` when present), `started_at`, `ended_at`, `active_time`, `models[]`, token and cost totals, `tool_calls`, `tool_accepts`, `tool_rejects`, `lines_added`, `lines_removed`, `commits`, `prs`, `outcome`.
- **`turns`** (one row per user prompt): the prompt id plus everything it caused.

The stitcher runs incrementally on the hot path and finishes a session after it has been idle for N minutes, reopening it if more events arrive. It also writes **synthetic spans** (`session` > `turn` > `llm_call` / `tool`), so `from traces()` and trace waterfalls work for harnesses that only emit events. When real traces exist (Claude Code beta, Codex, Copilot, Gemini), the stitcher attaches to them instead of creating synthetic spans.

## 5. Canonical schema

The canonical schema starts from the **OTel GenAI semconv v0.1.0** names and adds an `agent.*` namespace for what the semconv lacks.

| Concept | Canonical attribute |
|---|---|
| harness | `agent.harness.name` (`claude-code`, `codex`, …), `agent.harness.version`, `agent.harness.surface` (`cli`, `vscode`, `sdk-py`, `cloud`) |
| identity | `user.id`, `user.email` (opt-in), `organization.id`, `vcs.repository.url.full`, `vcs.ref.head.name` |
| session / turn | `gen_ai.conversation.id` (= session), `agent.turn.id` |
| model call | `gen_ai.operation.name`, `gen_ai.provider.name`, `gen_ai.request.model`, `gen_ai.response.model` |
| tokens | `gen_ai.usage.input_tokens`, `.output_tokens`, `.cache_read.input_tokens`, `.cache_write.input_tokens`, `.reasoning.output_tokens` |
| cost | `agent.cost.usd`, `agent.cost.basis` (`estimate`, `billed`, `multiplier`, `unknown`), `agent.cost.multiplier` |
| latency | `agent.latency.ms`, `agent.ttft.ms` |
| tools | `gen_ai.tool.name`, `gen_ai.tool.call.id`, `agent.tool.decision` (`accept`, `reject`, `modify`, `auto`), `agent.tool.decision_source` (`user`, `config`, `classifier`, `hook`), `agent.tool.success` |
| code output | `agent.code.lines_added`, `agent.code.lines_removed`, `agent.vcs.commits`, `agent.vcs.pull_requests` |
| outcome | `agent.outcome.verdict` (`accepted`, `rejected`, `inconclusive`), `agent.outcome.source` (`tests`, `review`, `merge`, `user`, `implicit`) |

We publish this schema as `docs/schema/agent-telemetry.md` and propose the `agent.*` cost and decision fields upstream to the GenAI SIG.

**Other suite tools must emit these canonical names directly:**
- **ultrallm** in its OTLP exporter;
- **simllm** for deterministic fixtures;
- the **coderoute** routing logic in the Goodput router, which judges outcomes per session.

## 6. Getting data in

### 6.1 One command: `lmstore connect`

`lmstore connect <harness> [--endpoint URL] [--key KEY] [--scope user|project|managed] [--content off|prompts|full] [--dry-run]`

The command writes each harness's own config file, makes a backup of it, prints a diff, and checks the connection by waiting for the first event to arrive. It writes no secrets to files the repo tracks.

| Harness | What `connect` writes |
|---|---|
| Claude Code | the `env` block in `~/.claude/settings.json` (`--scope user`), or a managed-settings snippet for admins (`--scope managed`): `CLAUDE_CODE_ENABLE_TELEMETRY=1`, `OTEL_METRICS_EXPORTER=otlp`, `OTEL_LOGS_EXPORTER=otlp`, `OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf`, `OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer …`, optional `CLAUDE_CODE_ENHANCED_TELEMETRY_BETA=1` and `OTEL_TRACES_EXPORTER=otlp`, `OTEL_METRICS_INCLUDE_VERSION=true`, and repo attributes. Content flags such as `OTEL_LOG_USER_PROMPTS` follow `--content`. Repo `.claude/settings.json` cannot set exporters, so project scope prints instructions instead. |
| Agent SDK | prints the `env=` snippet for `ClaudeAgentOptions` (Python) / `options.env` (TypeScript) |
| Codex | the `[otel]` table in `~/.codex/config.toml`: `exporter`, `trace_exporter` and `metrics_exporter` all set to `otlp-http` with `protocol = "binary"` and headers; `log_user_prompt` follows `--content` |
| Gemini CLI / Qwen Code | the `telemetry` block in `~/.gemini/settings.json` (`enabled`, `otlpEndpoint`, `otlpProtocol`, `otlpHeaders`, `logPrompts`), or the `QWEN_TELEMETRY_*` env vars |
| Copilot CLI | `COPILOT_OTEL_ENABLED=true` and the standard `OTEL_EXPORTER_OTLP_*` vars, written to a shell rc snippet |
| Copilot VS Code | the `github.copilot.chat.otel.*` user settings; headers go in env |
| OpenCode / Goose / Cline | the standard `OTEL_*` vars (plus `CLINE_OTEL_*`); OpenCode's `experimental.openTelemetry` only when `--content full` |
| Cursor / Kiro | **cannot be configured locally.** `connect` prints the console steps, the endpoint URL and a project ingest key, then waits for the first pushed batch |
| Continue | the `data:` block in `~/.continue/config.yaml` pointing at `/ingest/continue` |

The `goodput` CLI exposes the same commands as `goodput connect <harness>` and reuses the logic from the `lmstore-connect` crate. When the user is signed in to Goodput, the endpoint and key come from their Goodput project (§9).

### 6.2 Proxy capture through ultrallm

For harnesses without telemetry, or when request-level detail is wanted (exact upstream usage, cache behaviour, provider), point the harness's base URL at ultrallm.

**Harness settings:**
- Claude Code: `ANTHROPIC_BASE_URL`
- Codex: `model_providers.*.base_url`
- Aider: `OPENAI_API_BASE`
- Goose: `GOOSE_PROVIDER__HOST`
- Roo Code / Cline / OpenCode: the provider base URL

**What ultrallm does with them:**
- Detects the harness from request fingerprints, reusing coderoute's `coderoute-fingerprint` once it is merged.
- Derives session identity from the prompt-prefix hash chain, as coderoute does.
- Exports canonical OTLP spans to LMStore: one per request, with `gen_ai.*` plus `agent.*`.
- `lmstore connect <harness> --proxy` writes the base-URL setting instead of OTel settings.

**Combining both paths.** Both paths can run together. The harness's own events and ultrallm's spans then join on session and time, giving tool decisions (only the harness knows them) together with exact billing data (only the gateway sees it).

**Prerequisite:** ultrallm needs an OTLP trace exporter, which is already P0 in the suite roadmap. Its `OTelCallbackConfig` exists but is not implemented.

### 6.3 Importers and pollers (tier 2–3)

- **`lmstore import <harness> [path]`** backfills history from local files: Claude Code transcripts (`~/.claude/projects/**/*.jsonl`), Codex rollouts (`~/.codex/sessions/**/rollout-*.jsonl`), Gemini chats, Continue `dev_data`, Aider history. Imported records are marked `agent.source = import` and deduplicated against live data.
- **Pollers** (P2) run as scheduled jobs:
  - the GitHub Copilot usage-metrics reports API (NDJSON)
  - the Cursor Admin API
  - the Windsurf Analytics API

  They write `metrics` rows with `agent.source = poll`.

## 7. Canonical queries

These ship as saved queries (`lmstore queries list`), and the docs show their output for each harness:

```
// Spend by harness and model, last 7 days
from events() | where event.kind == "llm_call" and time > ago(7d)
| summarize cost = sum(agent.cost.usd), calls = count() by agent.harness.name, gen_ai.request.model

// Cache efficiency per harness
from events() | where event.kind == "llm_call"
| summarize hit = sum(gen_ai.usage.cache_read.input_tokens) / sum(gen_ai.usage.input_tokens + gen_ai.usage.cache_read.input_tokens) by agent.harness.name

// Tool acceptance rate, per tool
from events() | where event.kind == "tool_decision"
| summarize accept_rate = countif(agent.tool.decision == "accept") / count() by gen_ai.tool.name

// Cost per accepted change (sessions with an accepted outcome or merged commits)
from sessions() | where outcome.verdict == "accepted" or vcs.commits > 0
| summarize cost_per_accepted = sum(cost_usd) / count() by agent.harness.name

// Error hot spots
from events() | where event.kind == "llm_error" | summarize n = count() by gen_ai.provider.name, error.type
```

Every result keeps `agent.cost.basis` next to it, so estimates and billed figures are never mixed without the reader knowing.

## 8. Privacy

- **Content is off by default** at every layer. `connect --content off` leaves every harness's content flags unset.
- **Server-side redaction** runs in the same pipeline step as profiles. Per-project rules can drop or mask prompt, response and tool fields before they are stored: regex rules, a secrets detector, and file-path hashing.
- **Retention.** Content has its own retention (default 7 days). Events and metrics follow the project retention.
- **User email** is stored only if the harness sends it and the project allows it. Otherwise LMStore keeps a salted hash.
- **Erasure.** A per-user delete removes everything keyed on `user.id`/`user.email`, using the existing retention machinery.

## 9. Where Goodput fits

- **Bridge for signed-in users.** When signed in, `goodput connect <harness>` points the harness at the user's Goodput project. That can be Goodput-hosted LMStore ingest, or forwarding from a self-hosted LMStore through the `goodput-client` callback. Coding sessions then appear as **workloads**, keyed by repo and harness, with receipts and budgets.
- **Routing.** The coderoute logic merged into the Goodput router routes per session with awareness of the prompt cache, through `ANTHROPIC_BASE_URL` / `OPENAI_BASE_URL`. It uses this schema's `agent.outcome.*` to compute **cost per accepted patch**, the outcome metric for coding workloads.
- **Distillation.** lmdistill reads accepted coding sessions from LMStore (`from sessions() | where outcome.verdict == "accepted"`) as training and evaluation data. Content must be enabled for the project.

## 10. Testing

- **Golden fixtures.** Each profile has recorded OTLP payloads (protobuf and JSON) in `crates/lmql-ingest/tests/fixtures/harness/<name>/`, plus the expected canonical rows.
  - The Claude Code fixtures are recorded from a real session, sending the data to a local `lmstore server`.
  - The rest come from documented examples, and are re-recorded when we get access to the harness.
- **End-to-end tests without keys.** Run Claude Code with `ANTHROPIC_BASE_URL` pointed at **simllm**, which serves `/v1/messages`, and its OTLP export pointed at LMStore. Then assert the canonical queries in §7. Codex runs the same way through a simllm `model_providers` entry.
- **Conformance matrix.** CI publishes a table of harness × signal × transport → pass/fail, and that table is included in the docs.
- **Load and deduplication.** Replay a Cursor-style at-least-once stream with 5% duplicates and assert exact counts.

## 11. Delivery plan

| Phase | Scope |
|---|---|
| **P0** | OTLP/HTTP receiver (protobuf and JSON) and gRPC logs and metrics; ingest keys and project-scoped query keys; `events` and `metrics` storage and LMQL sources; profile engine plus the claude-code, codex, gemini-cli, copilot and gen-ai-semconv profiles; session stitcher (`sessions()`, synthetic spans); `lmstore connect` for tier 1; canonical queries; golden fixtures, plus the Claude Code end-to-end test against simllm |
| **P1** | Profiles for Qwen, OpenCode, Goose, Cline, Cursor, Kiro and Continue; the Continue receiver; deduplication for push sources; `lmstore import` for Claude Code, Codex and Gemini; ultrallm OTLP exporter and proxy capture with harness fingerprinting; `goodput connect` |
| **P2** | PostHog-compatible receiver (Aider); pollers for Copilot, Cursor and Windsurf; Amp stream-json; Langfuse path alias; upstream semconv proposal |

## 12. Open questions

1. Should stitched `sessions` be a stored table or a materialised view recomputed at compaction? Proposal: stored and incrementally updated, then rebuilt at compaction.
2. A hosted, internet-reachable ingest for Cursor and Kiro push: does this belong to self-hosted LMStore behind the customer's own ingress, or to Goodput Cloud? Proposal: support both; Goodput Cloud is the default for teams without public ingress.
3. Accept both GenAI semconv generations indefinitely, or only for a deprecation window? Proposal: keep both until the GenAI semconv reaches Stable.

## Appendix A: per-harness notes

The full research notes, with documentation links, are kept in `docs/design/coding-harness-telemetry-research.md`. Points that affect implementation:

- **Claude Code:**
  - Events carry `event.sequence`, used for ordering and deduplication.
  - `prompt.id` joins events to hook payloads.
  - Name attributes (agent, skill, MCP) are redacted to `custom` unless `OTEL_LOG_TOOL_DETAILS=1`.
  - `cost_usd` is a client-side estimate.
  - Managed settings can lock the endpoint.
  - `otelHeadersHelper` covers rotating keys on http protocols only.
- **Codex:** token counts arrive on `codex.sse_event` (`response.completed`). `codex.tool_decision` says whether the config or the user decided.
- **Gemini / Qwen:**
  - `prompt_id` joins prompts to calls, and `decision` takes accept, reject or modify.
  - Qwen sends prompts by default (`logPrompts` is true), so server-side redaction matters most for it.
- **Copilot:**
  - Spans are `invoke_agent` > `chat {model}` / `execute_tool`.
  - `github.copilot.cost` is a billing multiplier, not dollars. Use `github.copilot.nano_aiu` from the root span.
- **Cursor:** delivery is at-least-once; deduplicate on `cursor.event.id`. Joins use `cursor.conversation.id` and `cursor.usage_event.id`. The endpoint must be public and accept protobuf.
- **Cline:** events only, and only from the VS Code extension. Session key `task_id`; acceptance comes from `task.ai_output.accepted` / `rejected`.
