#!/bin/sh
# Install the LMStore CLI and server (`lmstore`) from a GitHub Release.
#
#   curl -fsSL https://raw.githubusercontent.com/goodput-dev/lmstore/main/install.sh | sh
#
# Environment:
#   LMSTORE_VERSION  release tag to install (default: the latest release), e.g. v0.1.0
#   INSTALL_DIR      where to put the binary (default: $HOME/.local/bin)
#
# Supported: Linux x86_64/aarch64 (glibc 2.35+) and macOS x86_64/arm64.
# The download is verified against the release's .sha256 file.
set -eu

REPO="goodput-dev/lmstore"
BIN="lmstore"
INSTALL_DIR="${INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${LMSTORE_VERSION:-}"

say() { printf '%s\n' "lmstore-install: $*" >&2; }
die() { say "error: $*"; exit 1; }

need() {
  command -v "$1" >/dev/null 2>&1 || die "'$1' is required"
}

download() {
  # download URL FILE
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL --retry 3 -o "$2" "$1"
  elif command -v wget >/dev/null 2>&1; then
    wget -q -O "$2" "$1"
  else
    die "curl or wget is required"
  fi
}

detect_target() {
  os=$(uname -s)
  arch=$(uname -m)
  case "$arch" in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=aarch64 ;;
    *) die "unsupported CPU architecture: $arch" ;;
  esac
  case "$os" in
    Linux)
      if ldd --version 2>&1 | grep -qi musl; then
        die "musl-based Linux (e.g. Alpine) has no prebuilt binary yet: use the Docker image ghcr.io/goodput-dev/lmstore or build from source"
      fi
      echo "${arch}-unknown-linux-gnu"
      ;;
    Darwin)
      # Apple Silicon under Rosetta reports x86_64: prefer the native build.
      if [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = 1 ]; then
        arch=aarch64
      fi
      echo "${arch}-apple-darwin"
      ;;
    *) die "unsupported OS: $os (see https://lmstore.goodput.dev/docs/install/)" ;;
  esac
}

latest_version() {
  # The redirect target of /releases/latest ends in the tag.
  url=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest" 2>/dev/null) ||
    die "cannot find the latest release (set LMSTORE_VERSION=vX.Y.Z)"
  tag=${url##*/}
  case "$tag" in
    v*) echo "$tag" ;;
    *) die "no release found at https://github.com/${REPO}/releases" ;;
  esac
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | cut -d' ' -f1
  else
    die "sha256sum or shasum is required to verify the download"
  fi
}

main() {
  need uname
  need tar
  target=$(detect_target)
  if [ -z "$VERSION" ]; then
    need curl
    VERSION=$(latest_version)
  fi
  case "$VERSION" in v*) ;; *) VERSION="v$VERSION" ;; esac

  name="${BIN}-${VERSION}-${target}"
  base="https://github.com/${REPO}/releases/download/${VERSION}"
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT INT TERM

  say "downloading ${name}.tar.gz"
  download "${base}/${name}.tar.gz" "${tmp}/${name}.tar.gz" ||
    die "download failed: ${base}/${name}.tar.gz"
  download "${base}/${name}.tar.gz.sha256" "${tmp}/${name}.tar.gz.sha256" ||
    die "checksum download failed: ${base}/${name}.tar.gz.sha256"

  expected=$(cut -d' ' -f1 <"${tmp}/${name}.tar.gz.sha256")
  actual=$(sha256_of "${tmp}/${name}.tar.gz")
  [ -n "$expected" ] && [ "$expected" = "$actual" ] ||
    die "checksum mismatch for ${name}.tar.gz (expected ${expected}, got ${actual})"
  say "checksum OK"

  tar -xzf "${tmp}/${name}.tar.gz" -C "$tmp"
  mkdir -p "$INSTALL_DIR"
  cp "${tmp}/${name}/${BIN}" "${INSTALL_DIR}/${BIN}.tmp"
  chmod 755 "${INSTALL_DIR}/${BIN}.tmp"
  mv -f "${INSTALL_DIR}/${BIN}.tmp" "${INSTALL_DIR}/${BIN}"
  say "installed ${INSTALL_DIR}/${BIN} (${VERSION})"

  case ":${PATH}:" in
    *":${INSTALL_DIR}:"*) ;;
    *) say "note: ${INSTALL_DIR} is not on your PATH; add it with: export PATH=\"${INSTALL_DIR}:\$PATH\"" ;;
  esac
  say "next: lmstore server --no-auth   (then open http://localhost:8080/ui/)"
}

main "$@"
