#!/usr/bin/env python3
"""Run an example against simllm and LMStore, then check what LMStore stored.

For each example this runs the real library (with uv for Python, node for
TypeScript), waits for its spans to be queryable, and asserts the mapping:
model calls are marked `agent.event.kind = llm_call` and carry the canonical
GenAI attributes (model, input and output tokens), the expected profile
matched, and the session id reached `gen_ai.conversation.id`.

    python3 examples/check.py openai-python langchain ...   # some
    python3 examples/check.py --all                          # every example

Environment:
  LMSTORE_URL                  LMStore HTTP API (default http://127.0.0.1:8080)
  LMSTORE_API_KEY              API key for queries, if the server needs one
  OTEL_EXPORTER_OTLP_ENDPOINT  LMStore OTLP/HTTP (default http://127.0.0.1:4318)
  SIMLLM_URL                   simllm (default http://127.0.0.1:8081)
  LMSTORE_PROJECT              project to query (default: the server's; with
                               --no-auth each service is its own project and
                               queries without a project see all of them)
"""
import json
import os
import subprocess
import sys
import time
import urllib.request
import uuid
from dataclasses import dataclass, field
from pathlib import Path

HERE = Path(__file__).resolve().parent
LMSTORE = os.environ.get("LMSTORE_URL", "http://127.0.0.1:8080").rstrip("/")
OTLP = os.environ.get("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:4318").rstrip("/")
SIMLLM = os.environ.get("SIMLLM_URL", "http://127.0.0.1:8081").rstrip("/")


@dataclass
class Example:
    cmd: list
    profile: str  # a profile that must have matched some span
    min_calls: int = 1
    session: bool = True  # the session id must reach gen_ai.conversation.id
    env: dict = field(default_factory=dict)
    cwd: Path = HERE


def py(script, **kw):
    return Example(["uv", "run", "--quiet", "--script", str(HERE / "python" / script)], **kw)


def ts(script, **kw):
    # Node 22.18+ runs TypeScript directly (type stripping)
    return Example(["node", str(HERE / "typescript" / script)], cwd=HERE / "typescript", **kw)


EXAMPLES = {
    "openai-python": py("openai_sdk.py", profile="gen-ai-semconv", min_calls=2),
    "anthropic-python": py("anthropic_sdk.py", profile="openllmetry", env={"EXAMPLE_MODEL": "claude-3-sonnet"}),
    "langchain": py("langchain_app.py", profile="openinference", min_calls=3),
    "llamaindex": py("llamaindex_app.py", profile="openinference", min_calls=2),
    "openai-agents": py("openai_agents.py", profile="openinference"),
    "pydantic-ai": py("pydantic_ai_app.py", profile="gen-ai-semconv"),
    "dspy": py("dspy_app.py", profile="openinference"),
    "crewai": py("crewai_app.py", profile="openinference"),
    "haystack": py("haystack_app.py", profile="openinference"),
    "litellm": py("litellm_callback.py", profile="gen-ai-semconv", session=False),
    "openllmetry": py("openllmetry_app.py", profile="openllmetry"),
    "openai-ts": ts("openai.ts", profile="openinference"),
    "anthropic-ts": ts("anthropic.ts", profile="openinference", env={"EXAMPLE_MODEL": "claude-3-sonnet"}),
    "vercel-ai": ts("vercel-ai.ts", profile="gen-ai-semconv"),  # AI SDK 7 emits GenAI semconv; <=6 (ai.*) maps through the vercel-ai profile
    "mastra": ts("mastra.ts", profile="gen-ai-semconv", session=False),
}


def query(q: str) -> list:
    headers = {"Content-Type": "application/json"}
    if os.environ.get("LMSTORE_API_KEY"):
        headers["Authorization"] = "Bearer " + os.environ["LMSTORE_API_KEY"]
    body = {"query": q}
    if os.environ.get("LMSTORE_PROJECT"):
        body["project"] = os.environ["LMSTORE_PROJECT"]
    body = json.dumps(body).encode()
    req = urllib.request.Request(f"{LMSTORE}/query", data=body, headers=headers)
    with urllib.request.urlopen(req, timeout=30) as r:
        return json.load(r)["rows"]


ATTRS = [
    "agent.event.kind",
    "lmstore.profile",
    "gen_ai.request.model",
    "gen_ai.usage.input_tokens",
    "gen_ai.usage.output_tokens",
    "gen_ai.conversation.id",
]


def attr(row, key):
    return row.get(f"span.attributes.{key}")


def check(name: str, ex: Example) -> list:
    service = f"check-{name}-{uuid.uuid4().hex[:6]}"
    session = f"session-{uuid.uuid4().hex[:8]}"
    env = {
        **os.environ,
        "OTEL_SERVICE_NAME": service,
        "OTEL_EXPORTER_OTLP_ENDPOINT": OTLP,
        "OPENAI_BASE_URL": f"{SIMLLM}/v1",
        "OPENAI_API_KEY": "sk-simllm",
        "ANTHROPIC_BASE_URL": SIMLLM,
        "ANTHROPIC_API_KEY": "sk-simllm",
        "LMSTORE_EXAMPLE_SESSION": session,
        **ex.env,
    }
    t0 = time.time()
    run = subprocess.run(ex.cmd, env=env, cwd=ex.cwd, capture_output=True, text=True, timeout=900)
    if run.returncode != 0:
        return [f"exited {run.returncode}:\n{run.stdout[-2000:]}\n{run.stderr[-4000:]}"]
    q = (
        "from spans()\n"
        f'| where span.resource.service_name = "{service}"\n'
        f"| select span.name, {', '.join('span.attributes.' + k for k in ATTRS)}\n| limit 2000"
    )
    rows, deadline = [], time.time() + 60
    while time.time() < deadline:
        rows = query(q)
        calls = [r for r in rows if attr(r, "agent.event.kind") == "llm_call"]
        if len(calls) >= ex.min_calls:
            time.sleep(2)  # let stragglers of the same export land
            rows = query(q)
            break
        time.sleep(1)
    problems = []
    if not rows:
        return [f"no spans for service {service} after 60s (run took {time.time() - t0:.0f}s)\n{run.stderr[-2000:]}"]
    calls = [r for r in rows if attr(r, "agent.event.kind") == "llm_call"]
    if len(calls) < ex.min_calls:
        kinds = sorted({str(attr(r, 'agent.event.kind')) for r in rows})
        problems.append(f"{len(calls)} llm_call spans, expected >= {ex.min_calls} (span kinds: {kinds}; names: {sorted({r['span.name'] for r in rows})})")
    for c in calls:
        model = attr(c, "gen_ai.request.model")
        tin, tout = attr(c, "gen_ai.usage.input_tokens"), attr(c, "gen_ai.usage.output_tokens")
        if not model:
            problems.append(f"{c['span.name']}: no gen_ai.request.model")
        if not (isinstance(tin, (int, float)) and tin > 0 and isinstance(tout, (int, float)) and tout > 0):
            problems.append(f"{c['span.name']}: tokens in={tin!r} out={tout!r}")
    profiles = {p for r in rows for p in str(attr(r, "lmstore.profile") or "").split(",") if p}
    if ex.profile not in profiles:
        problems.append(f"profile {ex.profile} did not match (matched: {sorted(profiles)})")
    if ex.session and not any(attr(r, "gen_ai.conversation.id") == session for r in rows):
        problems.append(f"no span carries gen_ai.conversation.id = {session}")
    print(f"  {len(rows)} spans, {len(calls)} model calls, profiles {sorted(profiles)}")
    return problems


def main(argv):
    names = list(EXAMPLES) if "--all" in argv else [a for a in argv if not a.startswith("-")]
    unknown = [n for n in names if n not in EXAMPLES]
    if unknown or not names:
        sys.exit(f"usage: check.py --all | NAME...  (known: {', '.join(EXAMPLES)})")
    failed = []
    for n in names:
        print(f"== {n}", flush=True)
        problems = check(n, EXAMPLES[n])
        for p in problems:
            print(f"  FAIL {p}")
        if problems:
            failed.append(n)
        else:
            print("  ok")
    if failed:
        sys.exit(f"failed: {', '.join(failed)}")


if __name__ == "__main__":
    main(sys.argv[1:])
