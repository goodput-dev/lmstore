# Installing LMStore

## Requirements

- Rust 1.95 or later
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
docker run --rm -p 8080:8080 -p 4317:4317 -e LMQL_AUTH_API_KEYS=dev-secret lmstore
```

The image runs `lmstore server` with its data in `/var/lib/lmql/data`.

## Next Steps

- [Quickstart](quickstart.md) - Run your first query
- [Configuration](configuration.md) - Configure storage and ingestion
