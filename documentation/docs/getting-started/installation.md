# Installing LMStore

Prebuilt `lmstore` binaries (with the web UI built in) are published on
[GitHub Releases](https://github.com/goodput-dev/lmstore/releases) for Linux
x86_64 and aarch64 (glibc 2.35 or newer: Debian 12, Ubuntu 22.04 and later)
and macOS x86_64 and Apple silicon. Each archive has a `.sha256` file, and
`SHA256SUMS.txt` lists them all.

## Install script (Linux and macOS)

```bash
curl -fsSL https://raw.githubusercontent.com/goodput-dev/lmstore/main/install.sh | sh
```

The script picks the archive for your OS and CPU, verifies its SHA-256, and
installs `lmstore` to `~/.local/bin`. Set `INSTALL_DIR` to install elsewhere
and `LMSTORE_VERSION` (e.g. `v0.2.1`) to pin a release:

```bash
curl -fsSL https://raw.githubusercontent.com/goodput-dev/lmstore/main/install.sh \
  | INSTALL_DIR=/usr/local/bin LMSTORE_VERSION=v0.2.1 sh
```

musl-based distributions (Alpine) and Windows have no prebuilt binary yet:
use the Docker image or build from source.

## Homebrew

```bash
brew install goodput-dev/tap/lmstore
```

## Docker

```bash
docker run --rm -p 8080:8080 -p 4317:4317 -p 4318:4318 \
  -e LMQL_AUTH_API_KEYS=dev-secret \
  -v lmstore-data:/var/lib/lmql/data \
  ghcr.io/goodput-dev/lmstore:latest
```

The image (linux/amd64 and linux/arm64) runs `lmstore server` with the web UI
at `/ui/` and its data in `/var/lib/lmql/data`. Pass server flags after the
image name (they replace the default `--data-dir` argument), e.g.
`ghcr.io/goodput-dev/lmstore:latest --data-dir /var/lib/lmql/data --no-auth`
for a local, unauthenticated try-out. With `--no-auth`, publish the ports on
localhost only (`-p 127.0.0.1:8080:8080`, and so on), never on a network
interface.

## Manual download

```bash
v=v0.2.1; t=x86_64-unknown-linux-gnu   # or aarch64-unknown-linux-gnu, x86_64-apple-darwin, aarch64-apple-darwin
curl -fsSLO https://github.com/goodput-dev/lmstore/releases/download/$v/lmstore-$v-$t.tar.gz
curl -fsSLO https://github.com/goodput-dev/lmstore/releases/download/$v/lmstore-$v-$t.tar.gz.sha256
sha256sum -c lmstore-$v-$t.tar.gz.sha256      # macOS: shasum -a 256 -c
tar xzf lmstore-$v-$t.tar.gz && ./lmstore-$v-$t/lmstore --version
```

## VS Code extension

Each release also carries the extension as `lmstore-vscode-<version>.vsix`
(it is not on the Visual Studio Marketplace yet):

```bash
curl -fsSLO https://github.com/goodput-dev/lmstore/releases/download/v0.2.1/lmstore-vscode-0.2.1.vsix
code --install-extension lmstore-vscode-0.2.1.vsix
```

or **Extensions: Install from VSIX...** in the command palette. See
[VS Code extension](../guides/vscode.md).

## Install from Source

Requirements:

- Rust 1.95 or later
- Node.js 20.19 or later, only to build the web UI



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

Without cloning (no web UI: the `ui` feature needs `ui/dist` built first):

```bash
cargo install --git https://github.com/goodput-dev/lmstore lmql-cli   # installs `lmstore`
```

From a checkout, with the web UI:

```bash
npm --prefix ui ci && npm --prefix ui run build
cargo install --path crates/lmql-cli --features ui
```

LMStore is not published on crates.io yet.

## Build the Docker image

```bash
docker build -t lmstore .
```

The Dockerfile builds the web UI and embeds it (`--features ui`).

## Next Steps

- [Quickstart](quickstart.md) - Run your first query
- [Configuration](configuration.md) - Configure storage and ingestion
