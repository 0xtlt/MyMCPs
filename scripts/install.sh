#!/bin/sh
# Install the `mymcp` CLI binary from GitHub Releases (macOS and Linux).
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/0xtlt/MyMCPs/main/scripts/install.sh | sh
#
# Environment variables:
#   MYMCP_VERSION      Exact release tag to install (e.g. v0.5.0); defaults to latest stable
#   MYMCP_INSTALL_DIR  Destination directory; defaults to ~/.local/bin

set -eu

REPO="0xtlt/MyMCPs"
INSTALL_DIR="${MYMCP_INSTALL_DIR:-$HOME/.local/bin}"

need_cmd() {
  if ! command -v "$1" >/dev/null 2>&1; then
    echo "error: required command '$1' was not found in PATH" >&2
    exit 1
  fi
}

need_cmd curl
need_cmd tar

OS="$(uname -s)"
ARCH="$(uname -m)"

case "$OS" in
  Darwin)
    case "$ARCH" in
      arm64|aarch64) TARGET="aarch64-apple-darwin" ;;
      x86_64)        TARGET="x86_64-apple-darwin" ;;
      *) echo "error: unsupported macOS architecture: $ARCH" >&2; exit 1 ;;
    esac
    ;;
  Linux)
    case "$ARCH" in
      x86_64|amd64)  TARGET="x86_64-unknown-linux-gnu" ;;
      aarch64|arm64) TARGET="aarch64-unknown-linux-gnu" ;;
      *) echo "error: unsupported Linux architecture: $ARCH" >&2; exit 1 ;;
    esac
    ;;
  *)
    echo "error: unsupported operating system: $OS (use scripts/install.ps1 on Windows)" >&2
    exit 1
    ;;
esac

if [ -n "${MYMCP_VERSION:-}" ]; then
  TAG="$MYMCP_VERSION"
else
  TAG="$(
    curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest" \
      | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
      | head -n 1
  )"
  if [ -z "$TAG" ]; then
    echo "error: could not determine the latest MyMCPs release tag" >&2
    exit 1
  fi
fi

ARCHIVE="mymcp-${TAG}-${TARGET}.tar.gz"
CHECKSUMS="mymcp-${TAG}-checksums.txt"
BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "Downloading ${ARCHIVE}..."
curl -fsSL "${BASE_URL}/${ARCHIVE}" -o "${TMP_DIR}/${ARCHIVE}"
curl -fsSL "${BASE_URL}/${CHECKSUMS}" -o "${TMP_DIR}/${CHECKSUMS}"

EXPECTED="$(awk -v name="$ARCHIVE" '$2 == name || $2 == "*" name { print $1; exit }' "${TMP_DIR}/${CHECKSUMS}")"
if [ -z "$EXPECTED" ]; then
  echo "error: checksum for ${ARCHIVE} not found in ${CHECKSUMS}" >&2
  exit 1
fi

if command -v sha256sum >/dev/null 2>&1; then
  ACTUAL="$(sha256sum "${TMP_DIR}/${ARCHIVE}" | awk '{ print $1 }')"
elif command -v shasum >/dev/null 2>&1; then
  ACTUAL="$(shasum -a 256 "${TMP_DIR}/${ARCHIVE}" | awk '{ print $1 }')"
else
  echo "error: neither sha256sum nor shasum is available to verify the download" >&2
  exit 1
fi

if [ "$EXPECTED" != "$ACTUAL" ]; then
  echo "error: SHA-256 checksum mismatch for ${ARCHIVE}" >&2
  exit 1
fi

mkdir -p "$INSTALL_DIR"
tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "$TMP_DIR"
install -m 0755 "${TMP_DIR}/mymcp" "${INSTALL_DIR}/mymcp"

echo "Installed mymcp (${TAG}) to ${INSTALL_DIR}/mymcp"
case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *)
    echo "Add ${INSTALL_DIR} to your PATH to run 'mymcp' from anywhere:"
    echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
    ;;
esac
