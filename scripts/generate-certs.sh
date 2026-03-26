#!/bin/bash
# LMQL Development Certificate Generator
#
# Generates self-signed certificates for local development and testing.
# DO NOT use these certificates in production - use proper certificates
# from a trusted CA (e.g., Let's Encrypt) instead.
#
# Usage:
#   ./scripts/generate-certs.sh [output_dir]
#
# Default output directory: ./config/certs

set -euo pipefail

# Configuration
CERT_DIR="${1:-./config/certs}"
DAYS_VALID=365
KEY_SIZE=2048
COUNTRY="US"
STATE="California"
LOCALITY="San Francisco"
ORG="LMQL Development"
ORG_UNIT="Engineering"
COMMON_NAME="localhost"

# Create output directory
mkdir -p "$CERT_DIR"

echo "Generating LMQL development certificates..."
echo "Output directory: $CERT_DIR"
echo ""

# Generate CA key and certificate
echo "[1/4] Generating CA private key..."
openssl genrsa -out "$CERT_DIR/ca.key" $KEY_SIZE 2>/dev/null

echo "[2/4] Generating CA certificate..."
openssl req -new -x509 -days $DAYS_VALID \
    -key "$CERT_DIR/ca.key" \
    -out "$CERT_DIR/ca.crt" \
    -subj "/C=$COUNTRY/ST=$STATE/L=$LOCALITY/O=$ORG/OU=$ORG_UNIT/CN=LMQL CA"

# Generate server key and CSR
echo "[3/4] Generating server private key and CSR..."
openssl genrsa -out "$CERT_DIR/server.key" $KEY_SIZE 2>/dev/null

# Create a config file for SAN (Subject Alternative Names)
cat > "$CERT_DIR/server.cnf" << EOF
[req]
distinguished_name = req_distinguished_name
req_extensions = v3_req
prompt = no

[req_distinguished_name]
C = $COUNTRY
ST = $STATE
L = $LOCALITY
O = $ORG
OU = $ORG_UNIT
CN = $COMMON_NAME

[v3_req]
basicConstraints = CA:FALSE
keyUsage = nonRepudiation, digitalSignature, keyEncipherment
subjectAltName = @alt_names

[alt_names]
DNS.1 = localhost
DNS.2 = *.localhost
DNS.3 = lmql
DNS.4 = *.lmql
IP.1 = 127.0.0.1
IP.2 = ::1
EOF

openssl req -new \
    -key "$CERT_DIR/server.key" \
    -out "$CERT_DIR/server.csr" \
    -config "$CERT_DIR/server.cnf"

# Sign the server certificate with CA
echo "[4/4] Signing server certificate..."
openssl x509 -req \
    -in "$CERT_DIR/server.csr" \
    -CA "$CERT_DIR/ca.crt" \
    -CAkey "$CERT_DIR/ca.key" \
    -CAcreateserial \
    -out "$CERT_DIR/server.crt" \
    -days $DAYS_VALID \
    -extensions v3_req \
    -extfile "$CERT_DIR/server.cnf" \
    2>/dev/null

# Clean up intermediate files
rm -f "$CERT_DIR/server.csr" "$CERT_DIR/server.cnf" "$CERT_DIR/ca.srl"

# Set permissions
chmod 600 "$CERT_DIR"/*.key
chmod 644 "$CERT_DIR"/*.crt

echo ""
echo "Certificate generation complete!"
echo ""
echo "Files generated:"
echo "  CA Certificate:     $CERT_DIR/ca.crt"
echo "  CA Private Key:     $CERT_DIR/ca.key"
echo "  Server Certificate: $CERT_DIR/server.crt"
echo "  Server Private Key: $CERT_DIR/server.key"
echo ""
echo "Configuration:"
echo "  export LMQL_TLS_ENABLED=true"
echo "  export LMQL_TLS_CERT_PATH=$CERT_DIR/server.crt"
echo "  export LMQL_TLS_KEY_PATH=$CERT_DIR/server.key"
echo ""
echo "Testing with curl:"
echo "  curl --cacert $CERT_DIR/ca.crt https://localhost:8080/health"
echo ""
echo "WARNING: These are self-signed certificates for DEVELOPMENT ONLY."
echo "         Use proper CA-signed certificates in production."
