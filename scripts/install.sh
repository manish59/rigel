#!/usr/bin/env bash
# Build Rigel from this checkout and install it for the current user.
#
#   ./scripts/install.sh              build + install the desktop app and the `rigel` CLI
#   ./scripts/install.sh --deps       also install missing system packages (asks for sudo on Linux)
#   ./scripts/install.sh --no-python  build without the Python script engine (smaller, no LGPL parts)
#   ./scripts/install.sh --uninstall  remove what this script installed
#   ./scripts/install.sh --check      set up and check prerequisites only, don't build
#
# Rust: if the installed Rust is missing or older than the workspace needs, a private toolchain
# is downloaded into ~/.local/share/rigel/rust (RIGEL_RUST_DIR) and used only for this build.
# Your own Rust setup (rustup default, ~/.cargo, shell profile) is never changed.
#
# macOS: Rigel.app goes to ~/Applications, `rigel` to ~/.local/bin.
# Linux: binaries to ~/.local/bin, a menu entry and icons under ~/.local/share.
# Nothing is installed system-wide and no sudo is needed except for --deps on Linux.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
bin_dir="${RIGEL_BIN_DIR:-$HOME/.local/bin}"
app_dir="${RIGEL_APP_DIR:-$HOME/Applications}"
share="${XDG_DATA_HOME:-$HOME/.local/share}"
deps=0 python=1 uninstall=0 check=0

for a in "$@"; do
  case "$a" in
    --deps) deps=1 ;;
    --no-python) python=0 ;;
    --uninstall) uninstall=1 ;;
    --check) check=1 ;;
    -h|--help) sed -n '2,17p' "$0"; exit 0 ;;
    *) echo "unknown option: $a (see --help)" >&2; exit 2 ;;
  esac
done

os=$(uname -s)
say() { printf '\033[1m==>\033[0m %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

if [ "$uninstall" = 1 ]; then
  rm -f "$bin_dir/rigel" "$bin_dir/rigel-desktop"
  rm -rf "$app_dir/Rigel.app"
  rm -f "$share/applications/dev.rigel.Rigel.desktop"
  find "$share/icons/hicolor" -name 'dev.rigel.Rigel.png' -delete 2>/dev/null || true
  rm -rf "${RIGEL_RUST_DIR:-$share/rigel/rust}"
  say "Removed Rigel. Your collections and settings were left in place."
  exit 0
fi

# ---------------------------------------------------------------- prerequisites
need_rust=$(sed -n 's/^rust-version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)
rust_ok() { # $1 = rustc binary; true when it is at least $need_rust
  local have
  have=$("$1" --version 2>/dev/null | awk '{print $2}') || return 1
  [ -n "$have" ] || return 1
  [ -z "$need_rust" ] || [ "$(printf '%s\n%s\n' "$need_rust" "$have" | sort -V | head -1)" = "$need_rust" ]
}

if ! command -v cargo >/dev/null 2>&1; then
  [ -x "$HOME/.cargo/bin/cargo" ] && export PATH="$HOME/.cargo/bin:$PATH"
fi
if command -v cargo >/dev/null 2>&1 && rust_ok rustc; then
  say "Using installed Rust $(rustc --version | awk '{print $2}')"
else
  # Private toolchain: isolated from the user's own Rust, reused by later installs.
  rust_dir="${RIGEL_RUST_DIR:-$share/rigel/rust}"
  export RUSTUP_HOME="$rust_dir/rustup" CARGO_HOME="$rust_dir/cargo"
  export PATH="$CARGO_HOME/bin:$PATH"
  if [ -x "$CARGO_HOME/bin/rustup" ]; then
    say "Updating Rigel's private Rust toolchain in $rust_dir"
    "$CARGO_HOME/bin/rustup" update stable --no-self-update >/dev/null
  else
    found=$( (command -v rustc >/dev/null && rustc --version | awk '{print $2}') || echo none)
    say "Rust $need_rust+ is needed (found: $found). Installing a private toolchain in $rust_dir"
    say "(your own Rust setup is not changed)"
    command -v curl >/dev/null 2>&1 || die "curl is required to download Rust"
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
      | sh -s -- -y --no-modify-path --profile minimal --default-toolchain stable >/dev/null
  fi
  rust_ok "$CARGO_HOME/bin/rustc" || die "could not set up Rust $need_rust+ in $rust_dir"
  say "Using Rust $("$CARGO_HOME/bin/rustc" --version | awk '{print $2}') from $rust_dir"
fi

case "$os" in
  Darwin)
    xcode-select -p >/dev/null 2>&1 || die "Xcode command line tools are missing. Run: xcode-select --install"
    if ! command -v cmake >/dev/null 2>&1; then
      if [ "$deps" = 1 ] && command -v brew >/dev/null 2>&1; then
        say "Installing cmake with Homebrew"; brew install cmake
      else
        die "cmake is required (for the Kafka client). Run: brew install cmake   (or re-run with --deps)"
      fi
    fi
    ;;
  Linux)
    pkgs="build-essential cmake pkg-config libdbus-1-dev libssl-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan-dev libx11-xcb-dev libfontconfig-dev libasound2-dev"
    if command -v apt-get >/dev/null 2>&1; then
      missing=$(for p in $pkgs; do dpkg -s "$p" >/dev/null 2>&1 || printf '%s ' "$p"; done)
      if [ -n "$missing" ]; then
        if [ "$deps" = 1 ]; then
          say "Installing system packages: $missing"
          sudo apt-get update && sudo apt-get install -y --no-install-recommends $missing
        else
          die "missing system packages: $missing
Run: sudo apt-get install $missing   (or re-run with --deps)"
        fi
      fi
    else
      say "Not a Debian/Ubuntu system: make sure the equivalents of these are installed: $pkgs"
    fi
    ;;
  *) die "unsupported OS $os (on Windows use scripts/install.ps1)" ;;
esac

[ "$check" = 1 ] && { say "Prerequisites OK"; exit 0; }

# ------------------------------------------------------------------------ build
features=()
[ "$python" = 0 ] && features=(--no-default-features)
say "Building Rigel (install profile: optimized, built in parallel)."
(cd "$root" && cargo build --profile install --locked -p rigel-cli -p rigel-desktop ${features[@]+"${features[@]}"})

version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)
mkdir -p "$bin_dir"
install -m 0755 "$root/target/install/rigel" "$bin_dir/rigel"

case "$os" in
  Darwin)
    mkdir -p "$app_dir"
    app=$("$root/packaging/scripts/build-macos-app.sh" "$version" "$root/target/install/rigel-desktop" "$app_dir")
    say "Installed $app (open it from Launchpad, Spotlight or ~/Applications)"
    ;;
  Linux)
    install -m 0755 "$root/target/install/rigel-desktop" "$bin_dir/rigel-desktop"
    mkdir -p "$share/applications"
    sed "s|^Exec=rigel-desktop|Exec=$bin_dir/rigel-desktop|" \
      "$root/packaging/linux/dev.rigel.Rigel.desktop" > "$share/applications/dev.rigel.Rigel.desktop"
    for n in 16 32 48 64 128 256 512; do
      d="$share/icons/hicolor/${n}x${n}/apps"
      mkdir -p "$d" && cp "$root/packaging/icons/rigel-$n.png" "$d/dev.rigel.Rigel.png"
    done
    command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$share/applications" || true
    say "Installed rigel-desktop (find \"Rigel\" in your app menu)"
    ;;
esac

say "Installed the CLI: $bin_dir/rigel"
case ":$PATH:" in
  *":$bin_dir:"*) ;;
  *) echo "Note: $bin_dir is not on your PATH. Add this to your shell profile:
  export PATH=\"$bin_dir:\$PATH\"" ;;
esac
say "Update later with: git pull && ./scripts/install.sh"
