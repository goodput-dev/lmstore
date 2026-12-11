#!/usr/bin/env python3
"""Send coding-agent sessions as OTLP log events to LMStore over OTLP/HTTP JSON.

Each session is a short run of a Claude Code-style agent: user prompts,
`api_request` events (model, tokens, cache reads, cost) and `tool_decision`
events (accept or reject). Event and attribute names follow Claude Code's
OpenTelemetry export (`claude_code.*`, `session.id`, `prompt.id`). The data is
seeded, so every run sends the same shapes. Standard library only.

  python3 scripts/screenshots/agent_events.py --endpoint http://localhost:4318 \
      --key lms_ingest_... --sessions 6
"""
from __future__ import annotations

import argparse
import json
import random
import time
import urllib.request

MODELS = ["claude-sonnet-4", "claude-haiku-4"]
TOOLS = ["Read", "Edit", "Bash", "Grep", "Write"]
# USD per million tokens (input, output, cache read), list prices for the demo
PRICES = {"claude-sonnet-4": (3.0, 15.0, 0.3), "claude-haiku-4": (1.0, 5.0, 0.1)}


def attr(key: str, value) -> dict:
    if isinstance(value, bool):
        v = {"boolValue": value}
    elif isinstance(value, int):
        v = {"intValue": str(value)}
    elif isinstance(value, float):
        v = {"doubleValue": value}
    else:
        v = {"stringValue": str(value)}
    return {"key": key, "value": v}


def record(t_ns: int, name: str, attrs: dict) -> dict:
    return {
        "timeUnixNano": str(t_ns),
        "observedTimeUnixNano": str(t_ns),
        "severityNumber": 9,
        "body": {"stringValue": f"claude_code.{name}"},
        "attributes": [attr("event.name", name)] + [attr(k, v) for k, v in attrs.items()],
    }


def session_records(rng: random.Random, session: str, start_ns: int, user: str) -> list[dict]:
    out = []
    t = start_ns
    seq = 0
    for turn in range(rng.randint(2, 4)):
        prompt = f"{session[:8]}-p{turn}"
        common = {"session.id": session, "prompt.id": prompt, "user.email": user}
        out.append(record(t, "user_prompt", {**common, "prompt_length": rng.randint(40, 400), "event.sequence": seq}))
        seq += 1
        for _ in range(rng.randint(2, 5)):
            t += rng.randint(400, 4000) * 1_000_000
            model = rng.choice(MODELS)
            tin, tout, cache = rng.randint(800, 9000), rng.randint(80, 1600), rng.randint(5000, 60000)
            pi, po, pc = PRICES[model]
            cost = (tin * pi + tout * po + cache * pc) / 1e6
            duration = rng.randint(900, 14000)
            out.append(
                record(
                    t,
                    "api_request",
                    {
                        **common,
                        "model": model,
                        "input_tokens": tin,
                        "output_tokens": tout,
                        "cache_read_tokens": cache,
                        "cache_creation_tokens": rng.randint(0, 2000),
                        "cost_usd": round(cost, 6),
                        "duration_ms": duration,
                        "event.sequence": seq,
                    },
                )
            )
            seq += 1
            t += duration * 1_000_000
            tool = rng.choice(TOOLS)
            decision = "reject" if rng.random() < 0.12 else "accept"
            out.append(
                record(
                    t,
                    "tool_decision",
                    {**common, "tool_name": tool, "decision": decision, "source": "user" if decision == "reject" else "config", "event.sequence": seq},
                )
            )
            seq += 1
    return out


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--endpoint", default="http://localhost:4318")
    ap.add_argument("--key", default="")
    ap.add_argument("--sessions", type=int, default=6)
    ap.add_argument("--seed", type=int, default=11)
    args = ap.parse_args()
    rng = random.Random(args.seed)

    now = time.time_ns()
    sent = 0
    for i in range(args.sessions):
        session = f"{rng.getrandbits(64):016x}-{rng.getrandbits(32):08x}"
        start = now - rng.randint(5, 48 * 60) * 60 * 1_000_000_000
        recs = session_records(rng, session, start, f"dev{i % 3}@example.com")
        body = {
            "resourceLogs": [
                {
                    "resource": {"attributes": [attr("service.name", "claude-code"), attr("service.version", "2.1.0")]},
                    "scopeLogs": [{"scope": {"name": "com.anthropic.claude_code.events"}, "logRecords": recs}],
                }
            ]
        }
        req = urllib.request.Request(
            args.endpoint.rstrip("/") + "/v1/logs",
            data=json.dumps(body).encode(),
            headers={"Content-Type": "application/json", **({"Authorization": f"Bearer {args.key}"} if args.key else {})},
            method="POST",
        )
        with urllib.request.urlopen(req) as r:
            r.read()
        sent += len(recs)
    print(f"sent {args.sessions} sessions, {sent} events")


if __name__ == "__main__":
    main()
