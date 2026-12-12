# Coding-agent telemetry

Most coding agents already export OpenTelemetry. Point them at LMStore's
OTLP/HTTP port (4318) with a project **ingest key**, and their events, metrics
and traces land in that project:

- OTLP **logs** become rows of `from events()`: prompts, API requests with
  model, tokens and cost, tool decisions.
- OTLP **metrics** become rows of `from metrics()`: token and cost counters,
  lines of code, sessions.
- OTLP **traces** become rows of `from spans()`, as for any other application.

The web UI's **Sessions** and **Spend** pages, and the VS Code extension's
**Agent sessions** view, read these events.

Create an ingest key first: in the web UI under **Projects & keys** (type
"Ingest key"), with `POST /api/projects/{project}/keys`
(`{"name": "claude-code", "kind": "ingest"}`), or on the command line with
`lmstore server --ingest-key claude-code=<key>`. See
[Accounts, projects and keys](../api/accounts.md).

The examples below use `http://localhost:4318` and `lms_ingest_...`; replace
them with your server's address and your key.

## What works today

| Harness | Signals | Status |
|---|---|---|
| **Claude Code** (and the Agent SDK) | logs, metrics | Works. Tested against payloads recorded from Claude Code 2.1. Sessions and Spend show its sessions, tokens, cost and tool decisions. |
| **GitHub Copilot** in VS Code | traces (GenAI semantic conventions), metrics | Works through the key-in-path endpoint; the [VS Code extension](vscode.md) writes the settings. Its runs are spans: they appear under **Traces**, and under **Sessions** when the spans carry `gen_ai.conversation.id`. |
| **Cline** | logs, metrics | Stored through the key-in-path endpoint; the VS Code extension produces the environment variables. |
| **Codex CLI** | logs, metrics, traces | Stored and queryable with their own attribute names. Sessions are grouped by `conversation.id`; tokens and cost are not yet mapped, so Sessions and Spend show them empty. |
| **Gemini CLI** | logs, metrics, traces | Stored and queryable with their own attribute names. Sessions are grouped by `session.id`; tokens are not yet mapped. |
| **GitHub Copilot CLI** | traces, metrics | Stored (OTLP/HTTP JSON is accepted); appears under **Traces**. Not tested against a recorded export. |

"Not yet mapped" means the data is there under the harness's own names (for
example `event.attributes.input_token_count`) and you can query it with LMQL,
but the canonical columns (`event.model`, `event.tokens_in`,
`event.cost_usd`, `event.session_id`, ...) are still empty. Filling them per
harness is the job of *harness profiles*, which are designed but not built.

Not built yet (see the [design](https://github.com/goodput-dev/lmstore/blob/main/docs/design/coding-harness-telemetry.md)):

- harness profiles that fill the canonical columns for every harness;
- `lmstore connect <harness>`, one command that writes each harness's config;
- deduplication and session stitching;
- Cursor and Kiro (enterprise, pushed from the vendor's servers), Continue,
  Aider, importers for local session files, and capture through the ultrallm
  proxy.

## Claude Code

Claude Code exports events as OTLP logs and usage as OTLP metrics. Set these
in the shell that starts `claude`, or in the `env` block of
`~/.claude/settings.json`:

```bash
export CLAUDE_CODE_ENABLE_TELEMETRY=1
export OTEL_LOGS_EXPORTER=otlp
export OTEL_METRICS_EXPORTER=otlp
export OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf
export OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318
export OTEL_EXPORTER_OTLP_HEADERS="Authorization=Bearer lms_ingest_..."
claude
```

Logs are exported every 5 seconds and metrics every 60 seconds. Prompt text is
redacted unless you set `OTEL_LOG_USER_PROMPTS=1`. The Agent SDK runs the same
binary: pass the same variables through its `env` option.

```lmql
from events()
| where event.name = "claude_code.api_request"
| summarize calls = count(), cost = sum(event.attributes.cost_usd),
    input_tokens = sum(event.attributes.input_tokens)
  by event.attributes.model
```

```lmql
from metrics()
| where metric.name = "claude_code.token.usage"
| summarize tokens = sum(metric.value) by metric.attributes.type
```

## Codex CLI

In `~/.codex/config.toml` (the OTLP/HTTP endpoint is the full signal path):

```toml
[otel]
log_user_prompt = false
exporter = { otlp-http = {
  endpoint = "http://localhost:4318/v1/logs",
  protocol = "binary",
  headers = { "Authorization" = "Bearer lms_ingest_..." }
}}
```

Codex's events are named `codex.*` (`codex.api_request`, `codex.sse_event`,
`codex.tool_decision`, ...); token counts arrive on `codex.sse_event`.

## Gemini CLI

In `~/.gemini/settings.json`:

```json
{
  "telemetry": {
    "enabled": true,
    "target": "local",
    "otlpEndpoint": "http://localhost:4318",
    "otlpProtocol": "http",
    "otlpHeaders": "Authorization=Bearer lms_ingest_...",
    "logPrompts": false
  }
}
```

or the matching `GEMINI_TELEMETRY_ENABLED`, `GEMINI_TELEMETRY_OTLP_ENDPOINT`,
`GEMINI_TELEMETRY_OTLP_PROTOCOL`, `GEMINI_TELEMETRY_OTLP_HEADERS` and
`GEMINI_TELEMETRY_LOG_PROMPTS` variables. Gemini CLI logs prompts by default;
`logPrompts: false` turns that off.

## GitHub Copilot

**VS Code (Copilot Chat).** Its settings take an endpoint URL but no headers,
so the key goes in the path (a project ingest key: the path endpoint rejects
admin and API keys with `403`):

```json
{
  "github.copilot.chat.otel.enabled": true,
  "github.copilot.chat.otel.exporterType": "otlp-http",
  "github.copilot.chat.otel.otlpEndpoint": "http://localhost:4318/k/lms_ingest_...",
  "github.copilot.chat.otel.captureContent": false
}
```

The [VS Code extension](vscode.md)'s **LMStore: Connect This Editor's Agents**
writes exactly these settings. Read the
[security note on keys in URLs](../api/otlp-ingest.md#key-in-path-endpoint)
first.

**Copilot CLI:**

```bash
export COPILOT_OTEL_ENABLED=true
export OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318
export OTEL_EXPORTER_OTLP_HEADERS="Authorization=Bearer lms_ingest_..."
```

Copilot's runs are spans (`invoke_agent` > `chat {model}` / `execute_tool`),
so query them with `from spans()` and open them under **Traces** (and
**Sessions**, grouped by `gen_ai.conversation.id`):

```lmql
from spans()
| where span.attributes.gen_ai.operation.name = "chat"
| summarize calls = count(), input_tokens = sum(span.attributes.gen_ai.usage.input_tokens)
  by span.attributes.gen_ai.request.model
```

## Cline

Cline reads its exporter settings only from the environment VS Code starts
with, and cannot send headers, so use the key-in-path endpoint:

```bash
export CLINE_OTEL_TELEMETRY_ENABLED=true
export CLINE_OTEL_LOGS_EXPORTER=otlp
export CLINE_OTEL_METRICS_EXPORTER=otlp
export CLINE_OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf
export CLINE_OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318/k/lms_ingest_...
code .
```

## Any other harness

Any agent with a standard OpenTelemetry exporter can send to
`http://localhost:4318` (OTLP/HTTP, protobuf or JSON) or `localhost:4317`
(gRPC) with `Authorization: Bearer <ingest key>`. Find what it sent with:

```lmql
from events()
| where event.time > ago(1h)
| summarize n = count() by event.service_name, event.name
```

## Try it without an agent

`scripts/screenshots/agent_events.py` sends seeded Claude Code-shaped sessions
(prompts, API requests, tool decisions) over OTLP/HTTP JSON:

```bash
python3 scripts/screenshots/agent_events.py --endpoint http://localhost:4318 \
  --key lms_ingest_... --sessions 6
```
