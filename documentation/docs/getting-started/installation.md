# Installing LMStore

## Requirements

- Rust 1.75 or later
- Linux, macOS, or Windows

## Install from Source

Clone the repository and build with Cargo:

```bash
git clone https://github.com/goodput-dev/lmstore.git
cd lmstore
cargo build --release
```

The binaries will be available in `target/release/`:

- `lmql` - CLI for running LMQL queries and managing the LMStore server

## Verify Installation

```bash
./target/release/lmstore --version
```

## Install via Cargo (Coming Soon)

```bash
cargo install --path crates/lmql-cli   # installs the `lmstore` binary
```

## Next Steps

- [Quickstart](quickstart.md) - Run your first query
- [Configuration](configuration.md) - Configure storage and ingestion
