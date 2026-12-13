# Harness profiles

Every coding agent and LLM library names its telemetry differently: Claude
Code sends `input_tokens` on a `claude_code.api_request` log record, Codex
sends `input_token_count` on `codex.sse_event`, OpenInference puts
`llm.token_count.prompt` on a span, Cline sends `tokensIn`. **Harness
profiles** map all of them onto one canonical schema as the data arrives, so
the web UI, LMQL queries and the VS Code extension work the same whichever
tool produced the data.

Profiles only ever **add** canonical values. Every original attribute is kept,
and a value that is already present (for example a `gen_ai.request.model` the
client set itself) is never overwritten.

## What gets filled in

**Events** (OTLP log records, `from events()`): the canonical columns

| Column | Meaning |
|---|---|
| `event.harness` | `claude-code`, `codex`, `gemini-cli`, `qwen-code`, `copilot`, `opencode`, `goose`, `cline`, `cursor`, `kiro` |
| `event.session_id`, `event.turn_id` | session (conversation, task) and turn (prompt) of the harness |
| `event.model` | model name |
| `event.tokens_in`, `event.tokens_out`, `event.tokens_cache_read`, `event.tokens_cache_write`, `event.tokens_reasoning` | token counts, as the harness reports them |
| `event.cost_usd` | cost in US dollars, when the harness reports one |
| `event.tool_name`, `event.tool_decision` | tool and decision: `accept`, `reject`, `modify` or `auto` |
| `event.duration_ms` | duration of the call |
| `event.event_uid` | deduplication key |

plus the attributes `agent.event.kind` (`llm_call`, `llm_error`,
`tool_decision`, `tool_result`, `user_prompt`, ...), `agent.cost.basis`
(`estimate`, `billed`, `multiplier`, `unknown`), `agent.harness.name`,
`agent.harness.surface` (`cli`, `vscode`, `sdk-py`, `desktop`, ...) and
`lmstore.profile` (the profiles that matched).

**Metrics** (`from metrics()`): `metric.harness`, `metric.session_id`,
`metric.model`, `metric.type` (the token type: `input`, `output`,
`cache_read`, `cache_write`, `reasoning`), and the attribute `agent.metric`
with a canonical name (`agent.tokens`, `agent.cost.usd`, `agent.code.lines`,
`agent.sessions`, `agent.tool.calls`, ...).

**Spans** (`from spans()`): the OpenTelemetry GenAI attributes
`gen_ai.request.model`, `gen_ai.provider.name`, `gen_ai.usage.input_tokens`,
`gen_ai.usage.output_tokens`, `gen_ai.usage.cache_read.input_tokens`,
`gen_ai.usage.cache_write.input_tokens`,
`gen_ai.usage.reasoning.output_tokens`, `gen_ai.conversation.id` and
`gen_ai.tool.name`, plus `agent.event.kind`, `agent.cost.usd`,
`agent.harness.name` and `agent.turn.id`.

`agent.event.kind = "llm_call"` marks the spans that are model calls. Sum
tokens over those only: agent and chain spans often repeat their children's
usage (Copilot's `invoke_agent`, the Vercel AI SDK's `ai.generateText`).

## Built-in profiles

| Profile | Detects | Notes |
|---|---|---|
| `claude-code` | `service.name = claude-code`, `claude_code.*` | Also the Claude Agent SDK (`agent.harness.surface` = `sdk-py` / `sdk-ts`). Cost is Claude Code's client-side estimate. Beta traces are mapped too. |
| `codex` | `codex_cli_rs`, `codex_exec`, `codex.*` | Tokens from `codex.sse_event` (`response.completed`), cost from `codex.turn_cost`. Tool decisions `approved*` → `accept`, `denied`/`abort`/`timed_out` → `reject`. |
| `gemini-cli` | `gemini-cli`, `gemini_cli.*` | No cost reported. Turn = `prompt_id`. |
| `qwen-code` | `qwen-code` | As Gemini CLI. Qwen Code logs prompts by default. |
| `copilot` | `github-copilot` (CLI), `copilot-chat` (VS Code) | GenAI spans. `github.copilot.cost` is a billing multiplier and is kept as `agent.cost.multiplier`, never as dollars. |
| `opencode` | `opencode` | `LLM.stream` spans are model calls; cost from `opencode.usage.cost_usd`. |
| `goose` | `goose` | GenAI spans; no cost reported. |
| `cline` | `cline` | Accepts both the camelCase keys the extension sends (`ulid`, `tokensIn`, `totalCost`) and the documented snake_case ones. |
| `cursor` | `cursor` | Enterprise push. Deduplicated on `cursor.event.id`. |
| `kiro` | `kiro-enterprise` | Enterprise push. Usage is in credits, not tokens or dollars. |
| `vercel-ai` | `ai.*` spans | Only `doGenerate` / `doStream` spans count as model calls. |
| `langfuse` | `langfuse.*` attributes | Langfuse SDK v3+ OTel attributes, including usage and cost details. |
| `openinference` | `openinference.*`, `llm.*` | Arize OpenInference instrumentations (LangChain, LlamaIndex, DSPy, CrewAI, Haystack, OpenAI Agents, ...). An `LLM` span is a model call only when it reports token counts: LlamaIndex wraps each call in an outer `LLM` span without usage, which becomes an `llm` step instead ([#28](https://github.com/goodput-dev/lmstore/issues/28)). |
| `openllmetry` | `traceloop.*`, `llm.request.type` | Traceloop / OpenLLMetry, including the older `gen_ai.usage.prompt_tokens` names. |
| `gen-ai-semconv` | `gen_ai.*` | OpenTelemetry GenAI semantic conventions, both generations. Runs last and fills what the others left. |

Each profile file starts with the documentation it was built from:
[crates/lmql-ingest/profiles](https://github.com/goodput-dev/lmstore/tree/main/crates/lmql-ingest/profiles).
Golden OTLP fixtures for every harness, shaped from those documented formats,
are tested in `crates/lmql-ingest/tests/harness_profiles.rs`; Claude Code also
has fixtures recorded from a real session.

## Repeated deliveries

Exporters retry, and vendor push (Cursor) is at-least-once. Profiles give
such events an `event_uid` (Claude Code: session, `event.sequence` and `event.timestamp`;
Cursor: `cursor.event.id`; Kiro: message and tool-use ids). The server
remembers the most recent ids (`ingest.dedupe_window`, 200,000 by default)
and drops repeats. The window is in memory and per server process, so a
repeat that arrives after a restart, or on another ingest node, is stored
again.

## Your own profiles

Put `*.toml` files in a directory and set `ingest.profiles_dir` (or
`LMQL_INGEST_PROFILES_DIR`). A file whose `name` matches a built-in profile
replaces it. A minimal profile:

```toml
name = "my-agent"
harness = "my-agent"
priority = 100                      # harness profiles 100, conventions 10 or less

[detect]                            # any one rule is enough
service_name = ["my-agent"]
event_prefix = ["my_agent."]

[common]                            # attribute keys to try, in order
session = ["session.id"]
model = ["model"]

[[event]]
match = ["my_agent.llm_call"]       # exact names, or a prefix ending in *
kind = { default = "llm_call" }
tokens_in = ["usage.input"]
tokens_out = ["usage.output"]
cost_usd = ["usage.cost"]
cost_basis = "estimate"

[[event]]
match = ["my_agent.tool_decision"]
kind = { default = "tool_decision" }
tool_name = ["tool"]
decision = { from = ["decision"], map = { yes = "accept", no = "reject" } }

[[metric]]
match = ["my_agent.tokens"]
canonical = "agent.tokens"
type = { from = ["kind"] }

[[span]]
match = ["llm.*"]
kind = { default = "llm_call" }
[span.set]
"gen_ai.request.model" = ["my_agent.model"]
```

Keys may name record attributes, resource attributes, `body.<key>` (a field
of an object log body) or `<attribute>#<field>` (a field of an attribute
holding a JSON object, such as Langfuse's `usage_details`). Unknown keys in
a profile file are an error, so typos fail at startup.

Set `ingest.profiles = false` to store records exactly as received.
