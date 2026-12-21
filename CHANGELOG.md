# Changelog

All notable changes to LMStore are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).
The VS Code extension keeps its own notes in
[extensions/vscode/CHANGELOG.md](extensions/vscode/CHANGELOG.md).

## [Unreleased]

### Security

- Hardening: the server reads file sources in queries only from configured directories.

### Added

- `AGENTS.md` with guidance for coding agents and contributors.

## [0.2.1] - 2026-12-13

### Fixed

- Resumed Claude Code sessions are kept: events are deduplicated on session, sequence and timestamp.

### Changed

- JavaScript dev and build dependencies updated; the web UI and VS Code extension are now tested in CI.
- Docs: capturing ultrallm gateway traffic with the lmstore callback.

## [0.2.0] - 2026-12-13

### Added

- Harness profiles: canonical sessions, tokens and cost for 10 coding agents and the common LLM-library conventions.
- `lmstore connect <harness>` configures 12 coding agents in one command.
- Web UI: Sessions and Spend views for every coding agent.
- Prometheus metrics for model calls, tokens, cost and tool decisions on `/metrics`.
- Eval gate: `lmstore eval` thresholds and a GitHub Action (`actions/eval`) for regression gates.
- Examples for 15 LLM SDKs and frameworks, tested in CI against simllm.
- Docs: integrations matrix.

## [0.1.0] - 2026-12-12

First public release.

### Added

- `lmstore server`: HTTP query API, OTLP gRPC and OTLP/HTTP ingest for traces, logs and metrics, and a metrics endpoint.
- LMQL queries over `spans()`, `events()` and `metrics()`.
- Accounts and tenancy: users, orgs, projects, ingest keys, sessions and scoped queries.
- Web UI: traces, sessions, LMQL console, spend, projects and keys.
- Langfuse- and LangSmith-compatible ingest.
- VS Code extension: traces, agent sessions, and connecting Copilot and Cline.
- Scorers: Rhai evaluators over spans and `lmstore eval`.
- Release archives for Linux and macOS, an install script and the `ghcr.io/goodput-dev/lmstore` image with the web UI.

[Unreleased]: https://github.com/goodput-dev/lmstore/compare/v0.2.1...HEAD
[0.2.1]: https://github.com/goodput-dev/lmstore/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/goodput-dev/lmstore/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/goodput-dev/lmstore/releases/tag/v0.1.0
