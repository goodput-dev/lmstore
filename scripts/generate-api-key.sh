#!/bin/bash
# LMQL API Key Generator
#
# Generates secure API keys for LMQL authentication.
# Keys are URL-safe base64 encoded for easy use in headers.
#
# Usage:
#   ./scripts/generate-api-key.sh           # Generate one key
#   ./scripts/generate-api-key.sh 3         # Generate 3 keys
#   ./scripts/generate-api-key.sh --hash    # Generate key and show hash

set -euo pipefail

generate_key() {
    # Generate 32 bytes of random data, base64 encode, make URL-safe
    openssl rand -base64 32 | tr -d '=' | tr '+/' '-_'
}

hash_key() {
    local key="$1"
    echo -n "$key" | sha256sum | awk '{print "sha256:" $1}'
}

# Parse arguments
COUNT=1
SHOW_HASH=false

while [[ $# -gt 0 ]]; do
    case $1 in
        --hash|-h)
            SHOW_HASH=true
            shift
            ;;
        [0-9]*)
            COUNT=$1
            shift
            ;;
        --help)
            echo "Usage: $0 [count] [--hash]"
            echo ""
            echo "Options:"
            echo "  count    Number of keys to generate (default: 1)"
            echo "  --hash   Show SHA-256 hash alongside the key"
            echo ""
            echo "Examples:"
            echo "  $0           # Generate one key"
            echo "  $0 3         # Generate 3 keys"
            echo "  $0 --hash    # Generate key with hash for config"
            exit 0
            ;;
        *)
            echo "Unknown option: $1"
            exit 1
            ;;
    esac
done

echo "Generating $COUNT API key(s)..."
echo ""

for i in $(seq 1 $COUNT); do
    key=$(generate_key)

    if [ "$SHOW_HASH" = true ]; then
        hash=$(hash_key "$key")
        echo "Key $i:"
        echo "  Plain:  $key"
        echo "  Hash:   $hash"
        echo ""
    else
        echo "$key"
    fi
done

if [ "$SHOW_HASH" = false ]; then
    echo ""
    echo "Usage:"
    echo "  export LMQL_AUTH_API_KEYS=\"<key>\""
    echo "  curl -H \"Authorization: Bearer <key>\" http://localhost:8080/query"
fi
