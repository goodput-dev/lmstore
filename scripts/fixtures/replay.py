#!/usr/bin/env python3
"""Send the golden harness fixtures to a running LMStore, with timestamps
moved to now, so the Sessions and Spend pages have a session per coding
agent to show (demos, screenshots, smoke tests).

    python3 scripts/fixtures/replay.py --endpoint http://localhost:4318 [--key lms_ingest_...]
    python3 scripts/fixtures/replay.py --only codex cursor
"""
import argparse
import re
import time
import urllib.request
from pathlib import Path

FIXTURES = Path(__file__).resolve().parents[2] / "crates/lmql-ingest/tests/fixtures/harness"
T0 = 1_765_000_000_000_000_000  # the fixtures' base time (harness_fixtures.py)


def shift(text: str, delta_ns: int) -> str:
    def move(m):
        return f'"{m.group(1)}": "{int(m.group(2)) + delta_ns}"'

    return re.sub(r'"((?:start|end|observed)?[tT]imeUnixNano)": "(\d+)"', move, text)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--endpoint", default="http://localhost:4318")
    ap.add_argument("--key", help="project ingest key")
    ap.add_argument("--project", help="x-lmql-project (servers without auth)")
    ap.add_argument("--only", nargs="*", help="fixture directories to send")
    ap.add_argument("--minutes-ago", type=float, default=5, help="place the sessions this long ago")
    args = ap.parse_args()
    headers = {"Content-Type": "application/json"}
    if args.key:
        headers["Authorization"] = f"Bearer {args.key}"
    if args.project:
        headers["x-lmql-project"] = args.project
    now = time.time_ns() - int(args.minutes_ago * 60e9)
    sent = 0
    for i, d in enumerate(sorted(p for p in FIXTURES.iterdir() if p.is_dir())):
        if args.only and d.name not in args.only:
            continue
        for f in sorted(d.glob("*.json")):
            body = shift(f.read_text(), now - T0 + i * 7_000_000_000).encode()
            url = f"{args.endpoint.rstrip('/')}/v1/{f.stem}"
            req = urllib.request.Request(url, data=body, headers=headers)
            with urllib.request.urlopen(req, timeout=10) as r:
                r.read()
            sent += 1
            print(f"{d.name}/{f.name} -> {url}")
    print(f"sent {sent} payloads")


if __name__ == "__main__":
    main()
