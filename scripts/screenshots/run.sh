#!/usr/bin/env bash
# Regenerate every README capture in docs/assets/ from a real run:
#   hero.png     lmstore server starting, GenAI spans sent over OTLP gRPC,
#                and a trace-pattern query returning a table
#   tokens.png   token usage by model (summarize ... by)
#   explain.png  the plan from POST /query/explain
# Needs: an lmstore binary (cargo build --release -p lmql-cli, or set
# LMSTORE_BIN_DIR), uv, curl, jq, script(1) and a headless Chromium (see
# termshot.py). Uses ports 18080/18317/18090 unless LMSTORE_SHOT_*_PORT are set.
source "$(dirname "$0")/lib.sh"
[ -x "$BIN_DIR/lmstore" ] || (cd "$ROOT" && cargo build --release -p lmql-cli)

start_server "$WORK/server.log"

SEND="uv run --with opentelemetry-sdk --with opentelemetry-exporter-otlp-proto-grpc scripts/screenshots/genai_spans.py --endpoint $OTLP --key $API_KEY --traces 40"
SENT=$(cd "$ROOT" && $SEND 2>/dev/null)
sleep 3   # one segment flush

HERO_Q='from spans(project = "support")
| toTraces
| match {
    llm: span(span.name matches "^chat")
    -> failed: span(span.status matches "^error") within 10s
  }
| select trace.trace_id, llm.name, failed.name, failed.status
| limit 5'

{
  prompt "lmstore server --api-key $API_KEY"
  server_log "$WORK/server.log" | grep -E 'Applied environment|server starting|server ready|listening' \
    | sed -E 's#data_dir[^ ]*=[^ ]*#data_dir=~/.lmql/data#'
  echo
  prompt "uv run --with opentelemetry-sdk --with opentelemetry-exporter-otlp-proto-grpc \\"
  printf '\033[1m%s\033[0m\n' "    scripts/screenshots/genai_spans.py --endpoint $OTLP --key $API_KEY --traces 40"
  echo "$SENT"
  echo
  prompt "lmstore query '$(echo "$HERO_Q" | head -1)"
  echo "$HERO_Q" | tail -n +2 | sed -E "s/^/  /; \$s/\$/'/" | while IFS= read -r l; do printf '\033[1m%s\033[0m\n' "$l"; done
  lmstore query "$HERO_Q"
} > "$WORK/hero.ansi"
shot -o "$ASSETS/hero.png" -t "lmstore" --cols 150 --max-lines 60 --ansi "$WORK/hero.ansi"

TOKENS_Q='from spans(project = "support")
| where span.attributes.gen_ai.operation.name = "chat"
| summarize
    calls = count(),
    input_tokens = sum(span.attributes.gen_ai.usage.input_tokens),
    output_tokens = sum(span.attributes.gen_ai.usage.output_tokens),
    p95_ms = p95(span.duration_ms)
  by span.attributes.gen_ai.request.model'
{
  prompt "lmstore query '$(echo "$TOKENS_Q" | head -1)"
  echo "$TOKENS_Q" | tail -n +2 | sed -E "s/^/  /; \$s/\$/'/" | while IFS= read -r l; do printf '\033[1m%s\033[0m\n' "$l"; done
  lmstore query "$TOKENS_Q"
} > "$WORK/tokens.ansi"
shot -o "$ASSETS/tokens.png" -t "lmstore query" --cols 110 --ansi "$WORK/tokens.ansi"

EXPLAIN_Q='from spans(project = "support") | where span.start_time > ago(1h) and span.attributes.gen_ai.request.model = "gpt-4o" | summarize calls = count() by span.name'
BODY=$(jq -cn --arg q "$EXPLAIN_Q" '{query: $q}')
{
  prompt "curl -s $HTTP/query/explain -H 'Authorization: Bearer $API_KEY' \\"
  printf '\033[1m%s\033[0m\n' "    -H 'Content-Type: application/json' -d '$BODY' | jq -r .plan"
  curl -s "$HTTP/query/explain" -H "Authorization: Bearer $API_KEY" \
    -H 'Content-Type: application/json' -d "$BODY" | jq -r .plan
} > "$WORK/explain.ansi"
shot -o "$ASSETS/explain.png" -t "POST /query/explain" --cols 140 --ansi "$WORK/explain.ansi"

echo "wrote $ASSETS/hero.png $ASSETS/tokens.png $ASSETS/explain.png"
