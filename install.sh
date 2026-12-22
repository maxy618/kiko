#!/usr/bin/env sh
set -eu

REPO="maxy618/kiko"
BIN_NAME="kiko"
IS_TERMUX=0
if [ -n "${TERMUX_VERSION:-}" ] || [ "$(uname -o 2>/dev/null || true)" = "Android" ]; then
  IS_TERMUX=1
fi
if [ "$IS_TERMUX" -eq 1 ]; then
  INSTALL_DIR="${KIKO_INSTALL_DIR:-${PREFIX:-$HOME/.local}/bin}"
else
  INSTALL_DIR="${KIKO_INSTALL_DIR:-$HOME/.local/bin}"
fi
FROM_SOURCE=0
if [ "$IS_TERMUX" -eq 1 ]; then
  FROM_SOURCE=1
fi
NO_MODIFY_PATH=0
NO_SETUP=0

for arg in "$@"; do
  case "$arg" in
    --from-source) FROM_SOURCE=1 ;;
    --no-modify-path) NO_MODIFY_PATH=1 ;;
    --no-setup) NO_SETUP=1 ;;
    -h|--help)
      echo "Usage: install.sh [--from-source] [--no-modify-path] [--no-setup]"
      echo "Installs $BIN_NAME into \$KIKO_INSTALL_DIR (default: ~/.local/bin), updates PATH, and runs setup on first install."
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
  if [ "$IS_TERMUX" -eq 1 ]; then
    if ! command -v cargo >/dev/null 2>&1 || ! command -v git >/dev/null 2>&1; then
      echo "Installing Rust and git via Termux pkg..."
      pkg install -y rust git
    fi
  elif ! command -v cargo >/dev/null 2>&1; then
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

add_to_path() {
  sh_name="$(basename "${SHELL:-sh}")"
  case "$sh_name" in
    fish)
      rc="$HOME/.config/fish/config.fish"
      line="fish_add_path \"$INSTALL_DIR\""
      mkdir -p "$HOME/.config/fish"
      reload_cmd="source $rc"
      ;;
    zsh)
      rc="$HOME/.zshrc"
      line="export PATH=\"$INSTALL_DIR:\$PATH\""
      reload_cmd="source $rc"
      ;;
    bash)
      if [ -f "$HOME/.bashrc" ]; then
        rc="$HOME/.bashrc"
      else
        rc="$HOME/.profile"
      fi
      line="export PATH=\"$INSTALL_DIR:\$PATH\""
      reload_cmd="source $rc"
      ;;
    *)
      rc="$HOME/.profile"
      line="export PATH=\"$INSTALL_DIR:\$PATH\""
      reload_cmd=". $rc"
      ;;
  esac

  if [ -f "$rc" ] && grep -Fq "$INSTALL_DIR" "$rc"; then
    echo "PATH entry already present in $rc (run: $reload_cmd)"
  else
    printf '\n# kiko\n%s\n' "$line" >> "$rc"
    echo "Added $INSTALL_DIR to $rc (reload current shell with: $reload_cmd)"
  fi
}

case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *)
    if [ "$NO_MODIFY_PATH" -eq 1 ]; then
      echo "Add $INSTALL_DIR to your PATH: export PATH=\"$INSTALL_DIR:\$PATH\""
    else
      add_to_path
      PATH="$INSTALL_DIR:$PATH"
      export PATH
    fi
    ;;
esac

cfg_file="${XDG_CONFIG_HOME:-$HOME/.config}/$BIN_NAME/config.toml"
if [ "$NO_SETUP" -eq 1 ]; then
  echo "Run: $BIN_NAME setup"
elif [ -f "$cfg_file" ]; then
  echo "$BIN_NAME is already configured (run '$BIN_NAME settings' to change provider or model)."
elif [ -r /dev/tty ] && [ -w /dev/tty ]; then
  echo "Launching $BIN_NAME setup..."
  "$INSTALL_DIR/$BIN_NAME" setup </dev/tty >/dev/tty 2>&1
else
  echo "Run: $BIN_NAME setup"
fi
