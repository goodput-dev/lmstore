# Installing LMStore

## Requirements

- Rust 1.95 or later
- Node.js 20.19 or later, only to build the web UI
- Linux, macOS, or Windows

## Install from Source

Clone the repository and build with Cargo:

```bash
git clone https://github.com/goodput-dev/lmstore.git
cd lmstore
cargo build --release
```

The binaries will be available in `target/release/`:

- `lmstore` - the LMStore server (`lmstore server`) and CLI for running LMQL queries

### With the web UI

The web UI is embedded into the binary at build time with the `ui` feature.
Build the UI first:

```bash
npm --prefix ui ci && npm --prefix ui run build
cargo build --release -p lmql-cli --features ui
```

Without the feature, `lmstore server` answers `/ui/` with a page that
explains how to build it. See [Web UI](../guides/web-ui.md).

## Verify Installation

```bash
./target/release/lmstore --version
```

## Install via Cargo

From the repository checkout:

```bash
cargo install --path crates/lmql-cli   # installs the `lmstore` binary
```

## Docker

```bash
docker build -t lmstore .
docker run --rm -p 8080:8080 -p 4317:4317 -p 4318:4318 -e LMQL_AUTH_API_KEYS=dev-secret lmstore
```

The image runs `lmstore server` with its data in `/var/lib/lmql/data`. It is
built without the web UI.

## Next Steps

- [Quickstart](quickstart.md) - Run your first query
- [Configuration](configuration.md) - Configure storage and ingestion
