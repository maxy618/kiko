#!/usr/bin/env sh
set -eu

REPO="maxy618/kiko"
BIN_NAME="kiko"
INSTALL_DIR="${KIKO_INSTALL_DIR:-$HOME/.local/bin}"
FROM_SOURCE=0

for arg in "$@"; do
  case "$arg" in
    --from-source) FROM_SOURCE=1 ;;
    -h|--help)
      echo "Usage: install.sh [--from-source]"
      echo "Installs $BIN_NAME into \$KIKO_INSTALL_DIR (default: ~/.local/bin)."
      exit 0
      ;;
  esac
done

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"
  if [ "$os" != "Linux" ]; then
    echo "Error: kiko currently targets Linux (detected: $os)." >&2
    exit 1
  fi
  case "$arch" in
    x86_64|amd64) echo "x86_64-unknown-linux-musl" ;;
    aarch64|arm64) echo "aarch64-unknown-linux-musl" ;;
    *)
      echo "Unsupported architecture: $arch (try --from-source)." >&2
      exit 1
      ;;
  esac
}

install_from_source() {
  if ! command -v cargo >/dev/null 2>&1; then
    echo "Installing Rust toolchain via rustup..."
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain stable --profile minimal
    PATH="$HOME/.cargo/bin:$PATH"
    export PATH
  fi
  tmpdir="$(mktemp -d)"
  trap 'rm -rf "$tmpdir"' EXIT
  echo "Building $BIN_NAME from source..."
  git clone --depth 1 "https://github.com/$REPO.git" "$tmpdir/kiko"
  cargo build --release --manifest-path "$tmpdir/kiko/Cargo.toml"
  mkdir -p "$INSTALL_DIR"
  install -m 0755 "$tmpdir/kiko/target/release/$BIN_NAME" "$INSTALL_DIR/$BIN_NAME"
}

mkdir -p "$INSTALL_DIR"

if [ "$FROM_SOURCE" -eq 1 ]; then
  install_from_source
else
  target="$(detect_target)"
  url="https://github.com/$REPO/releases/latest/download/${BIN_NAME}-${target}.tar.gz"
  tmpdir="$(mktemp -d)"
  trap 'rm -rf "$tmpdir"' EXIT

  echo "Downloading $BIN_NAME ($target)..."
  if curl -fsSL "$url" -o "$tmpdir/kiko.tar.gz"; then
    tar -xzf "$tmpdir/kiko.tar.gz" -C "$tmpdir"
    install -m 0755 "$tmpdir/$BIN_NAME" "$INSTALL_DIR/$BIN_NAME"
  else
    echo "No prebuilt release found for $target yet — falling back to source build."
    install_from_source
  fi
fi

echo "✓ Installed $BIN_NAME to $INSTALL_DIR/$BIN_NAME"

case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *)
    echo ""
    echo "Add $INSTALL_DIR to your PATH:"
    echo "  export PATH=\"$INSTALL_DIR:\$PATH\""
    ;;
esac

echo "Run: $BIN_NAME demo   or   $BIN_NAME setup"
