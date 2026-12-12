#!/usr/bin/env bash
# Regenerate the web UI captures and the `lmstore eval` capture from a real run:
#   ui-login, ui-traces, ui-trace, ui-sessions, ui-session, ui-query,
#   ui-spend, ui-projects (.png), eval.png, and vscode.png when
#   LMSTORE_SHOT_VSCODE is set
#
# Starts lmstore with an administrator, creates two projects and their keys
# through the accounts API (as the UI would), then sends:
#   - support:       GenAI agent traces over OTLP gRPC (genai_spans.py) and
#                    traces from the Langfuse and LangSmith SDKs (OTLP/HTTP)
#   - coding-agents: Claude Code-shaped sessions as OTLP log events
#                    (agent_events.py)
#
# Needs: an lmstore binary built with the UI
#   (npm --prefix ui ci && npm --prefix ui run build;
#    cargo build --release -p lmql-cli --features ui),
# uv, curl, jq, script(1) and a headless Chromium (CHROMIUM=/path, or
# Playwright's). Uses ports 18080/18317/18318/18090 unless LMSTORE_SHOT_*_PORT
# are set.
source "$(dirname "$0")/lib.sh"
[ -x "$BIN_DIR/lmstore" ] || { echo "build lmstore with --features ui first" >&2; exit 1; }

ADMIN_EMAIL="admin@example.com"
export LMQL_AUTH_ADMIN_PASSWORD="screenshots-only-password"
start_server "$WORK/server.log" --admin-email "$ADMIN_EMAIL"
curl -fs "$HTTP/ui/" | grep -q 'id="app"' || { echo "this lmstore has no UI (--features ui)" >&2; exit 1; }

# Sign in and create projects and keys, as a user would in the UI
JAR="$WORK/cookies"
api() { curl -fsS -b "$JAR" -c "$JAR" -H 'Content-Type: application/json' "$@"; }
api -o /dev/null -d "$(jq -cn --arg e "$ADMIN_EMAIL" --arg p "$LMQL_AUTH_ADMIN_PASSWORD" '{email: $e, password: $p}')" "$HTTP/api/auth/login"
api -o /dev/null -d '{"slug": "support", "name": "Support agent"}' "$HTTP/api/orgs/default/projects"
api -o /dev/null -d '{"slug": "coding-agents", "name": "Coding agents"}' "$HTTP/api/orgs/default/projects"
key() { api -d "$(jq -cn --arg n "$2" --arg k "$3" '{name: $n, kind: $k, role: "member"}')" "$HTTP/api/projects/$1/keys" | jq -r .key; }
SUPPORT_INGEST=$(key support support-app ingest)
SUPPORT_API=$(key support eval-cli api)
AGENTS_INGEST=$(key coding-agents claude-code ingest)
key coding-agents vscode-copilot ingest >/dev/null

# Data
(cd "$ROOT" && uv run -q --with opentelemetry-sdk --with opentelemetry-exporter-otlp-proto-grpc \
  scripts/screenshots/genai_spans.py --endpoint "$OTLP" --key "$SUPPORT_INGEST" --traces 40)
(cd "$ROOT" && HOST="$OTLP_HTTP" KEY="$SUPPORT_INGEST" uv run -q --with langfuse scripts/sdk-compat/lf_v3plus.py)
(cd "$ROOT" && HOST="$OTLP_HTTP" KEY="$SUPPORT_INGEST" LANGSMITH_TRACING=true uv run -q --with langsmith scripts/sdk-compat/ls.py)
python3 "$ROOT/scripts/screenshots/agent_events.py" --endpoint "$OTLP_HTTP" --key "$AGENTS_INGEST" --sessions 8
sleep 4   # segment flush

uv run -q --with playwright "$ROOT/scripts/screenshots/ui_shots.py" --url "$HTTP" \
  --email "$ADMIN_EMAIL" --password "$LMQL_AUTH_ADMIN_PASSWORD" \
  --project support --agents-project coding-agents --out "$ASSETS"

# lmstore eval against the server, with the project API key
EVAL_Q='from spans() | where span.name matches "^(chat|execute_tool)" | limit 40'
{
  prompt "lmstore eval --server $HTTP --api-key lms_key_… \\"
  printf '\033[1m%s\033[0m\n' "    --query '$EVAL_Q' \\"
  printf '\033[1m%s\033[0m\n' "    --only errors --only latency --max-rows 6"
  lmstore eval --server "$HTTP" --api-key "$SUPPORT_API" --query "$EVAL_Q" \
    --only errors --only latency --max-rows 6
} > "$WORK/eval.ansi" 2>&1
shot -o "$ASSETS/eval.png" -t "lmstore eval" --cols 110 --ansi "$WORK/eval.ansi"

# VS Code extension (optional): set LMSTORE_SHOT_VSCODE to a VS Code binary,
# e.g. extensions/vscode/.vscode-test/vscode-linux-x64-*/code after
# `npm run test:vscode` downloaded one. Runs it headless with the extension
# connected to this server and captures vscode.png over the DevTools protocol.
if [ -n "${LMSTORE_SHOT_VSCODE:-}" ]; then
  # a few agent sessions in the support project, so both views have rows
  python3 "$ROOT/scripts/screenshots/agent_events.py" --endpoint "$OTLP_HTTP" --key "$SUPPORT_INGEST" --sessions 5 --seed 5
  sleep 4
  UD="$WORK/vsc-ud"; mkdir -p "$UD/User" "$WORK/vsc-ws"
  cat > "$UD/User/settings.json" <<JSON
{"workbench.colorTheme": "Default Dark Modern", "workbench.startupEditor": "none", "security.workspace.trust.enabled": false, "lmstore.project": "support", "lmstore.refreshSeconds": 0, "telemetry.telemetryLevel": "off", "update.mode": "none", "chat.disableAIFeatures": true, "workbench.secondarySideBar.defaultVisibility": "hidden", "window.zoomLevel": 1}
JSON
  (cd "$ROOT/extensions/vscode" && npm run -s compile)
  LMSTORE_URL="$HTTP" LMSTORE_KEY="$SUPPORT_API" SHOT_READY="$WORK/vsc-ready" SHOT_WAIT_MS=90000 \
    "$LMSTORE_SHOT_VSCODE" --no-sandbox --disable-gpu --ozone-platform=headless --remote-debugging-port=19333 \
    --user-data-dir="$UD" --extensions-dir="$WORK/vsc-ext" \
    --extensionDevelopmentPath="$ROOT/extensions/vscode" \
    --extensionTestsPath="$ROOT/scripts/screenshots/vscode/suite.js" \
    "$WORK/vsc-ws" > "$WORK/vsc.log" 2>&1 &
  VSPID=$!
  for _ in $(seq 120); do [ -f "$WORK/vsc-ready" ] && break; sleep 1; done
  sleep 6
  uv run -q --with playwright python "$ROOT/scripts/screenshots/vscode/cdp_shot.py" 19333 "$ASSETS/vscode.png"
  kill "$VSPID" 2>/dev/null || true; wait "$VSPID" 2>/dev/null || true
fi

echo "wrote $ASSETS/ui-*.png and $ASSETS/eval.png"
