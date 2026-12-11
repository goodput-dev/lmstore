# Development Guide

How to set up a development environment and contribute to LMQL.

## Prerequisites

- **Rust 1.75+** - Install via [rustup](https://rustup.rs)
- **Docker** - For MinIO and integration tests
- **Git** - Version control

### Install Rust

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
rustup update
```

Verify installation:

```bash
rustc --version  # Should be 1.75 or higher
cargo --version
```

## Repository Structure

```
lmql/
├── Cargo.toml              # Workspace manifest
├── crates/
│   ├── lmql-core/          # Core types, errors, utilities
│   ├── lmql-storage/       # Object storage backends, segments
│   ├── lmql-index/         # bf-tree index implementation
│   ├── lmql-ingest/        # OTLP ingestion, WAL
│   ├── lmql-query/         # Parser, AST, type checker, executor
│   ├── lmql-transport/     # Distributed messaging (async-nng)
│   ├── lmql-server/        # HTTP/gRPC server
│   ├── lmql-cli/           # Command-line interface
│   └── lmql-bench/         # Benchmarks
├── docs/                   # Specification documents
├── documentation/          # MkDocs site (this documentation)
└── scripts/                # Build and test scripts
```

### Crate Overview

| Crate | Purpose |
|-------|---------|
| `lmql-core` | Shared types, error definitions, UUID utilities |
| `lmql-storage` | Segment format, object storage abstraction, compaction |
| `lmql-index` | Hot mutable indexes using bf-tree |
| `lmql-ingest` | OTLP receiver, WAL, span normalization |
| `lmql-query` | Lexer, parser, AST, type system, planner, executor |
| `lmql-transport` | Coordinator/worker messaging via async-nng |
| `lmql-server` | HTTP API (Axum), gRPC API (Tonic), middleware |
| `lmql-cli` | `lmstore` binary with query, server, admin commands |
| `lmql-bench` | Criterion benchmarks for all subsystems |

## Building from Source

### Clone the Repository

```bash
git clone https://github.com/goodput-dev/lmstore.git
cd lmstore
```

### Build Debug

```bash
cargo build
```

### Build Release

```bash
cargo build --release
```

The binary is at `target/release/lmstore`.

### Build Specific Crate

```bash
cargo build -p lmql-query
cargo build -p lmql-server
```

## Running Tests

### Unit Tests

Run all unit tests:

```bash
cargo test
```

Run tests for a specific crate:

```bash
cargo test -p lmql-query
cargo test -p lmql-storage
```

### Integration Tests

Integration tests require MinIO:

```bash
# Start MinIO
docker run -d --name minio \
  -p 9000:9000 -p 9001:9001 \
  -e MINIO_ROOT_USER=minioadmin \
  -e MINIO_ROOT_PASSWORD=minioadmin \
  minio/minio server /data --console-address ":9001"

# Create test bucket
docker exec minio mc alias set local http://localhost:9000 minioadmin minioadmin
docker exec minio mc mb local/lmql-test

# Run integration tests
cargo test --package lmql-server --test integration_test
```

### Test with Coverage

```bash
cargo install cargo-tarpaulin
cargo tarpaulin --out Html
```

## Running Benchmarks

### All Benchmarks

```bash
cargo bench --package lmql-bench
```

### Specific Benchmark

```bash
cargo bench --package lmql-bench -- storage
cargo bench --package lmql-bench -- query
cargo bench --package lmql-bench -- ingest
```

### Compare Against Baseline

```bash
# Save baseline
cargo bench --package lmql-bench -- --save-baseline main

# Compare after changes
cargo bench --package lmql-bench -- --baseline main
```

## Code Style

### Formatting

Format code with rustfmt:

```bash
cargo fmt
```

Check formatting without modifying:

```bash
cargo fmt -- --check
```

### Linting

Run Clippy:

```bash
cargo clippy -- -D warnings
```

### Pre-commit Checks

Before committing, run:

```bash
cargo fmt
cargo clippy -- -D warnings
cargo test
```

## Making Changes

### Adding a New Operator

1. **Define AST node** in `crates/lmql-query/src/ast/`:
   ```rust
   pub enum Expr {
       // ... existing variants
       NewOperator { ... },
   }
   ```

2. **Add parser support** in `crates/lmql-query/src/parser/`:
   ```rust
   fn parse_new_operator(&mut self) -> Result<Expr> {
       // ...
   }
   ```

3. **Implement type checking** in `crates/lmql-query/src/types/`:
   ```rust
   fn typecheck_new_operator(&self, expr: &Expr) -> Result<Type> {
       // ...
   }
   ```

4. **Add execution logic** in `crates/lmql-query/src/executor/`:
   ```rust
   fn execute_new_operator(&self, expr: &Expr) -> Result<Value> {
       // ...
   }
   ```

5. **Write tests**:
   ```rust
   #[test]
   fn test_new_operator() {
       // ...
   }
   ```

### Adding a New Function

1. **Register function** in `crates/lmql-query/src/functions/`:
   ```rust
   pub fn register_functions(registry: &mut FunctionRegistry) {
       registry.register("new_func", new_func_impl);
   }
   ```

2. **Implement function**:
   ```rust
   fn new_func_impl(args: &[Value]) -> Result<Value> {
       // ...
   }
   ```

3. **Add tests and documentation**.

### Adding a Storage Backend

1. **Implement trait** in `crates/lmql-storage/src/backends/`:
   ```rust
   impl ObjectStore for NewBackend {
       async fn get(&self, path: &Path) -> Result<Bytes> { ... }
       async fn put(&self, path: &Path, data: Bytes) -> Result<()> { ... }
       // ...
   }
   ```

2. **Add configuration** in `crates/lmql-core/src/config/`.

3. **Write integration tests**.

## Architecture Notes

### Key Design Decisions

- **bf-tree** for hot indexes - Provides fast mutable index operations
- **sled** for WAL/metadata - Embedded database for durability
- **rkyv** for serialization - Zero-copy deserialization for performance
- **async-nng** for messaging - Low-latency distributed communication

### Performance Requirements

All changes must:

1. Pass benchmark regression check (< 15% p95 regression)
2. Not regress bytes scanned by > 25%
3. Include benchmarks for new code paths

### Error Handling

Use `thiserror` for library errors and `anyhow` for application errors:

```rust
#[derive(Debug, thiserror::Error)]
pub enum QueryError {
    #[error("Parse error at position {position}: {message}")]
    Parse { position: usize, message: String },

    #[error("Type error: {0}")]
    Type(String),
}
```

## Pull Request Process

### 1. Fork and Clone

```bash
gh repo fork goodput-dev/lmstore
git clone https://github.com/YOUR_USERNAME/lmql.git
cd lmstore
```

### 2. Create Feature Branch

```bash
git checkout -b feature/my-feature
```

### 3. Make Changes

- Write code
- Add tests
- Update documentation if needed

### 4. Run Checks

```bash
cargo fmt
cargo clippy -- -D warnings
cargo test
```

### 5. Commit

```bash
git add .
git commit -m "feat: add new feature

Description of what the feature does and why."
```

### 6. Push and Create PR

```bash
git push origin feature/my-feature
gh pr create
```

### PR Checklist

- [ ] Code formatted with `cargo fmt`
- [ ] No Clippy warnings
- [ ] All tests pass
- [ ] New code has tests
- [ ] Documentation updated if needed
- [ ] Benchmark run if performance-sensitive

## Running Documentation Locally

```bash
cd documentation
pip install mkdocs-material
mkdocs serve
```

Open http://localhost:8000 to preview.

## Getting Help

- **GitHub Issues** - Bug reports and feature requests
- **Discussions** - Questions and ideas
- **Discord** - Real-time chat with the community

## Next Steps

- [Architecture Overview](../architecture/overview.md) - Understand system design
- [Query Engine](../architecture/query-engine.md) - Parser and executor internals
- [Storage](../architecture/storage.md) - Segment format and object storage
