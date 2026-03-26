# LMQL Server Dockerfile
# Multi-stage build for minimal production image

# =============================================================================
# Build Stage
# =============================================================================
FROM rust:1.75-bookworm AS builder

# Install build dependencies
RUN apt-get update && apt-get install -y \
    cmake \
    protobuf-compiler \
    libssl-dev \
    pkg-config \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

# Copy workspace files
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

# Build release binaries
RUN cargo build --release --bin lmql-server --bin lmql-cli

# =============================================================================
# Runtime Stage
# =============================================================================
FROM debian:bookworm-slim AS runtime

# Install runtime dependencies
RUN apt-get update && apt-get install -y \
    ca-certificates \
    curl \
    && rm -rf /var/lib/apt/lists/*

# Create non-root user
RUN useradd -m -u 1000 -s /bin/bash lmql

# Copy binaries from builder
COPY --from=builder /app/target/release/lmql-server /usr/local/bin/
COPY --from=builder /app/target/release/lmql-cli /usr/local/bin/

# Create data directory
RUN mkdir -p /var/lib/lmql/data && chown -R lmql:lmql /var/lib/lmql

# Switch to non-root user
USER lmql

# Set working directory
WORKDIR /var/lib/lmql

# Expose ports
# 8080 - HTTP API
# 4317 - OTLP gRPC
# 9090 - Prometheus metrics
EXPOSE 8080 4317 9090

# Health check
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -f http://localhost:8080/health || exit 1

# Default environment variables
ENV LMQL_SERVER_HTTP_ADDRESS=0.0.0.0:8080 \
    LMQL_SERVER_OTLP_ADDRESS=0.0.0.0:4317 \
    LMQL_SERVER_METRICS_ADDRESS=0.0.0.0:9090 \
    LMQL_STORAGE_DATA_DIR=/var/lib/lmql/data \
    RUST_LOG=info

# Default command
ENTRYPOINT ["lmql-server"]
CMD ["--data-dir", "/var/lib/lmql/data"]
