#!/bin/bash
# LMQL Load Test Runner
#
# Usage:
#   ./run-load-test.sh query          # Run query load test
#   ./run-load-test.sh ingest         # Run ingest load test
#   ./run-load-test.sh all            # Run all tests
#
# Environment variables:
#   LMQL_HTTP_URL     - HTTP API URL (default: http://localhost:8080)
#   LMQL_API_KEY      - API key for authentication
#   VUS               - Number of virtual users (default: 10)
#   DURATION          - Test duration (default: 5m)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
K6_DIR="${SCRIPT_DIR}/../k6"
RESULTS_DIR="${SCRIPT_DIR}/../results"

# Default configuration
export LMQL_HTTP_URL="${LMQL_HTTP_URL:-http://localhost:8080}"
export VUS="${VUS:-10}"
export DURATION="${DURATION:-5m}"

# Create results directory
mkdir -p "$RESULTS_DIR"

# Check if k6 is installed
if ! command -v k6 &> /dev/null; then
    echo "Error: k6 is not installed."
    echo "Install it from: https://k6.io/docs/getting-started/installation/"
    exit 1
fi

run_query_test() {
    echo "=== Running Query Load Test ==="
    echo "URL: $LMQL_HTTP_URL"
    echo "VUs: $VUS"
    echo "Duration: $DURATION"
    echo ""

    k6 run \
        --out json="${RESULTS_DIR}/query-load-$(date +%Y%m%d-%H%M%S).json" \
        "${K6_DIR}/query-load.js"
}

run_ingest_test() {
    echo "=== Running Ingest Load Test ==="
    echo "URL: $LMQL_HTTP_URL"
    echo "Duration: $DURATION"
    echo ""

    k6 run \
        --out json="${RESULTS_DIR}/ingest-load-$(date +%Y%m%d-%H%M%S).json" \
        "${K6_DIR}/ingest-load.js"
}

case "${1:-all}" in
    query)
        run_query_test
        ;;
    ingest)
        run_ingest_test
        ;;
    all)
        run_query_test
        echo ""
        run_ingest_test
        ;;
    *)
        echo "Usage: $0 {query|ingest|all}"
        exit 1
        ;;
esac

echo ""
echo "Results saved to: $RESULTS_DIR"
