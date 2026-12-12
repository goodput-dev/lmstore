# Coding-agent telemetry

Coding agents already export OpenTelemetry. LMStore ingests each agent's own
OTLP (events, metrics and traces), maps it onto one schema with
[harness profiles](harness-profiles.md), and shows the result on the
**Sessions** and **Spend** pages of the web UI and in the VS Code extension.
No plugin or hook runs inside the agent.

## Connect an agent in one command

Create a project **ingest key** first: in the web UI under **Projects &
keys** (type "Ingest key"), with `POST /api/projects/{project}/keys`
(`{"name": "agents", "kind": "ingest"}`), or with
`lmstore server --ingest-key agents=<key>`. See
[Accounts, projects and keys](../api/accounts.md).

Then:

```bash
lmstore connect claude-code --endpoint http://localhost:4318 --key lms_ingest_...          # print
lmstore connect claude-code --endpoint http://localhost:4318 --key lms_ingest_... --write  # apply
```

Without `--write`, `connect` prints exactly what it would change. With
`--write` it merges the settings into the agent's own config file, keeping
every other setting and a `.bak` copy of the old file, or writes an
environment file (mode 0600) for agents configured through the environment.
Restart the agent afterwards.

Prompt and response content stays **off** unless you pass
`--content prompts` or `--content full`. Gemini CLI and Qwen Code log prompts
by default; `connect` turns that off explicitly.

## Supported agents

| Agent | `connect` writes | Signals | What you get |
|---|---|---|---|
| **Claude Code** | `env` in `~/.claude/settings.json` (`--scope managed` prints an admin-managed file) | events, metrics; traces with `--traces` (beta) | sessions, turns, model calls with tokens and estimated cost, tool decisions, lines of code, commits |
| **Claude Agent SDK** | prints the `env` option for Python and TypeScript | as Claude Code | as Claude Code, with surface `sdk-py` / `sdk-ts` |
| **Codex CLI** | `[otel]` in `~/.codex/config.toml` | events, metrics; traces with `--traces` | sessions, tokens (incl. cached and reasoning), estimated cost per turn, tool decisions |
| **Gemini CLI** | `telemetry` in `~/.gemini/settings.json` | events, metrics, traces | sessions, turns, tokens (incl. cached and thoughts), tool decisions; no cost (Gemini CLI reports none) |
| **Qwen Code** | `telemetry` in `~/.qwen/settings.json`, headers in an env file | events, metrics, traces | as Gemini CLI |
| **GitHub Copilot CLI** | env file | traces, metrics | sessions, model calls with tokens; Copilot's cost is a billing multiplier and is kept as `agent.cost.multiplier`, not dollars. **Needs an `https://` endpoint**: Copilot CLI silently drops `http://` ones. |
| **GitHub Copilot in VS Code** | VS Code user settings (key in the URL path) | traces, events, metrics | sessions, model calls with tokens, tool calls |
| **OpenCode** | env file | traces, logs | sessions, model calls with tokens and estimated cost |
| **Goose** | env file | traces | sessions, model calls with tokens, tool calls |
| **Cline** | env file (`CLINE_OTEL_*`) | events, metrics | tasks as sessions, tokens and estimated cost, tool approvals, accepted/rejected output |
| **Cursor** (enterprise) | prints the dashboard steps | events, metrics, pushed from Cursor's servers | sessions, model calls with tokens; repeats are dropped on `cursor.event.id` |
| **Kiro** (enterprise) | prints the AWS secret to create | events, daily metrics, pushed from AWS | sessions, model calls, tool calls; usage in credits |

Each profile is tested against golden OTLP payloads shaped from the agent's
documented format; Claude Code's are also recorded from a real session. See
[harness profiles](harness-profiles.md) for exactly which fields map where.

Cursor and Kiro push from the vendor's cloud, so LMStore's OTLP/HTTP port
must be reachable from the internet over HTTPS (behind your ingress or a TLS
proxy).

## Per agent

The settings `connect` writes, for reference or for configuring by hand.
Replace `http://localhost:4318` and `lms_ingest_...` with your server and key.

### Claude Code

```json
{
  "env": {
    "CLAUDE_CODE_ENABLE_TELEMETRY": "1",
    "OTEL_LOGS_EXPORTER": "otlp",
    "OTEL_METRICS_EXPORTER": "otlp",
    "OTEL_EXPORTER_OTLP_PROTOCOL": "http/protobuf",
    "OTEL_EXPORTER_OTLP_ENDPOINT": "http://localhost:4318",
    "OTEL_EXPORTER_OTLP_HEADERS": "Authorization=Bearer lms_ingest_..."
  }
}
```

A repository's `.claude/settings.json` cannot set exporters, so this goes in
`~/.claude/settings.json` or in managed settings. The **Agent SDK** runs the
same binary: pass the same variables through `ClaudeAgentOptions(env=...)`
(Python) or `options.env` (TypeScript, spreading `process.env` first).

### Codex CLI

```toml
[otel]
exporter = { otlp-http = { endpoint = "http://localhost:4318/v1/logs", protocol = "binary", headers = { Authorization = "Bearer lms_ingest_..." } } }
metrics_exporter = { otlp-http = { endpoint = "http://localhost:4318/v1/metrics", protocol = "binary", headers = { Authorization = "Bearer lms_ingest_..." } } }
log_user_prompt = false
```

### Gemini CLI and Qwen Code

```json
{
  "telemetry": {
    "enabled": true,
    "target": "local",
    "otlpEndpoint": "http://localhost:4318",
    "otlpProtocol": "http",
    "otlpHeaders": { "Authorization": "Bearer lms_ingest_..." },
    "logPrompts": false
  }
}
```

Qwen Code has no headers setting: `connect` puts
`OTEL_EXPORTER_OTLP_HEADERS` in `~/.config/lmstore/connect/qwen-code.env`.

### GitHub Copilot

Copilot CLI:

```bash
export COPILOT_OTEL_ENABLED=true
export OTEL_EXPORTER_OTLP_ENDPOINT=https://lmstore.example.com:4318
export OTEL_EXPORTER_OTLP_HEADERS="Authorization=Bearer lms_ingest_..."
```

Copilot Chat in VS Code takes a URL but no headers, so the key goes in the
path (project ingest keys only; read the
[security note on keys in URLs](../api/otlp-ingest.md#key-in-path-endpoint)):

```json
{
  "github.copilot.chat.otel.enabled": true,
  "github.copilot.chat.otel.exporterType": "otlp-http",
  "github.copilot.chat.otel.otlpEndpoint": "http://localhost:4318/k/lms_ingest_...",
  "github.copilot.chat.otel.captureContent": false
}
```

The [VS Code extension](vscode.md)'s **LMStore: Connect This Editor's Agents**
writes the same settings.

### OpenCode, Goose, Cline

Environment variables, which `connect` writes to
`~/.config/lmstore/connect/<agent>.env`:

```bash
# OpenCode and Goose
export OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318
export OTEL_EXPORTER_OTLP_HEADERS="Authorization=Bearer lms_ingest_..."

# Cline (start VS Code from a shell that has these)
export CLINE_OTEL_TELEMETRY_ENABLED=true
export CLINE_OTEL_LOGS_EXPORTER=otlp
export CLINE_OTEL_METRICS_EXPORTER=otlp
export CLINE_OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf
export CLINE_OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318
export CLINE_OTEL_EXPORTER_OTLP_HEADERS="Authorization=Bearer lms_ingest_..."
```

## Queries

The canonical columns work the same for every agent:

```lmql
// Spend and tokens by agent and model, last 7 days
from events()
| where event.time > ago(7d) and event.attributes.agent.event.kind = "llm_call"
| summarize calls = count(), cost = sum(event.cost_usd),
    input = sum(event.tokens_in), cache_read = sum(event.tokens_cache_read)
  by event.harness, event.model
```

```lmql
// Tool decisions per tool
from events()
| where event.tool_decision is not null
| summarize n = count(), rejected = sum(case when event.tool_decision = "reject" then 1 else 0 end)
  by event.harness, event.tool_name
```

```lmql
// Model calls of span-based agents (Copilot, OpenCode, Goose)
from spans()
| where span.attributes.agent.event.kind = "llm_call"
| summarize calls = count(), input = sum(span.attributes.gen_ai.usage.input_tokens)
  by span.attributes.agent.harness.name, span.attributes.gen_ai.request.model
```

## Not built yet

- A stored `sessions()` source and synthetic spans for event-only agents
  (the UI groups events by session instead).
- Importers for local session files (Claude Code, Codex, Gemini history),
  Continue, Aider, and pollers for vendor usage APIs.
- Capture through the ultrallm proxy for agents without telemetry.

## Try it without an agent

`scripts/fixtures/harness_fixtures.py` holds a documented-format OTLP payload
for every agent above. `scripts/fixtures/replay.py` sends them all to a
running server with timestamps moved to now, giving one session per agent on
the Sessions and Spend pages:

```bash
python3 scripts/fixtures/replay.py --endpoint http://localhost:4318 --key lms_ingest_...
```

`scripts/screenshots/agent_events.py` sends seeded Claude Code-shaped
sessions:

```bash
python3 scripts/screenshots/agent_events.py --endpoint http://localhost:4318 \
  --key lms_ingest_... --sessions 6
```
