#!/bin/sh
# Install Rigel (desktop app + `rigel` CLI) for the current user. macOS and Linux.
# (Windows: scripts/install.ps1.)
#
#   curl -fsSL https://raw.githubusercontent.com/manish59/rigel/main/scripts/install.sh | sh
#   ... | sh -s -- --version 0.9.0-beta.1   a specific release
#   ... | sh -s -- --channel beta           newest release including pre-releases
#   ... | sh -s -- --cli-only               only the `rigel` command
#   ... | sh -s -- --uninstall              remove what this script installed (either kind)
#   ./scripts/install.sh --from-source      build this checkout instead (needs Rust, CMake)
#   ./scripts/install.sh --from-source --deps        also install missing system packages
#   ./scripts/install.sh --from-source --no-python   build without the Python script engine
#   ./scripts/install.sh --check            check prerequisites only
#   ... | sh -s -- --with-mcp               also connect Rigel's MCP server to the AI assistants
#                                           found (Claude Code, Codex, Cursor, ...) without asking
#   ... | sh -s -- --no-mcp                 never offer to connect AI assistants
#
# Default: the prebuilt release from GitHub. Every download is checked against the release's
# SHA256SUMS before anything is installed; a mismatch stops the install. Files downloaded
# by curl carry no quarantine flag, so the unsigned beta opens without a Gatekeeper prompt.
# Environment: RIGEL_VERSION, RIGEL_CHANNEL (stable|beta), RIGEL_REPO,
# RIGEL_RELEASE_BASE_URL (download from here instead of GitHub; needs RIGEL_VERSION),
# RIGEL_BIN_DIR, RIGEL_APP_DIR, RIGEL_RUST_DIR, RIGEL_WITH_MCP=1, RIGEL_NO_MCP=1.
#
# AI assistants: after installing, the script looks for installed assistants. If it finds any
# and a terminal is available (also when piped from curl), it asks once whether to add Rigel's
# MCP server to their user-level config (`rigel mcp install --client all --scope user --write`).
# Without a terminal it only prints that command. It never trusts a project and never lets the
# agent write without asking; `--uninstall` removes the entries again.
#
# From source: if the installed Rust is missing or older than the workspace needs, a private
# toolchain is downloaded into ~/.local/share/rigel/rust (RIGEL_RUST_DIR) and used only for
# this build. Your own Rust setup (rustup default, ~/.cargo, shell profile) is never changed.
#
# macOS: Rigel.app goes to ~/Applications, `rigel` to ~/.local/bin.
# Linux: binaries to ~/.local/bin, a menu entry and icons under ~/.local/share.
# Nothing is installed system-wide and no sudo is needed except for --deps on Linux.
set -eu

# Everything runs from `main`, called on the last line: a download cut off half-way
# defines functions but runs nothing (RIGEL-AUDIT-068).
main() {
repo="${RIGEL_REPO:-manish59/rigel}"
bin_dir="${RIGEL_BIN_DIR:-$HOME/.local/bin}"
app_dir="${RIGEL_APP_DIR:-$HOME/Applications}"
share="${XDG_DATA_HOME:-$HOME/.local/share}"
version="${RIGEL_VERSION:-}"
channel="${RIGEL_CHANNEL:-stable}"
base_url="${RIGEL_RELEASE_BASE_URL:-}"
deps=0 python=1 uninstall=0 check=0 from_source=0 cli_only=0
with_mcp=0 no_mcp=0
[ "${RIGEL_WITH_MCP:-0}" = 1 ] && with_mcp=1
[ "${RIGEL_NO_MCP:-0}" = 1 ] && no_mcp=1

while [ $# -gt 0 ]; do
  case "$1" in
    --version) version="${2:?--version needs a value}"; shift ;;
    --version=*) version="${1#*=}" ;;
    --channel) channel="${2:?--channel needs stable or beta}"; shift ;;
    --channel=*) channel="${1#*=}" ;;
    --cli-only) cli_only=1 ;;
    --from-source) from_source=1 ;;
    --deps) deps=1 ;;
    --no-python) python=0 ;;
    --uninstall) uninstall=1 ;;
    --check) check=1 ;;
    --with-mcp) with_mcp=1 ;;
    --no-mcp) no_mcp=1 ;;
    -h|--help) sed -n '2,40p' "$0" 2>/dev/null || echo "see https://github.com/$repo/blob/main/scripts/install.sh"; exit 0 ;;
    *) echo "unknown option: $1 (see --help)" >&2; exit 2 ;;
  esac
  shift
done
case "$channel" in stable|beta) ;; *) echo "--channel must be stable or beta" >&2; exit 2 ;; esac
version="${version#v}"

os=$(uname -s)
say() { printf '\033[1m==>\033[0m %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || die "this installer needs \`$1\`"; }

if [ "$uninstall" = 1 ]; then
  # Disconnect the AI assistants first (best effort): the command needs the binary.
  if [ -x "$bin_dir/rigel" ]; then
    "$bin_dir/rigel" mcp uninstall --client all --scope user --write || \
      say "Could not remove Rigel from every AI assistant config; check them by hand."
  fi
  rm -f "$bin_dir/rigel" "$bin_dir/rigel-desktop"
  rm -rf "$app_dir/Rigel.app"
  rm -f "$share/applications/dev.rigel.Rigel.desktop"
  find "$share/icons/hicolor" -name 'dev.rigel.Rigel.png' -delete 2>/dev/null || true
  rm -rf "${RIGEL_RUST_DIR:-$share/rigel/rust}"
  say "Removed Rigel. Your collections and settings were left in place."
  exit 0
fi

case "$os" in
  Darwin|Linux) ;;
  *) die "unsupported OS $os (on Windows use scripts/install.ps1)" ;;
esac

# Puts the menu entry and icons in place for a Linux rigel-desktop in $bin_dir.
linux_menu_entry() { # $1 = .desktop template, $2.. = icon files "<size>:<png>"
  tmpl=$1; shift
  mkdir -p "$share/applications"
  sed "s|^Exec=[^ ]*|Exec=$bin_dir/rigel-desktop|" "$tmpl" > "$share/applications/dev.rigel.Rigel.desktop"
  for pair in "$@"; do
    n=${pair%%:*} png=${pair#*:}
    d="$share/icons/hicolor/${n}x${n}/apps"
    mkdir -p "$d" && cp "$png" "$d/dev.rigel.Rigel.png"
  done
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$share/applications" || true
  fi
}

path_note() {
  case ":$PATH:" in
    *":$bin_dir:"*) ;;
    *) say "Note: $bin_dir is not on your PATH. Add it to your shell profile:"
       echo "  export PATH=\"$bin_dir:\$PATH\"" ;;
  esac
}

# Offers to add Rigel's MCP server to the AI assistants found on this machine.
mcp_connect() {
  if [ "$no_mcp" = 1 ] || [ ! -x "$bin_dir/rigel" ]; then return 0; fi
  found=$("$bin_dir/rigel" mcp status --porcelain 2>/dev/null) || return 0
  todo=$(printf '%s\n' "$found" | awk -F'\t' '$3=="not-connected"{print $2}')
  [ -n "$todo" ] || return 0
  names=$(printf '%s\n' "$todo" | paste -sd, - | sed 's/,/, /g')
  # Every tool, validation included (`rigel mcp` alone serves only `core`, ADR 0049); a
  # release without profiles does not know the flag.
  has_profile=0
  if "$bin_dir/rigel" mcp install --help 2>/dev/null | grep -q -- '--profile'; then
    has_profile=1
    cmd="rigel mcp install --client all --scope user --write --profile all"
  else
    cmd="rigel mcp install --client all --scope user --write"
  fi
  # As root (sudo) the files would end up owned by root in someone's home: never edit them.
  if [ "$(id -u)" = 0 ]; then
    say "Found AI assistants ($names). Run this as your normal user (not root) to connect them: $cmd"
    return 0
  fi
  # CI has nobody to ask: only an explicit --with-mcp connects.
  if [ "$with_mcp" != 1 ] && [ -n "${CI:-}" ]; then
    say "Found AI assistants ($names). To connect Rigel's MCP server to them, run: $cmd"
    return 0
  fi
  answer=y
  if [ "$with_mcp" != 1 ]; then
    # Piped from curl, stdin is the script: ask on the terminal instead, if there is one.
    if [ -t 0 ]; then tty=/dev/stdin
    elif ( : </dev/tty ) 2>/dev/null; then tty=/dev/tty
    else tty=""; fi
    if [ -z "$tty" ]; then
      say "Found AI assistants ($names). To connect Rigel's MCP server to them, run: $cmd"
      return 0
    fi
    printf 'Connect Rigel to %s? [Y/n] ' "$names" >&2
    read -r answer <"$tty" || answer=n
  fi
  case "$answer" in
    ""|y|Y|yes|YES|Yes) ;;
    *) say "Skipped. To connect later, run: $cmd"; return 0 ;;
  esac
  if [ "$has_profile" = 1 ]; then
    "$bin_dir/rigel" mcp install --client all --scope user --write --profile all
  else
    "$bin_dir/rigel" mcp install --client all --scope user --write
  fi || say "Could not connect every assistant. Run \`$cmd\` to see why."
}

# =================================================================== prebuilt
if [ "$from_source" = 0 ]; then
  need curl
  need tar
  arch=$(uname -m)
  case "$arch" in
    x86_64|amd64) arch=x86_64 ;;
    arm64|aarch64) arch=aarch64 ;;
    *) die "unsupported CPU: $arch (try --from-source)" ;;
  esac
  case "$os" in
    Darwin) target="$arch-apple-darwin"; need hdiutil ;;
    *) target="$arch-unknown-linux-gnu" ;;
  esac
  if command -v sha256sum >/dev/null 2>&1; then sha() { sha256sum "$1" | cut -d' ' -f1; }
  else need shasum; sha() { shasum -a 256 "$1" | cut -d' ' -f1; }; fi
  [ "$check" = 1 ] && { say "Prerequisites OK (prebuilt $target)"; exit 0; }

  if [ -z "$base_url" ]; then
    api="${RIGEL_API:-https://api.github.com}/repos/$repo/releases"
    # shellcheck disable=SC2020 # one JSON field per line, however it was formatted
    tag_of() { curl -fsSL -H 'Accept: application/vnd.github+json' "$1" 2>/dev/null \
      | tr ',{}[]' '\n\n\n\n\n' | grep -m1 '"tag_name"' | sed 's/.*"tag_name": *"\([^"]*\)".*/\1/'; }
    if [ -z "$version" ]; then
      tag=""
      [ "$channel" = stable ] && tag=$(tag_of "$api/latest" || true)
      if [ -z "$tag" ]; then
        # beta channel, or no stable release yet: the newest release, pre-releases included.
        tag=$(tag_of "$api?per_page=1" || true)
        [ -n "$tag" ] && [ "$channel" = stable ] && say "No stable release yet; using the newest pre-release."
      fi
      [ -n "$tag" ] || die "no Rigel release found on github.com/$repo yet.
Build from a checkout instead: git clone https://github.com/$repo && cd rigel && ./scripts/install.sh --from-source"
      version="${tag#v}"
    fi
    base_url="https://github.com/$repo/releases/download/v$version"
  elif [ -z "$version" ]; then
    die "RIGEL_RELEASE_BASE_URL needs RIGEL_VERSION (or --version)"
  fi

  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT INT TERM
  curl -fsSL -o "$tmp/SHA256SUMS" "$base_url/SHA256SUMS" \
    || die "release $version has no SHA256SUMS at $base_url; refusing to install unverified files
(no such release? try --from-source)"

  fetch() { # asset name -> path of a verified download
    f="$tmp/$1"
    say "Downloading $1" >&2
    curl -fL --progress-bar -o "$f" "$base_url/$1" \
      || die "could not download $base_url/$1 (no such release, or no build for $target? try --from-source)"
    want=$(grep " \*\{0,1\}$1\$" "$tmp/SHA256SUMS" | cut -d' ' -f1)
    [ -n "$want" ] || die "$1 is not listed in SHA256SUMS"
    got=$(sha "$f")
    [ "$got" = "$want" ] || die "checksum mismatch for $1 (expected $want, got $got); nothing was installed"
    echo "$f"
  }

  say "Installing Rigel $version for $target"
  cli=$(fetch "rigel-$version-$target.tar.gz")
  if [ "$cli_only" = 0 ]; then
    if [ "$os" = Darwin ]; then desk=$(fetch "rigel-desktop-$version-$target.dmg")
    else desk=$(fetch "rigel-desktop-$version-$target.tar.gz"); fi
  fi
  # Everything is verified: install.
  mkdir -p "$bin_dir"
  tar -xzf "$cli" -C "$tmp"
  cp "$tmp/rigel-$version-$target/rigel" "$bin_dir/rigel.new"
  chmod 0755 "$bin_dir/rigel.new" && mv "$bin_dir/rigel.new" "$bin_dir/rigel"
  say "Installed the rigel command to $bin_dir/rigel"

  if [ "$cli_only" = 0 ]; then
    if [ "$os" = Darwin ]; then
      mnt="$tmp/mnt"
      mkdir -p "$mnt" "$app_dir"
      hdiutil attach -quiet -nobrowse -readonly -mountpoint "$mnt" "$desk"
      rm -rf "$app_dir/Rigel.app.new"
      cp -R "$mnt/Rigel.app" "$app_dir/Rigel.app.new"
      hdiutil detach -quiet "$mnt"
      # Apple Silicon only runs signed code: make sure there is at least an ad-hoc signature.
      if ! codesign --verify "$app_dir/Rigel.app.new" >/dev/null 2>&1; then
        codesign --force --deep --sign - "$app_dir/Rigel.app.new"
      fi
      rm -rf "$app_dir/Rigel.app"
      mv "$app_dir/Rigel.app.new" "$app_dir/Rigel.app"
      say "Installed Rigel.app to $app_dir"
    else
      tar -xzf "$desk" -C "$tmp"
      d="$tmp/rigel-desktop-$version-$target"
      cp "$d/rigel-desktop" "$bin_dir/rigel-desktop.new"
      chmod 0755 "$bin_dir/rigel-desktop.new" && mv "$bin_dir/rigel-desktop.new" "$bin_dir/rigel-desktop"
      linux_menu_entry "$d/dev.rigel.Rigel.desktop" "256:$d/dev.rigel.Rigel.png"
      say "Installed rigel-desktop to $bin_dir and added a menu entry"
    fi
  fi
  path_note
  mcp_connect
  say "Done. Run \`rigel --help\`$( [ "$cli_only" = 0 ] && echo ', or open Rigel from your applications')."
  exit 0
fi

# ================================================================ from source
root=$(cd "$(dirname "$0")/.." 2>/dev/null && pwd)
[ -f "$root/Cargo.toml" ] && [ -d "$root/apps/rigel-desktop" ] \
  || die "--from-source runs from a checkout: git clone https://github.com/$repo && ./rigel/scripts/install.sh --from-source"

need_rust=$(sed -n 's/^rust-version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)
version_ge() { # $1 >= $2, dotted numbers
  [ "$(printf '%s\n%s\n' "$2" "$1" | sort -t. -k1,1n -k2,2n -k3,3n | head -1)" = "$2" ]
}
rust_ok() { # $1 = rustc binary; true when it is at least $need_rust
  have=$("$1" --version 2>/dev/null | awk '{print $2}') || return 1
  [ -n "$have" ] || return 1
  [ -z "$need_rust" ] || version_ge "${have%%-*}" "$need_rust"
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
    need curl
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
          # shellcheck disable=SC2086 # word splitting of the package list is intended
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
esac

[ "$check" = 1 ] && { say "Prerequisites OK"; exit 0; }

features=""
[ "$python" = 0 ] && features="--no-default-features"
say "Building Rigel (local profile: optimized, built in parallel)."
# shellcheck disable=SC2086 # $features is empty or one flag
(cd "$root" && cargo build --profile local --locked -p rigel-cli -p rigel-desktop $features)

src_version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)
mkdir -p "$bin_dir"
install -m 0755 "$root/target/local/rigel" "$bin_dir/rigel"

case "$os" in
  Darwin)
    mkdir -p "$app_dir"
    app=$("$root/packaging/scripts/build-macos-app.sh" "$src_version" "$root/target/local/rigel-desktop" "$app_dir")
    say "Installed $app (open it from Launchpad, Spotlight or ~/Applications)"
    ;;
  Linux)
    install -m 0755 "$root/target/local/rigel-desktop" "$bin_dir/rigel-desktop"
    icons=""
    for n in 16 32 48 64 128 256 512; do icons="$icons $n:$root/packaging/icons/rigel-$n.png"; done
    # shellcheck disable=SC2086 # one argument per icon
    linux_menu_entry "$root/packaging/linux/dev.rigel.Rigel.desktop" $icons
    say "Installed rigel-desktop (find \"Rigel\" in your app menu)"
    ;;
esac

say "Installed the CLI: $bin_dir/rigel"
path_note
mcp_connect
say "Update later with: git pull && ./scripts/install.sh --from-source"
}

main "$@"
