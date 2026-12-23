#!/usr/bin/env sh
set -eu

REPO="givememonkblanc/manta"
BIN="manta"
INSTALL_DIR="${MANTA_INSTALL_DIR:-$HOME/.local/bin}"

OS="$(uname -s)"
ARCH="$(uname -m)"

case "$OS" in
  Linux)  OS_TARGET="unknown-linux-gnu" ;;
  Darwin) OS_TARGET="apple-darwin" ;;
  *)
    echo "Unsupported OS: $OS (build from source with: cargo build --release -p rustcode-cli)" >&2
    exit 1
    ;;
esac

case "$ARCH" in
  x86_64|amd64)  ARCH_TARGET="x86_64" ;;
  arm64|aarch64) ARCH_TARGET="aarch64" ;;
  *)
    echo "Unsupported architecture: $ARCH" >&2
    exit 1
    ;;
esac

TARGET="${ARCH_TARGET}-${OS_TARGET}"
ASSET="${BIN}-${TARGET}.tar.gz"
BASE_URL="https://github.com/${REPO}/releases/latest/download"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

echo "Downloading ${BIN} (${TARGET}) from ${REPO}..."
if ! curl -fsSL "${BASE_URL}/${ASSET}" -o "${TMP}/${ASSET}"; then
  echo "Prebuilt binary not found for ${TARGET} yet." >&2
  echo "Build from source instead:" >&2
  echo "  git clone https://github.com/${REPO}.git && cd manta && cargo build --release --locked -p rustcode-cli" >&2
  exit 1
fi

if curl -fsSL "${BASE_URL}/SHA256SUMS" -o "${TMP}/SHA256SUMS" 2>/dev/null; then
  if command -v sha256sum >/dev/null 2>&1; then
    (cd "$TMP" && grep " ${ASSET}\$" SHA256SUMS | sha256sum -c -)
  elif command -v shasum >/dev/null 2>&1; then
    (cd "$TMP" && grep " ${ASSET}\$" SHA256SUMS | shasum -a 256 -c -)
  fi
fi

mkdir -p "$INSTALL_DIR"
tar -xzf "${TMP}/${ASSET}" -C "$TMP"
install -m 755 "${TMP}/${BIN}" "${INSTALL_DIR}/${BIN}"

echo "Installed ${BIN} to ${INSTALL_DIR}/${BIN}"
case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *) echo "Add to PATH: export PATH=\"${INSTALL_DIR}:\$PATH\"" ;;
esac
echo "Tip: install Remora too for automatic 43-50% LLM cost routing:"
echo "  curl -fsSL https://raw.githubusercontent.com/givememonkblanc/remora/main/install.sh | sh"
echo "Run 'manta' to start."
