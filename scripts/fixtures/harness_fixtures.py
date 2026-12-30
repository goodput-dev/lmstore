#!/usr/bin/env python3
"""Golden OTLP/JSON fixtures for the harness profiles.

Each fixture is shaped from the harness's documented format (and, where the
docs are thin, its open-source telemetry code); the sources are listed in the
profile files under crates/lmql-ingest/profiles/. Claude Code also has
fixtures recorded from a real session (*.pb next to these).

    python3 scripts/fixtures/harness_fixtures.py          # rewrite the files
    python3 scripts/fixtures/harness_fixtures.py --check  # fail if stale

Output: crates/lmql-ingest/tests/fixtures/harness/<harness>/<signal>.json,
valid OTLP/JSON request bodies for POST /v1/<signal>.
"""
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "crates/lmql-ingest/tests/fixtures/harness"

T0 = 1_765_000_000_000_000_000  # 2025-12-06T05:46:40Z, in ns


def ts(seconds: float) -> str:
    return str(T0 + int(seconds * 1e9))


def value(v):
    if isinstance(v, bool):
        return {"boolValue": v}
    if isinstance(v, int):
        return {"intValue": str(v)}
    if isinstance(v, float):
        return {"doubleValue": v}
    if isinstance(v, list):
        return {"arrayValue": {"values": [value(x) for x in v]}}
    return {"stringValue": str(v)}


def attrs(d):
    return [{"key": k, "value": value(v)} for k, v in d.items()]


def resource(d):
    return {"attributes": attrs(d)}


def logs(res, scope, records):
    out = []
    for i, r in enumerate(records):
        rec = {
            "timeUnixNano": ts(r.get("t", i)),
            "observedTimeUnixNano": ts(r.get("t", i)),
            "severityNumber": 9,
            "severityText": "INFO",
            "attributes": attrs(r.get("attrs", {})),
        }
        if "body" in r:
            rec["body"] = value(r["body"])
        if "event_name" in r:
            rec["eventName"] = r["event_name"]
        out.append(rec)
    return {"resourceLogs": [{"resource": resource(res), "scopeLogs": [{"scope": {"name": scope}, "logRecords": out}]}]}


def metrics(res, scope, items, temporality=1):
    """items: (name, unit, [(value, attrs), ...]); temporality 1 = delta."""
    ms = []
    for name, unit, points in items:
        ms.append({
            "name": name,
            "unit": unit,
            "sum": {
                "aggregationTemporality": temporality,
                "isMonotonic": True,
                "dataPoints": [
                    {"startTimeUnixNano": ts(0), "timeUnixNano": ts(60), "attributes": attrs(a),
                     **({"asDouble": v} if isinstance(v, float) else {"asInt": str(v)})}
                    for v, a in points
                ],
            },
        })
    return {"resourceMetrics": [{"resource": resource(res), "scopeMetrics": [{"scope": {"name": scope}, "metrics": ms}]}]}


def traces(res, scope, spans):
    # One trace per fixture: the id is derived from the service and first span
    import hashlib

    trace = hashlib.sha256((str(res) + spans[0]["name"]).encode()).hexdigest()[:32]
    out = []
    for i, s in enumerate(spans):
        span = {
            "traceId": trace,
            "spanId": f"{i + 1:016x}",
            "name": s["name"],
            "kind": s.get("kind", 1),
            "startTimeUnixNano": ts(s.get("start", i)),
            "endTimeUnixNano": ts(s.get("start", i) + s.get("dur", 0.5)),
            "attributes": attrs(s.get("attrs", {})),
            "status": {},
        }
        if "parent" in s:
            span["parentSpanId"] = f"{s['parent']:016x}"
        out.append(span)
    return {"resourceSpans": [{"resource": resource(res), "scopeSpans": [{"scope": {"name": scope}, "spans": out}]}]}


FIXTURES = {}

# --- Claude Code: beta traces, and the Agent SDK (same binary, sdk-py) ------
CC = {"service.name": "claude-code", "service.version": "2.1.40"}
FIXTURES["claude-code/traces.json"] = traces(CC, "com.anthropic.claude_code.tracing", [
    {"name": "claude_code.interaction", "dur": 4, "attrs": {"session.id": "cc-session-1", "prompt.id": "cc-prompt-1", "span.type": "interaction", "interaction.sequence": 1}},
    {"name": "claude_code.llm_request", "parent": 1, "start": 0.1, "dur": 1.2, "attrs": {
        "session.id": "cc-session-1", "prompt.id": "cc-prompt-1", "span.type": "llm_request", "model": "claude-sonnet-4-5",
        "gen_ai.system": "anthropic", "gen_ai.request.model": "claude-sonnet-4-5", "input_tokens": 12, "output_tokens": 48,
        "cache_read_tokens": 15000, "cache_creation_tokens": 320, "duration_ms": 1200, "ttft_ms": 400}},
    {"name": "claude_code.tool", "parent": 1, "start": 1.5, "dur": 2, "attrs": {"session.id": "cc-session-1", "span.type": "tool", "tool_name": "Bash"}},
    {"name": "claude_code.tool.blocked_on_user", "parent": 3, "start": 1.5, "dur": 1, "attrs": {"session.id": "cc-session-1", "decision": "accept", "source": "user_temporary"}},
])
FIXTURES["claude-code-agent-sdk/logs.json"] = logs({**CC, "service.name": "claude-code"}, "com.anthropic.claude_code.events", [
    {"body": "claude_code.user_prompt", "attrs": {"event.name": "user_prompt", "session.id": "sdk-session-1", "prompt.id": "sdk-prompt-1", "event.sequence": 1, "event.timestamp": "2025-12-06T05:46:40.000Z", "app.entrypoint": "sdk-py", "prompt_length": 42, "prompt": "<REDACTED>"}},
    {"body": "claude_code.api_request", "attrs": {"event.name": "api_request", "session.id": "sdk-session-1", "prompt.id": "sdk-prompt-1", "event.sequence": 2, "event.timestamp": "2025-12-06T05:46:41.000Z", "app.entrypoint": "sdk-py", "model": "claude-haiku-4-5", "input_tokens": 30, "output_tokens": 12, "cache_read_tokens": 0, "cache_creation_tokens": 1800, "cost_usd": 0.00261, "duration_ms": 900, "ttft_ms": 300}},
    {"body": "claude_code.tool_decision", "attrs": {"event.name": "tool_decision", "session.id": "sdk-session-1", "prompt.id": "sdk-prompt-1", "event.sequence": 3, "event.timestamp": "2025-12-06T05:46:42.000Z", "app.entrypoint": "sdk-py", "tool_name": "Write", "decision": "reject", "source": "config"}},
    # An exporter retry: the same event (session, sequence, timestamp) delivered again
    {"body": "claude_code.tool_decision", "attrs": {"event.name": "tool_decision", "session.id": "sdk-session-1", "prompt.id": "sdk-prompt-1", "event.sequence": 3, "event.timestamp": "2025-12-06T05:46:42.000Z", "app.entrypoint": "sdk-py", "tool_name": "Write", "decision": "reject", "source": "config"}},
])

# --- Codex -------------------------------------------------------------------
CODEX = {"service.name": "codex_cli_rs", "service.version": "0.98.0", "env": "dev"}
cx = {"conversation.id": "codex-conv-1", "model": "gpt-5-codex", "app.version": "0.98.0", "originator": "codex_cli_rs", "terminal.type": "xterm"}
FIXTURES["codex/logs.json"] = logs(CODEX, "codex_otel", [
    {"attrs": {**cx, "event.name": "codex.conversation_starts", "provider_name": "openai", "approval_policy": "on-request"}},
    {"attrs": {**cx, "event.name": "codex.user_prompt", "prompt_length": 30, "prompt": "[REDACTED]"}},
    {"attrs": {**cx, "event.name": "codex.api_request", "attempt": 1, "status": 200, "success": True, "duration_ms": 2100}},
    {"attrs": {**cx, "event.name": "codex.sse_event", "event.kind": "response.created"}},
    {"attrs": {**cx, "event.name": "codex.sse_event", "event.kind": "response.completed", "input_token_count": 8200, "output_token_count": 640, "cached_token_count": 6000, "cache_write_token_count": 0, "reasoning_token_count": 256, "ttft_ms": 700}},
    {"attrs": {**cx, "event.name": "codex.tool_decision", "tool_name": "shell", "call_id": "call_1", "decision": "approved_for_session", "source": "user"}},
    {"attrs": {**cx, "event.name": "codex.tool_decision", "tool_name": "apply_patch", "call_id": "call_2", "decision": "denied", "source": "user"}},
    {"attrs": {**cx, "event.name": "codex.tool_result", "tool_name": "shell", "call_id": "call_1", "duration_ms": 350, "success": True}},
    {"attrs": {**cx, "event.name": "codex.turn_cost", "turn.id": "turn-1", "usage.estimated_usd": "0.01665", "turn.interrupted": False}},
])
FIXTURES["codex/metrics.json"] = metrics(CODEX, "codex_otel", [
    ("codex.turn.token_usage", "", [(8200, {"token_type": "input", "model": "gpt-5-codex"}), (6000, {"token_type": "cached_input", "model": "gpt-5-codex"}), (640, {"token_type": "output", "model": "gpt-5-codex"}), (256, {"token_type": "reasoning_output", "model": "gpt-5-codex"})]),
    ("codex.turn.cost_microusd", "", [(16650, {"turn.id": "turn-1", "conversation.id": "codex-conv-1", "model": "gpt-5-codex"})]),
    ("codex.tool.call", "", [(1, {"tool": "shell", "success": "true", "model": "gpt-5-codex"})]),
], temporality=2)

# --- Gemini CLI ----------------------------------------------------------------
GEM = {"service.name": "gemini-cli", "service.version": "v22.11.0", "session.id": "gem-session-1"}
g = {"session.id": "gem-session-1", "installation.id": "inst-1", "interactive": True}
FIXTURES["gemini-cli/logs.json"] = logs(GEM, "gemini-cli", [
    {"body": "User prompt. Length: 25.", "attrs": {**g, "event.name": "gemini_cli.user_prompt", "prompt_length": 25, "prompt_id": "gem-prompt-1"}},
    {"body": "API request to gemini-2.5-pro.", "attrs": {**g, "event.name": "gemini_cli.api_request", "model": "gemini-2.5-pro", "prompt_id": "gem-prompt-1"}},
    {"body": "API response from gemini-2.5-pro. Status: 200. Duration: 3100ms.", "attrs": {**g, "event.name": "gemini_cli.api_response", "model": "gemini-2.5-pro", "status_code": 200, "duration_ms": 3100, "input_token_count": 9100, "output_token_count": 410, "cached_content_token_count": 4000, "thoughts_token_count": 900, "tool_token_count": 0, "total_token_count": 10410, "prompt_id": "gem-prompt-1"}},
    {"body": "Tool call: read_file. Decision: accept. Success: true. Duration: 12ms.", "attrs": {**g, "event.name": "gemini_cli.tool_call", "function_name": "read_file", "duration_ms": 12, "success": True, "decision": "accept", "prompt_id": "gem-prompt-1", "tool_type": "native"}},
    {"body": "Tool call: run_shell_command. Decision: reject.", "attrs": {**g, "event.name": "gemini_cli.tool_call", "function_name": "run_shell_command", "duration_ms": 0, "success": False, "decision": "reject", "prompt_id": "gem-prompt-1", "tool_type": "native"}},
])
FIXTURES["gemini-cli/metrics.json"] = metrics(GEM, "gemini-cli", [
    ("gemini_cli.token.usage", "", [(9100, {"model": "gemini-2.5-pro", "type": "input", "session.id": "gem-session-1"}), (410, {"model": "gemini-2.5-pro", "type": "output", "session.id": "gem-session-1"}), (900, {"model": "gemini-2.5-pro", "type": "thought", "session.id": "gem-session-1"}), (4000, {"model": "gemini-2.5-pro", "type": "cache", "session.id": "gem-session-1"})]),
    ("gen_ai.client.token.usage", "{token}", [(9100, {"gen_ai.token.type": "input", "gen_ai.request.model": "gemini-2.5-pro"})]),
], temporality=2)
FIXTURES["gemini-cli/traces.json"] = traces(GEM, "gemini-cli", [
    {"name": "agent_call", "dur": 4, "attrs": {"gen_ai.operation.name": "invoke_agent", "gen_ai.agent.name": "gemini-cli", "gen_ai.conversation.id": "gem-session-1"}},
    {"name": "llm_call", "parent": 1, "dur": 3, "attrs": {"gen_ai.operation.name": "generate_content", "gen_ai.request.model": "gemini-2.5-pro", "gen_ai.response.model": "gemini-2.5-pro", "gen_ai.usage.input_tokens": 9100, "gen_ai.usage.output_tokens": 410, "gen_ai.conversation.id": "gem-session-1"}},
    {"name": "tool_call", "parent": 1, "start": 3.2, "dur": 0.1, "attrs": {"gen_ai.operation.name": "execute_tool", "gen_ai.tool.name": "read_file", "gen_ai.conversation.id": "gem-session-1"}},
])

# --- Qwen Code -----------------------------------------------------------------
QW = {"service.name": "qwen-code", "service.version": "0.6.0", "session.id": "qwen-session-1"}
q = {"session.id": "qwen-session-1"}
FIXTURES["qwen-code/logs.json"] = logs(QW, "qwen-code", [
    {"body": "API response", "attrs": {**q, "event.name": "qwen-code.api_response", "event.timestamp": "2025-12-06T05:46:40Z", "model": "qwen3-coder-plus", "status_code": 200, "duration_ms": 2500, "input_token_count": 5000, "output_token_count": 300, "cached_content_token_count": 2000, "thoughts_token_count": 0, "total_token_count": 5300, "prompt_id": "qwen-prompt-1"}},
    {"body": "Tool call", "attrs": {**q, "event.name": "qwen-code.tool_call", "function_name": "edit", "duration_ms": 30, "success": True, "decision": "auto_accept", "prompt_id": "qwen-prompt-1"}},
])
FIXTURES["qwen-code/traces.json"] = traces(QW, "qwen-code", [
    {"name": "qwen-code.interaction", "dur": 3, "attrs": {"gen_ai.operation.name": "invoke_agent", "gen_ai.agent.name": "qwen-code", "gen_ai.conversation.id": "qwen-session-1", "session.id": "qwen-session-1", "qwen-code.prompt_id": "qwen-prompt-1"}},
    {"name": "qwen-code.llm_request", "parent": 1, "dur": 2.5, "attrs": {"gen_ai.provider.name": "dashscope", "gen_ai.request.model": "qwen3-coder-plus", "gen_ai.usage.input_tokens": 5000, "gen_ai.usage.output_tokens": 300, "gen_ai.usage.cache_read.input_tokens": 2000, "gen_ai.usage.cache_creation.input_tokens": 100, "gen_ai.conversation.id": "qwen-session-1", "qwen-code.prompt_id": "qwen-prompt-1"}},
])

# --- GitHub Copilot CLI and VS Code -------------------------------------------
CP = {"service.name": "github-copilot", "service.version": "1.0.12"}
FIXTURES["copilot-cli/traces.json"] = traces(CP, "github.copilot", [
    {"name": "invoke_agent", "dur": 6, "attrs": {"gen_ai.operation.name": "invoke_agent", "gen_ai.provider.name": "github", "gen_ai.agent.name": "copilot", "gen_ai.conversation.id": "cp-conv-1", "gen_ai.request.model": "claude-sonnet-4.5", "gen_ai.usage.input_tokens": 21000, "gen_ai.usage.output_tokens": 900, "gen_ai.usage.cache_read.input_tokens": 15000, "github.copilot.turn_count": 2, "github.copilot.cost": 1.0, "github.copilot.nano_aiu": 2000000}},
    {"name": "chat claude-sonnet-4.5", "kind": 3, "parent": 1, "dur": 2, "attrs": {"gen_ai.operation.name": "chat", "gen_ai.provider.name": "github", "gen_ai.request.model": "claude-sonnet-4.5", "gen_ai.response.model": "claude-sonnet-4.5", "gen_ai.conversation.id": "cp-conv-1", "gen_ai.usage.input_tokens": 10000, "gen_ai.usage.output_tokens": 400, "gen_ai.usage.cache_read.input_tokens": 7000, "gen_ai.usage.cache_write.input_tokens": 500, "github.copilot.turn_id": "cp-turn-1"}},
    {"name": "execute_tool bash", "parent": 1, "start": 2.1, "dur": 1, "attrs": {"gen_ai.operation.name": "execute_tool", "gen_ai.tool.name": "bash", "gen_ai.tool.call.id": "tc_1"}},
    {"name": "chat claude-sonnet-4.5", "kind": 3, "parent": 1, "start": 3.2, "dur": 2, "attrs": {"gen_ai.operation.name": "chat", "gen_ai.provider.name": "github", "gen_ai.request.model": "claude-sonnet-4.5", "gen_ai.conversation.id": "cp-conv-1", "gen_ai.usage.input_tokens": 11000, "gen_ai.usage.output_tokens": 500, "gen_ai.usage.cache_read.input_tokens": 8000, "github.copilot.turn_id": "cp-turn-2"}},
])
FIXTURES["copilot-cli/metrics.json"] = metrics(CP, "github.copilot", [
    ("gen_ai.client.inference.usage.input_tokens", "{token}", [(21000, {"gen_ai.request.model": "claude-sonnet-4.5"})]),
    ("github.copilot.code.lines_added", "{line}", [(42, {})]),
])
VS = {"service.name": "copilot-chat", "service.version": "0.38.0", "session.id": "vscode-window-1"}
FIXTURES["copilot-vscode/traces.json"] = traces(VS, "copilot-chat", [
    {"name": "invoke_agent copilot", "dur": 5, "attrs": {"gen_ai.operation.name": "invoke_agent", "gen_ai.agent.name": "copilot", "gen_ai.conversation.id": "vs-conv-1", "gen_ai.usage.input_tokens": 8000, "gen_ai.usage.output_tokens": 300}},
    {"name": "chat gpt-5-mini", "kind": 3, "parent": 1, "dur": 2, "attrs": {"gen_ai.operation.name": "chat", "gen_ai.request.model": "gpt-5-mini", "gen_ai.conversation.id": "vs-conv-1", "gen_ai.usage.input_tokens": 8000, "gen_ai.usage.output_tokens": 300, "gen_ai.usage.cache_read.input_tokens": 3000, "gen_ai.usage.cache_creation.input_tokens": 200, "gen_ai.usage.reasoning_tokens": 64}},
    {"name": "execute_tool read_file", "parent": 1, "start": 2.5, "dur": 0.1, "attrs": {"gen_ai.operation.name": "execute_tool", "gen_ai.tool.name": "read_file"}},
])
FIXTURES["copilot-vscode/logs.json"] = logs(VS, "copilot-chat", [
    {"body": "copilot_chat.session.start", "attrs": {"event.name": "copilot_chat.session.start", "session.id": "vscode-window-1", "gen_ai.request.model": "gpt-5-mini", "gen_ai.agent.name": "copilot"}},
    {"body": "copilot_chat.tool.call: read_file", "attrs": {"event.name": "copilot_chat.tool.call", "gen_ai.tool.name": "read_file", "duration_ms": 95, "success": True}},
])

# --- OpenCode, Goose -----------------------------------------------------------
OC = {"service.name": "opencode", "service.version": "1.2.0", "opencode.client": "cli", "service.instance.id": "run-1"}
FIXTURES["opencode/traces.json"] = traces(OC, "opencode", [
    {"name": "SessionStep.attempt", "dur": 4, "attrs": {"gen_ai.provider.name": "anthropic", "gen_ai.request.model": "claude-sonnet-4-5", "gen_ai.agent.name": "build", "opencode.retry.attempt": 0, "opencode.usage.cost_usd": 0.0213, "session.id": "ses_oc1"}},
    {"name": "LLM.stream", "kind": 3, "parent": 1, "dur": 3, "attrs": {"gen_ai.provider.name": "anthropic", "gen_ai.request.model": "claude-sonnet-4-5", "gen_ai.usage.input_tokens": 4200, "gen_ai.usage.output_tokens": 650, "gen_ai.usage.cache_read.input_tokens": 3000, "gen_ai.usage.cache_creation.input_tokens": 1000, "opencode.llm.first_output_ms": 800, "session.id": "ses_oc1"}},
])
GO = {"service.name": "goose", "service.namespace": "goose", "service.version": "1.10.0"}
FIXTURES["goose/traces.json"] = traces(GO, "goose", [
    {"name": "stream_response_from_provider", "kind": 3, "dur": 2, "attrs": {"gen_ai.operation.name": "chat", "gen_ai.provider.name": "openai", "gen_ai.request.model": "gpt-4.1", "gen_ai.response.model": "gpt-4.1", "gen_ai.usage.input_tokens": 3100, "gen_ai.usage.output_tokens": 220, "gen_ai.conversation.id": "goose-session-1", "session.id": "goose-session-1"}},
    {"name": "execute_tool", "start": 2.2, "dur": 0.4, "attrs": {"gen_ai.operation.name": "execute_tool", "gen_ai.tool.name": "developer__shell", "gen_ai.conversation.id": "goose-session-1", "session.id": "goose-session-1"}},
])

# --- Cline ---------------------------------------------------------------------
CL = {"service.name": "cline", "service.version": "3.40.0"}
FIXTURES["cline/logs.json"] = logs(CL, "cline", [
    {"body": "task.created", "attrs": {"distinct_id": "user-1", "ulid": "01JCLINETASK", "apiProvider": "anthropic"}},
    {"body": "task.tokens", "attrs": {"distinct_id": "user-1", "ulid": "01JCLINETASK", "tokensIn": 120, "tokensOut": 350, "cacheWriteTokens": 4000, "cacheReadTokens": 9000, "totalCost": 0.0242, "provider": "anthropic", "model": "claude-sonnet-4-5"}},
    {"body": "task.tool_used", "attrs": {"distinct_id": "user-1", "ulid": "01JCLINETASK", "tool": "write_to_file", "modelId": "claude-sonnet-4-5", "autoApproved": False, "success": True}},
    {"body": "task.ai_output.rejected", "attrs": {"distinct_id": "user-1", "ulid": "01JCLINETASK"}},
])
FIXTURES["cline/metrics.json"] = metrics(CL, "cline", [
    ("cline.tokens.input.total", "", [(120, {"model": "claude-sonnet-4-5"})]),
    ("cline.cost.total", "", [(0.0242, {"model": "claude-sonnet-4-5"})]),
])

# --- Cursor (server push) --------------------------------------------------------
CU = {"service.name": "cursor", "service.version": "2.3.0", "cursor.team.id": 4242, "cursor.surface": "desktop", "cursor.user.email": "dev@example.com"}
cu = {"cursor.conversation.id": "cur-conv-1", "cursor.model.name": "claude-4.5-sonnet", "cursor.usage_event.id": "ue-1"}
FIXTURES["cursor/logs.json"] = logs(CU, "cursor.telemetry", [
    {"body": "api_request", "event_name": "cursor.api.request", "attrs": {**cu, "cursor.event.id": "evt-1", "cursor.request.id": "req-1", "cursor.api.request.input_tokens": 3000, "cursor.api.request.output_tokens": 500, "cursor.api.request.cache_read_tokens": 20000, "cursor.api.request.cache_creation_tokens": 800, "cursor.api.billable": True}},
    # At-least-once delivery: the same event again
    {"body": "api_request", "event_name": "cursor.api.request", "attrs": {**cu, "cursor.event.id": "evt-1", "cursor.request.id": "req-1", "cursor.api.request.input_tokens": 3000, "cursor.api.request.output_tokens": 500, "cursor.api.request.cache_read_tokens": 20000, "cursor.api.request.cache_creation_tokens": 800, "cursor.api.billable": True}},
    {"body": "api_error", "event_name": "cursor.api.error", "attrs": {**cu, "cursor.event.id": "evt-2", "cursor.api.billable": False}},
])
FIXTURES["cursor/metrics.json"] = metrics(CU, "cursor.telemetry", [
    ("cursor.token.usage", "{token}", [(3000, {"cursor.token.type": "input", "cursor.model.name": "claude-4.5-sonnet", "cursor.api.status": "success"}), (800, {"cursor.token.type": "cache_creation", "cursor.model.name": "claude-4.5-sonnet", "cursor.api.status": "success"})]),
    ("cursor.cost.usage", "USD", [(0.0213, {"cursor.model.name": "claude-4.5-sonnet", "cursor.api.status": "success"})]),
])

# --- Kiro (server push) --------------------------------------------------------
KI = {"service.name": "kiro-enterprise", "kiro.profile.id": "prof-1", "kiro.account.id": "111122223333"}
ki = {"kiro.user.id": "kuser-1", "kiro.client.type": "KIRO_IDE", "kiro.client.version": "0.9.0", "kiro.conversation.id": "kiro-conv-1"}
FIXTURES["kiro/logs.json"] = logs(KI, "kiro.enterprise.events", [
    {"body": "kiro.enterprise.event", "event_name": "kiro.chat.message", "attrs": {**ki, "kiro.event.name": "kiro.chat.message", "kiro.message.id": "msg-1", "kiro.model.name": "claude-sonnet-4.5", "kiro.credits.used": 1.25, "kiro.tool_call_count": 1, "kiro.response.duration_ms": 5200}},
    {"body": "kiro.enterprise.event", "attrs": {**ki, "kiro.event.name": "kiro.tool.call", "kiro.tool.use.id": "tu-1", "kiro.message.id": "msg-1", "kiro.tool.name": "fsWrite", "kiro.tool.kind": "BUILTIN", "kiro.tool.outcome": "ABORT", "kiro.error.type": "denied_by_user", "kiro.tool.duration_ms": 0}},
])
FIXTURES["kiro/metrics.json"] = metrics(KI, "kiro.enterprise.metrics", [
    ("kiro.daily.credits", "", [(37.5, {"kiro.user.id": "kuser-1", "kiro.client.type": "KIRO_IDE", "date": "2025-12-05"})]),
    ("kiro.daily.messages", "", [(30, {"kiro.user.id": "kuser-1", "kiro.client.type": "KIRO_IDE", "date": "2025-12-05"})]),
])

# --- LLM-app conventions ---------------------------------------------------------
FIXTURES["openinference/traces.json"] = traces({"service.name": "rag-app"}, "openinference.instrumentation.langchain", [
    {"name": "RunnableSequence", "dur": 2, "attrs": {"openinference.span.kind": "CHAIN", "session.id": "oi-session-1"}},
    {"name": "ChatOpenAI", "kind": 3, "parent": 1, "dur": 1.5, "attrs": {"openinference.span.kind": "LLM", "llm.model_name": "gpt-4o-mini", "llm.provider": "openai", "llm.system": "openai", "llm.token_count.prompt": 210, "llm.token_count.completion": 35, "llm.token_count.total": 245, "llm.token_count.prompt_details.cache_read": 128, "llm.cost.total": 0.0000525, "session.id": "oi-session-1"}},
])
FIXTURES["openllmetry/traces.json"] = traces({"service.name": "support-bot"}, "opentelemetry.instrumentation.anthropic", [
    {"name": "support.workflow", "dur": 2, "attrs": {"traceloop.span.kind": "workflow", "traceloop.workflow.name": "support", "traceloop.association.properties.session_id": "ol-session-1"}},
    {"name": "anthropic.chat", "kind": 3, "parent": 1, "dur": 1.2, "attrs": {"llm.request.type": "chat", "gen_ai.system": "Anthropic", "gen_ai.request.model": "claude-haiku-4-5", "gen_ai.response.model": "claude-haiku-4-5", "gen_ai.usage.prompt_tokens": 90, "gen_ai.usage.completion_tokens": 20, "gen_ai.usage.cache_read_input_tokens": 0, "llm.usage.total_tokens": 110, "traceloop.association.properties.session_id": "ol-session-1"}},
])
FIXTURES["vercel-ai/traces.json"] = traces({"service.name": "next-app"}, "ai", [
    {"name": "ai.generateText", "dur": 2, "attrs": {"operation.name": "ai.generateText", "ai.model.id": "gpt-4o-mini", "ai.model.provider": "openai.chat", "ai.usage.inputTokens": 50, "ai.usage.outputTokens": 10, "ai.telemetry.metadata.sessionId": "va-session-1"}},
    {"name": "ai.generateText.doGenerate", "kind": 3, "parent": 1, "dur": 1.8, "attrs": {"operation.name": "ai.generateText.doGenerate", "ai.model.id": "gpt-4o-mini", "ai.model.provider": "openai.chat", "ai.usage.inputTokens": 50, "ai.usage.outputTokens": 10, "gen_ai.system": "openai.chat", "gen_ai.request.model": "gpt-4o-mini", "ai.telemetry.metadata.sessionId": "va-session-1"}},
])
FIXTURES["gen-ai-semconv/traces.json"] = traces({"service.name": "agents-app"}, "opentelemetry.instrumentation.openai_v2", [
    {"name": "invoke_agent triage", "dur": 2, "attrs": {"gen_ai.operation.name": "invoke_agent", "gen_ai.agent.name": "triage", "gen_ai.conversation.id": "ga-conv-1"}},
    {"name": "chat gpt-4o-mini", "kind": 3, "parent": 1, "dur": 1, "attrs": {"gen_ai.operation.name": "chat", "gen_ai.system": "openai", "gen_ai.request.model": "gpt-4o-mini", "gen_ai.response.model": "gpt-4o-mini-2024-07-18", "gen_ai.usage.input_tokens": 70, "gen_ai.usage.output_tokens": 12, "gen_ai.conversation.id": "ga-conv-1"}},
])


# Agent Framework 1.29.0, shaped after a mock chat -> tool -> chat run with
# sensitive telemetry disabled. The provider-side session ID is on the agent.
AF = {"service.name": "agent-framework-demo"}
AF_SCOPE = "agent_framework"
def af_usage(inputs, outputs):
    return {"gen_ai.usage.input_tokens": inputs, "gen_ai.usage.output_tokens": outputs}

af_chat = {"gen_ai.operation.name": "chat", "gen_ai.request.model": "fixture",
           "gen_ai.provider.name": "openai"}
FIXTURES["agent-framework/traces.json"] = traces(AF, AF_SCOPE, [
    {"name": "invoke_agent demo", "dur": 4, "attrs": {"gen_ai.operation.name": "invoke_agent",
        "gen_ai.agent.name": "demo", "gen_ai.conversation.id": "service-session", **af_usage(30, 8)}},
    {"name": "chat fixture", "kind": 3, "parent": 1, "start": 0.1, "attrs": {**af_chat, **af_usage(11, 5)}},
    {"name": "execute_tool double", "parent": 1, "start": 1, "attrs": {
        "gen_ai.operation.name": "execute_tool", "gen_ai.tool.name": "double"}},
    {"name": "chat fixture", "kind": 3, "parent": 1, "start": 2, "attrs": {**af_chat, **af_usage(19, 3)}},
])
# Two cumulative histogram points describe the same calls, by token type.
FIXTURES["agent-framework/metrics.json"] = {"resourceMetrics": [{
    "resource": resource(AF), "scopeMetrics": [{"scope": {"name": AF_SCOPE}, "metrics": [{
        "name": "gen_ai.client.token.usage", "unit": "{token}", "histogram": {
            "aggregationTemporality": 2, "dataPoints": [
                {"attributes": attrs({"gen_ai.token.type": token_type, "gen_ai.request.model": "fixture"}),
                 "startTimeUnixNano": ts(0), "timeUnixNano": ts(4), "count": "2",
                 "sum": total, "explicitBounds": [], "bucketCounts": ["2"]}
                for token_type, total in [("input", 30), ("output", 8)]
            ]}
    }]}]
}]}


def main():
    check = "--check" in sys.argv
    stale = []
    for rel, body in sorted(FIXTURES.items()):
        path = OUT / rel
        text = json.dumps(body, indent=1) + "\n"
        if check:
            if not path.exists() or path.read_text() != text:
                stale.append(rel)
            continue
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
    if stale:
        sys.exit("stale fixtures (run scripts/fixtures/harness_fixtures.py): " + ", ".join(stale))
    print(f"{len(FIXTURES)} fixtures {'up to date' if check else 'written'}")


if __name__ == "__main__":
    main()
