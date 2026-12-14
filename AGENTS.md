# AGENTS.md

LMStore is the trace store and query engine for AI observability: OTLP in, answers out, queried with LMQL. Rust workspace, with a Vue web UI and a VS Code extension.

## Commands

These match `.github/workflows/test.yml`. Run them from the repository root before opening a PR.

```bash
cargo fmt --all -- --check
python3 scripts/fixtures/harness_fixtures.py --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --workspace --bins      # binary: target/release/lmstore
```

- Integration tests (CI runs them with a Redis service): `REDIS_URL=redis://localhost:6379 cargo test --workspace -- --ignored`
- One crate at a time: `cargo test -p lmql-query`, `cargo test -p lmql-server`, ...
- Web UI: `cd ui && npm ci && npm run build && npm test`
- VS Code extension: `cd extensions/vscode && npm ci && npm run test:unit`
- Framework examples against simllm: see `.github/workflows/examples.yml` and `python3 examples/check.py <example>`

The workspace sets `rust-version = "1.95"`; CI uses stable Rust.

## Project layout

- `crates/lmql-core`: shared types, errors and config
- `crates/lmql-auth`: users, organisations, projects, keys and quotas (sled store)
- `crates/lmql-eval`: Rhai scorers over spans, used by `lmstore eval`
- `crates/lmql-storage`: segment format, object storage, manifest, retention
- `crates/lmql-index`: trace-id, time-partition, numeric-range and full-text (Tantivy) indexes
- `crates/lmql-ingest`: OTLP receiver, WAL, harness profiles (`crates/lmql-ingest/profiles/*.toml`)
- `crates/lmql-query`: LMQL lexer, parser, type checker, planner and executor
- `crates/lmql-transport`: coordinator/worker messaging for distributed mode (partly planned)
- `crates/lmql-server`: HTTP and gRPC server, admin API, scaling
- `crates/lmql-cli`: the `lmstore` binary
- `crates/lmql-bench`: benchmarks
- `ui/`: web UI (embedded with `--features ui`)
- `extensions/vscode/`: VS Code extension
- `examples/`: Python and TypeScript examples for LLM SDKs and frameworks, checked by `examples/check.py`
- `actions/eval/`: the eval GitHub Action
- `docs/`: specs and design notes (`language.md`, `roadmap.md`, `design/`)
- `documentation/`: the MkDocs documentation site
- `deploy/helm/`, `config/`, `scripts/`, `tests/load/`: deployment, sample config, tooling and load tests

## Conventions

- Library crates define errors with `thiserror`; the CLI uses `anyhow`.
- Harness profiles only ever add canonical attributes and never overwrite the originals (`crates/lmql-ingest/src/profiles/mod.rs`). If you change a profile or `scripts/fixtures/harness_fixtures.py`, regenerate the fixtures with `python3 scripts/fixtures/harness_fixtures.py` and commit them.
- LMQL behaviour that is not supported yet is listed in `docs/language.md`, section "Known limitations". Update it when you fix or find one.
- "LMStore" is the product; "LMQL" is only the query language.
- Commit messages use a type prefix such as `feat:` or `fix:` (`documentation/docs/contributing/development.md`).

## What not to touch

- `.github/workflows/release.yml` and anything that publishes images, binaries or the extension: these need maintainer secrets.
- `Cargo.lock`, `ui/package-lock.json` and `extensions/vscode/package-lock.json`, unless your change needs a dependency update.
- Generated fixtures under `crates/lmql-ingest/tests/fixtures/harness/`: regenerate them with the script, do not edit by hand.
- README claims and positioning: open an issue instead.

## Picking work

- Issues labelled `agent-ready`: https://github.com/goodput-dev/lmstore/issues?q=is%3Aissue+is%3Aopen+label%3Aagent-ready
- Project board: https://github.com/orgs/goodput-dev/projects/1
- Comment on the issue to claim it before you start. One issue per PR. Run the commands above before opening the PR.
