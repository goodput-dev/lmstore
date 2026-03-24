#!/bin/bash
set -e

# LMQL Benchmarking Script
# Usage: ./scripts/bench.sh [benchmark-name] [-- criterion-args]
#
# Examples:
#   ./scripts/bench.sh                  # Run all benchmarks
#   ./scripts/bench.sh ingest           # Run only ingest benchmarks
#   ./scripts/bench.sh query            # Run only query benchmarks
#   ./scripts/bench.sh storage          # Run only storage benchmarks
#   ./scripts/bench.sh -- --verbose     # Pass args to criterion

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(dirname "$SCRIPT_DIR")"
COMPOSE_FILE="$PROJECT_DIR/docker-compose.bench.yml"

# Colors for output
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
NC='\033[0m' # No Color

echo_info() {
    echo -e "${GREEN}[INFO]${NC} $1"
}

echo_warn() {
    echo -e "${YELLOW}[WARN]${NC} $1"
}

echo_error() {
    echo -e "${RED}[ERROR]${NC} $1"
}

# Parse arguments
BENCHMARK=""
CRITERION_ARGS=""

while [[ $# -gt 0 ]]; do
    case $1 in
        --)
            shift
            CRITERION_ARGS="$@"
            break
            ;;
        --help|-h)
            echo "Usage: ./scripts/bench.sh [benchmark-name] [-- criterion-args]"
            echo ""
            echo "Benchmarks: ingest, query, storage (or empty for all)"
            echo ""
            echo "Examples:"
            echo "  ./scripts/bench.sh              # Run all benchmarks"
            echo "  ./scripts/bench.sh ingest       # Run ingest benchmarks"
            echo "  ./scripts/bench.sh -- --verbose # Pass args to criterion"
            exit 0
            ;;
        --no-minio)
            NO_MINIO=1
            shift
            ;;
        *)
            BENCHMARK="$1"
            shift
            ;;
    esac
done

# Check if Docker is available
if ! command -v docker &> /dev/null; then
    echo_warn "Docker not found, running benchmarks without MinIO"
    NO_MINIO=1
fi

# Start MinIO if needed
start_minio() {
    echo_info "Starting MinIO..."
    docker compose -f "$COMPOSE_FILE" up -d --wait

    # Wait for bucket creation
    sleep 2

    echo_info "MinIO is ready at http://localhost:9000"
    echo_info "Console available at http://localhost:9001 (lmql-bench / lmql-bench-secret)"
}

# Stop MinIO
stop_minio() {
    echo_info "Stopping MinIO..."
    docker compose -f "$COMPOSE_FILE" down
}

# Cleanup on exit
cleanup() {
    if [[ -z "$NO_MINIO" ]]; then
        stop_minio
    fi
}

trap cleanup EXIT

# Start MinIO
if [[ -z "$NO_MINIO" ]]; then
    start_minio
fi

# Set environment variables for S3 backend
export LMQL_S3_ENDPOINT="http://localhost:9000"
export LMQL_S3_BUCKET="lmql-bench"
export LMQL_S3_ACCESS_KEY="lmql-bench"
export LMQL_S3_SECRET_KEY="lmql-bench-secret"
export LMQL_S3_ALLOW_HTTP="true"

# Build and run benchmarks
echo_info "Building benchmarks..."
cd "$PROJECT_DIR"

if [[ -n "$BENCHMARK" ]]; then
    echo_info "Running benchmark: $BENCHMARK"
    cargo bench --package lmql-bench --bench "$BENCHMARK" -- $CRITERION_ARGS
else
    echo_info "Running all benchmarks"
    cargo bench --package lmql-bench -- $CRITERION_ARGS
fi

echo_info "Benchmarks complete!"
echo_info "View results: open $PROJECT_DIR/target/criterion/report/index.html"
