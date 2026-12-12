# LMStore Dockerfile
# Multi-stage build for minimal production image

# =============================================================================
# Web UI Stage (Vue + Vite; embedded into the binary with --features ui)
# =============================================================================
FROM node:22-bookworm-slim AS ui

WORKDIR /ui
COPY ui/package.json ui/package-lock.json ./
RUN npm ci
COPY ui ./
RUN npm run build

# =============================================================================
# Build Stage
# =============================================================================
FROM rust:1.95-bookworm AS builder

# Install build dependencies (libclang: bindgen in vortex's custom-labels)
RUN apt-get update && apt-get install -y \
    clang \
    libclang-dev \
    cmake \
    protobuf-compiler \
    libssl-dev \
    pkg-config \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

# Copy workspace files
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

# The built web UI, embedded by the `ui` feature (served at /ui/)
COPY --from=ui /ui/dist ./ui/dist

# Build the `lmstore` binary (crate lmql-cli) with the web UI;
# `lmstore server` runs the server.
RUN cargo build --release --locked -p lmql-cli --bin lmstore --features ui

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
COPY --from=builder /app/target/release/lmstore /usr/local/bin/
# Compatibility alias for the pre-rename CLI name
RUN ln -s /usr/local/bin/lmstore /usr/local/bin/lmql

# Create data directory
RUN mkdir -p /var/lib/lmql/data && chown -R lmql:lmql /var/lib/lmql

# Switch to non-root user
USER lmql

# Set working directory
WORKDIR /var/lib/lmql

# Expose ports
# 8080 - HTTP API
# 4317 - OTLP gRPC
# 4318 - OTLP/HTTP
# 9090 - Prometheus metrics
EXPOSE 8080 4317 4318 9090

# Health check
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -f http://localhost:8080/health || exit 1

# Default environment variables
ENV LMQL_SERVER_HTTP_ADDRESS=0.0.0.0:8080 \
    LMQL_SERVER_OTLP_ADDRESS=0.0.0.0:4317 \
    LMQL_SERVER_OTLP_HTTP_ADDRESS=0.0.0.0:4318 \
    LMQL_SERVER_OTLP_HTTP_ADDRESS=0.0.0.0:4318 \
    LMQL_SERVER_METRICS_ADDRESS=0.0.0.0:9090 \
    LMQL_STORAGE_DATA_DIR=/var/lib/lmql/data \
    RUST_LOG=info

# Run the server. Configure with LMQL_* variables (see config/example.toml),
# e.g. -e LMQL_AUTH_API_KEYS=<key>, or mount a config file and pass
# `--config /path/to/config.toml`. Stops gracefully on SIGTERM.
ENTRYPOINT ["lmstore", "server"]
CMD ["--data-dir", "/var/lib/lmql/data"]
