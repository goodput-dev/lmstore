# Shared helpers for the screenshot scripts. Sourced, not executed.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BIN_DIR="${LMSTORE_BIN_DIR:-$ROOT/target/release}"
ASSETS="$ROOT/docs/assets"
WORK="$(mktemp -d)"
API_KEY="dev-secret"
SERVER_PID=""
mkdir -p "$ASSETS"

# Ports 18xxx so a capture never collides with a real LMStore on 8080/4317/9090.
# Set through LMQL_* variables so the commands shown are the ones a user types.
export LMQL_SERVER_HTTP_ADDRESS="127.0.0.1:${LMSTORE_SHOT_HTTP_PORT:-18080}"
export LMQL_SERVER_OTLP_ADDRESS="127.0.0.1:${LMSTORE_SHOT_OTLP_PORT:-18317}"
export LMQL_SERVER_OTLP_HTTP_ADDRESS="127.0.0.1:${LMSTORE_SHOT_OTLP_HTTP_PORT:-18318}"
export LMQL_SERVER_METRICS_ADDRESS="127.0.0.1:${LMSTORE_SHOT_METRICS_PORT:-18090}"
# Flush spans to a segment every 2s instead of 10s, so captures don't wait.
export LMQL_STORAGE_SEGMENT_FLUSH_INTERVAL=2s
HTTP="http://$LMQL_SERVER_HTTP_ADDRESS"
OTLP="$LMQL_SERVER_OTLP_ADDRESS"
OTLP_HTTP="http://$LMQL_SERVER_OTLP_HTTP_ADDRESS"

# lmstore with a throwaway home, so ~/.lmql/data (the default data directory
# both `lmstore server` and `lmstore query` use) is a fresh, empty store.
lmstore() { HOME="$WORK" "$BIN_DIR/lmstore" "$@"; }

cleanup() {
  if [ -n "$SERVER_PID" ]; then
    pkill -INT -P "$SERVER_PID" 2>/dev/null || true   # lmstore under script(1)
    wait "$SERVER_PID" 2>/dev/null || true
  fi
  rm -rf "$WORK"
}
trap cleanup EXIT

# prompt "cmd" -> a coloured "$ cmd" line, matching termshot's own prompt style
prompt() { printf '\033[92m$ \033[0m\033[1m%s\033[0m\n' "$*"; }

# start_server LOGFILE [ARGS...]: runs lmstore server under a pty (so its log
# keeps colours), with extra server flags
start_server() {
  local log="$1"; shift
  if curl -fs "$HTTP/health" >/dev/null 2>&1; then
    echo "$HTTP is already serving; set LMSTORE_SHOT_HTTP_PORT" >&2
    exit 1
  fi
  HOME="$WORK" script -qefc "$BIN_DIR/lmstore server --api-key $API_KEY $*" "$log" >/dev/null 2>&1 &
  SERVER_PID=$!
  for _ in $(seq 150); do
    curl -fs "$HTTP/health" >/dev/null 2>&1 && return 0
    sleep 0.2
  done
  echo "lmstore did not come up on $HTTP" >&2
  cat "$log" >&2
  exit 1
}

# server_log LOGFILE: the server output without script(1) framing
server_log() { sed -e 's/\r$//' "$1" | grep -v -e '^Script '; }

shot() { python3 "$ROOT/scripts/screenshots/termshot.py" "$@"; }
