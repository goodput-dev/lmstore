# Research notes: built-in telemetry in coding agents (December 2026)

Supporting material for [coding-harness-telemetry.md](coding-harness-telemetry.md). Items marked *(unverified)* were not confirmed against primary documentation when these notes were written. Re-check them before building a profile on them.

## Claude Code

Sources: https://code.claude.com/docs/en/monitoring-usage.md, hooks.md, statusline.md, agent-sdk/cost-tracking.md

**Enabling export**
- `CLAUDE_CODE_ENABLE_TELEMETRY=1` turns telemetry on.
- `OTEL_METRICS_EXPORTER`: `otlp`, `prometheus`, `console` or `none`.
- `OTEL_LOGS_EXPORTER`: `otlp`, `console` or `none`.
- `OTEL_TRACES_EXPORTER`: beta. It also needs `CLAUDE_CODE_ENHANCED_TELEMETRY_BETA=1`.

**Transport and timing**
- `OTEL_EXPORTER_OTLP_PROTOCOL`: `grpc`, `http/json` or `http/protobuf`. The default for http endpoints is `http/protobuf`.
- Endpoints, protocol and headers can be set per signal.
- Export intervals: metrics 60 s, logs 5 s, traces 5 s.
- Metric temporality defaults to **delta**.

**Content**
These flags are all off by default:
- `OTEL_LOG_USER_PROMPTS`
- `OTEL_LOG_ASSISTANT_RESPONSES`
- `OTEL_LOG_TOOL_DETAILS`
- `OTEL_LOG_TOOL_CONTENT`
- `OTEL_LOG_RAW_API_BODIES`

**Metric cardinality**
- `OTEL_METRICS_INCLUDE_SESSION_ID`: true by default.
- `OTEL_METRICS_INCLUDE_ACCOUNT_UUID`: true by default.
- `VERSION`, `ENTRYPOINT` and `REPOSITORY` are false by default.

**Headers, authentication and admin control**
- Rotating headers: `otelHeadersHelper` (http protocols only; runs every 29 min).
- mTLS is supported.
- Managed settings can lock the endpoint, protocol and headers.
- A repo's `.claude/settings.json` cannot set OTEL exporter variables.

**Metrics**
- `claude_code.session.count`
- `token.usage` (type: input, output, cacheRead, cacheCreation)
- `cost.usage` (USD)
- `lines_of_code.count`
- `commit.count`
- `pull_request.count`
- `code_edit_tool.decision` (accept or reject)
- `active_time.total`

**Events (log records)** carry `event.name` and `event.sequence`:
- `claude_code.user_prompt`
- `assistant_response`
- `tool_decision`: decision, source, `tool_use_id`
- `tool_result`: success, `duration_ms`
- `api_request`: `cost_usd`, `ttft_ms`, input, output, cache read and cache creation tokens, `request_id`
- `api_error`
- `api_refusal`
- `compaction`
- `subagent_completed`
- `hook_execution_*`
- and others

**Traces (beta)**
- `claude_code.interaction` contains `llm_request` and `tool`.
- `tool` contains `tool.execution` and `tool.blocked_on_user`.

**Standard attributes**
- `session.id`, `prompt.id`
- `user.account_uuid`, `user.email`, `organization.id`
- `app.entrypoint`: cli, sdk-py, sdk-ts, claude-vscode, ...
- `terminal.type`
- `vcs.repository.*` (opt-in)

**Agent SDK**
- It runs the same binary, so pass the `OTEL_*` variables through `options.env`.
- `total_cost_usd` is a client-side estimate.
- `modelUsage` includes subagents.

**Hooks and statusline**
- Hooks receive `session_id` and `prompt_id`, which join to the OTel data. They have no token or cost fields.
- The statusline JSON includes `cost.total_cost_usd`, lines added and removed, and the context window.

## Codex CLI

Sources: https://learn.chatgpt.com/docs/config-file/config-advanced, config-reference

**Configuration** lives in `~/.codex/config.toml` under `[otel]`. Export is off by default.
- `exporter` takes `{ otlp-http = { endpoint, protocol = "binary"|"json", headers } }` or `{ otlp-grpc = {...} }`.
- `trace_exporter` and `metrics_exporter` are set separately.
- Other keys: `log_user_prompt` (false by default), `log_agent_responses`, `headers_helper`, `environment`.

**Events**
- `codex.conversation_starts`
- `api_request`
- `sse_event`: tokens arrive on `response.completed`
- `websocket_*`
- `user_prompt`
- `agent_response`
- `tool_decision`: approved or denied, and whether config or the user decided
- `tool_result`

**Metrics**
- `codex.api_request`, `codex.sse_event` and `codex.tool.call`, each with a `.duration_ms` variant
- `turn.token_usage`: input, cached_input, output, reasoning_output
- `approval.requested`
- `turn.ttft.duration_ms`

**Other**
- Local rollouts are written to `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl` *(unverified)*.
- `model_providers.<id>.base_url` can route requests through a proxy.

## Gemini CLI and Qwen Code

Sources: https://github.com/google-gemini/gemini-cli/blob/main/docs/cli/telemetry.md, https://github.com/QwenLM/qwen-code/blob/main/docs/developers/development/telemetry.md

**Gemini CLI configuration**
- Settings: `telemetry.{enabled, traces, target, otlpEndpoint, otlpProtocol (grpc|http), otlpHeaders, logPrompts}`.
- Each setting also has a `GEMINI_TELEMETRY_*` environment variable.

**Gemini CLI events**
- `gemini_cli.user_prompt`
- `tool_call`: decision is accept, reject or modify
- `api_request`
- `api_response`: input, output, cached, thoughts and tool token counts
- `api_error`
- `file_operation`

**Gemini CLI metrics and GenAI semconv**
- Product metrics: `gemini_cli.token.usage` and `lines.changed`.
- It also emits older GenAI semconv: `gen_ai.client.token.usage`, `gen_ai.client.operation.duration` and `gen_ai.conversation.id`.

**Qwen Code**
- It is a fork of Gemini CLI.
- Configured with `QWEN_TELEMETRY_*` variables.
- Defaults to gRPC on `localhost:4317`. The http mode sends OTLP/**JSON**.
- Spans: `qwen-code.interaction`, `llm_request`, `tool`, `tool.blocked_on_user`.
- `logPrompts` **defaults to true**.

## GitHub Copilot

Sources: https://docs.github.com/en/copilot/reference/enterprise-administrators/opentelemetry-reference, https://code.visualstudio.com/docs/agents/guides/monitoring-agents, https://docs.github.com/en/rest/copilot/copilot-usage-metrics

**Copilot CLI configuration**
- `COPILOT_OTEL_ENABLED=true`, or set `OTEL_EXPORTER_OTLP_ENDPOINT`.
- `OTEL_EXPORTER_OTLP_PROTOCOL` defaults to `http/json`.

**VS Code configuration**
- Settings: `github.copilot.chat.otel.{enabled, exporterType, otlpEndpoint, captureContent}`.

**Spans**
- `invoke_agent`, `chat {model}`, `execute_tool`.

**Metrics** follow GenAI semconv v0.1:
- `gen_ai.client.inference.usage.*`
- `gen_ai.invoke_agent.duration`
- `github.copilot.code.lines_added` and `lines_removed`
- `github.copilot.tool.call.count`

**Cost**
- `github.copilot.cost` is a **billing multiplier**, not dollars.
- `github.copilot.nano_aiu` is on the root span.

**Content capture**
- Set with `OTEL_INSTRUMENTATION_GENAI_CAPTURE_CONTENT`.

**Usage metrics REST API**
- `GET /enterprises/{e}/copilot/metrics/reports/...` returns signed NDJSON URLs.
- The legacy API was shut down on 2026-04-02.

## Cursor (Enterprise)

Source: https://cursor.com/docs/enterprise/opentelemetry-export (pre-GA)

**Delivery**
- Cursor's servers push to your public endpoint.
- Transport is OTLP/HTTP protobuf only, to `/v1/metrics` and `/v1/logs`.

**Resource attributes**
- `cursor.team.id`, `cursor.user.email`, `cursor.surface`.

**Metrics**
- `cursor.token.usage`, `cursor.tool.calls` and `cursor.cost.usage` (an estimate).
- Temporality is delta.

**Logs**
- `cursor.api.request`, `api.error`
- `conversation.user_message`, `assistant_message`, `tool_io`
- `tool_decision`

**Deduplication and joins**
- Delivery is at-least-once; deduplicate on `cursor.event.id`.
- Join on `cursor.conversation.id` and `cursor.usage_event.id`.

## Kiro and Amazon Q Developer (Enterprise)

Source: https://kiro.dev/docs/enterprise/monitor-and-track/user-activity/opentelemetry/

- Cloud push over gRPC (the default) or HTTP/protobuf.
- Daily metrics: `kiro.daily.{credits, messages, conversations, model_credits, tool_calls}`.
- Real-time logs: one record per LLM request or tool call, with no content.
- Attributes: `kiro.user.id`, `kiro.user.email`, `kiro.client.type`, `kiro.model.name`.

## OpenCode, Goose and Cline

**OpenCode**
- Source: https://opencode.ai/docs/troubleshooting
- Sends traces and logs when `OTEL_EXPORTER_OTLP_ENDPOINT` is set.
- `experimental.openTelemetry` adds Vercel AI SDK `ai.*` spans, which include prompt text.
- Known to produce high volume.

**Goose**
- Source: https://goose-docs.ai/docs/guides/environment-variables/
- Uses the standard `OTEL_*` variables over HTTP.
- Emits `gen_ai.*` content, gated by `OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT`.
- Span and metric names *(unverified)*.

**Cline**
- Source: https://docs.cline.bot/enterprise-solutions/monitoring/opentelemetry-events
- Sends log events only.
- Events: `task.created`, `task.completed`, `task.tokens` (with cost), `task.tool_used` (auto_approved), `task.ai_output.accepted` and `rejected`.
- Session key is `task_id`.
- Only the VS Code extension sends these.

## Harnesses without OTel

**Continue**
- Source: https://docs.continue.dev/reference#data
- The `data:` destination sends HTTP JSON POSTs or writes `file://` JSONL. Schemas 0.1.0 and 0.2.0.
- Events include `tokensGenerated`, `toolUsage` (accepted), `editOutcome` and others.

**Aider**
- Source: https://aider.chat/docs/config/options.html
- `--analytics-log` writes JSONL.
- The PostHog host can be overridden.
- `--llm-history-file` records model calls.
- Calls go through LiteLLM, so `OPENAI_API_BASE` routes them through a proxy.

**Amp**
- `--stream-json` *(unverified that no OTel exists)*.

**Roo Code**
- Local task JSON only *(unverified)*.

**Windsurf / Devin Desktop**
- Analytics REST API, v1 POST with `service_key`, and v2 alpha.

## Conventions

**OTel GenAI semconv v0.1.0**
- Source: https://github.com/open-telemetry/semantic-conventions-genai
- Status: Development.
- Spans: `chat {model}`, `invoke_agent`, `execute_tool {tool}`.
- Usage attributes: `gen_ai.usage.{input,output,cache_read.input,cache_write.input,reasoning.output}_tokens`.
- `gen_ai.client.token.usage` is replaced by `gen_ai.client.inference.usage.*`.
- There is no convention for cost or for human accept/reject decisions.

**OpenInference**
- Attributes: `llm.*`, `openinference.span.kind`, `session.id`.

**Langfuse**
- Accepts OTLP/HTTP only, at `/api/public/otel`.
- Maps `gen_ai.*` and OpenInference attributes, and adds `langfuse.*`.

**OpenLLMetry**
- Uses `gen_ai.*` plus older `gen_ai.prompt.N.*` and `traceloop.*` attributes.
