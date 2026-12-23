#!/usr/bin/env sh
set -eu

MANTA_REPO="givememonkblanc/manta"
REMORA_REPO="givememonkblanc/remora"
INSTALL_DIR="${MANTA_INSTALL_DIR:-$HOME/.local/bin}"

INSTALL_REMORA="yes"
INSTALL_OLLAMA="no"
NONINTERACTIVE="${MANTA_NONINTERACTIVE:-0}"
REMORA_EXPLICIT=0
OLLAMA_EXPLICIT=0

for arg in "$@"; do
  case "$arg" in
    --with-remora) INSTALL_REMORA="yes"; REMORA_EXPLICIT=1 ;;
    --no-remora)   INSTALL_REMORA="no";  REMORA_EXPLICIT=1 ;;
    --with-ollama) INSTALL_OLLAMA="yes"; OLLAMA_EXPLICIT=1 ;;
    --no-ollama)   INSTALL_OLLAMA="no";  OLLAMA_EXPLICIT=1 ;;
    -y|--yes)      NONINTERACTIVE=1 ;;
    -h|--help)
      cat <<'EOF'
Manta unified installer

Usage: install.sh [options]
  --with-remora    Install Remora LLM cost router alongside Manta (default)
  --no-remora      Install Manta only (skip Remora)
  --with-ollama    Also install Ollama for local offline AI models
  --no-ollama      Skip Ollama installation (default)
  -y, --yes        Skip interactive prompts and use defaults
EOF
      exit 0
      ;;
    *)
      echo "Unknown option: $arg (use --help for usage)" >&2
      exit 1
      ;;
  esac
done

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

# Interactive component selection when attached to a terminal (works with `curl ... | sh`)
if [ "$NONINTERACTIVE" != "1" ] && [ -r /dev/tty ]; then
  echo ""
  echo "Manta Unified Installer (${TARGET})"
  echo "  [✓] Manta   — Rust coding agent (core)"
  echo "  [✓] Remora  — Adaptive LLM cost router, -43–50% bill (recommended)"
  echo "  [ ] Ollama  — Local offline AI models (optional)"
  echo ""

  if [ "$REMORA_EXPLICIT" = "0" ]; then
    printf "Install Remora alongside Manta? (recommended) [Y/n]: " > /dev/tty
    if IFS= read -r ans < /dev/tty; then
      case "$ans" in
        [nN]|[nN][oO]) INSTALL_REMORA="no" ;;
        *) INSTALL_REMORA="yes" ;;
      esac
    fi
  fi

  if [ "$OLLAMA_EXPLICIT" = "0" ]; then
    if command -v ollama >/dev/null 2>&1; then
      echo "Ollama: already installed ($(command -v ollama))"
    else
      printf "Also install Ollama for local offline models? [y/N]: " > /dev/tty
      if IFS= read -r ans < /dev/tty; then
        case "$ans" in
          [yY]|[yY][eE][sS]) INSTALL_OLLAMA="yes" ;;
          *) INSTALL_OLLAMA="no" ;;
        esac
      fi
    fi
  fi
  echo ""
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
mkdir -p "$INSTALL_DIR"

install_github_bin() {
  repo="$1"
  bin="$2"
  required="$3"
  asset="${bin}-${TARGET}.tar.gz"
  base_url="https://github.com/${repo}/releases/latest/download"
  sub="${TMP}/${bin}"
  mkdir -p "$sub"

  echo "Downloading ${bin} (${TARGET}) from ${repo}..."
  if ! curl -fsSL "${base_url}/${asset}" -o "${sub}/${asset}"; then
    if [ "$required" = "yes" ]; then
      echo "Prebuilt binary not found for ${TARGET}." >&2
      echo "Build from source instead:" >&2
      echo "  git clone https://github.com/${repo}.git && cd ${bin} && cargo build --release --locked" >&2
      exit 1
    else
      echo "Warning: could not download ${bin} for ${TARGET} (continuing with Manta)." >&2
      return 1
    fi
  fi

  if curl -fsSL "${base_url}/SHA256SUMS" -o "${sub}/SHA256SUMS" 2>/dev/null; then
    if command -v sha256sum >/dev/null 2>&1; then
      (cd "$sub" && grep " ${asset}\$" SHA256SUMS | sha256sum -c -)
    elif command -v shasum >/dev/null 2>&1; then
      (cd "$sub" && grep " ${asset}\$" SHA256SUMS | shasum -a 256 -c -)
    fi
  fi

  tar -xzf "${sub}/${asset}" -C "$sub"
  install -m 755 "${sub}/${bin}" "${INSTALL_DIR}/${bin}"
  echo "Installed ${bin} -> ${INSTALL_DIR}/${bin}"
}

install_github_bin "$MANTA_REPO" "manta" "yes"

if [ "$INSTALL_REMORA" = "yes" ]; then
  install_github_bin "$REMORA_REPO" "remora" "no" || true
fi

if [ "$INSTALL_OLLAMA" = "yes" ]; then
  if command -v ollama >/dev/null 2>&1; then
    echo "Ollama is already installed."
  elif [ "$OS" = "Linux" ]; then
    echo "Installing Ollama..."
    curl -fsSL https://ollama.com/install.sh | sh || echo "Warning: Ollama install did not finish; install later from https://ollama.com/download" >&2
  else
    echo "On macOS, install Ollama via 'brew install ollama' or https://ollama.com/download"
  fi
fi

echo ""
echo "Installation complete!"
case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *)
    echo "Add to PATH:"
    echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
    ;;
esac
echo ""
echo "Run 'manta' to start."
echo "On first launch, Manta opens a setup picker for:"
echo "  1. ChatGPT OAuth sign-in (no Codex CLI required)"
echo "  2. OpenAI / Anthropic / Gemini API keys"
echo "  3. Remora cost-routing gateway"
echo "  4. Local Ollama models"
