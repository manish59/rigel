#!/bin/sh
# Install Rigel from a GitHub Release (prebuilt; no Rust toolchain needed).
#
#   curl -fsSL https://raw.githubusercontent.com/manish59/rigel/main/scripts/get.sh | sh
#   ... | sh -s -- --version 0.9.0-beta.1   a specific release
#   ... | sh -s -- --cli-only                only the `rigel` command
#   ... | sh -s -- --uninstall
#
# macOS: Rigel.app -> ~/Applications, `rigel` -> ~/.local/bin.
# Linux: `rigel` and `rigel-desktop` -> ~/.local/bin, plus a menu entry and icon.
# Windows: download the .msi from https://github.com/manish59/rigel/releases instead.
# Every download is checked against the release's SHA256SUMS before anything is installed.
# Nothing is installed system-wide and no sudo is needed.
set -eu

repo="${RIGEL_REPO:-manish59/rigel}"
bin_dir="${RIGEL_BIN_DIR:-$HOME/.local/bin}"
app_dir="${RIGEL_APP_DIR:-$HOME/Applications}"
share="${XDG_DATA_HOME:-$HOME/.local/share}"
version="" cli_only=0 uninstall=0

while [ $# -gt 0 ]; do
  case "$1" in
    --version) version="${2:?--version needs a value}"; shift ;;
    --cli-only) cli_only=1 ;;
    --uninstall) uninstall=1 ;;
    -h|--help) sed -n '2,13p' "$0" 2>/dev/null || true; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
  shift
done

say() { printf '\033[1m==>\033[0m %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || die "this installer needs \`$1\`"; }

if [ "$uninstall" = 1 ]; then
  rm -f "$bin_dir/rigel" "$bin_dir/rigel-desktop"
  rm -rf "$app_dir/Rigel.app"
  rm -f "$share/applications/dev.rigel.Rigel.desktop" "$share/icons/hicolor/256x256/apps/dev.rigel.Rigel.png"
  say "Removed Rigel. Your collections and settings were left in place."
  exit 0
fi

need curl
need tar
os=$(uname -s)
arch=$(uname -m)
case "$arch" in
  x86_64|amd64) arch=x86_64 ;;
  arm64|aarch64) arch=aarch64 ;;
  *) die "unsupported CPU: $arch" ;;
esac
case "$os" in
  Darwin) target="$arch-apple-darwin"; need hdiutil ;;
  Linux) target="$arch-unknown-linux-gnu" ;;
  *) die "unsupported OS: $os (on Windows, use the .msi from https://github.com/$repo/releases)" ;;
esac
if command -v sha256sum >/dev/null 2>&1; then sha() { sha256sum "$1" | cut -d' ' -f1; }
else need shasum; sha() { shasum -a 256 "$1" | cut -d' ' -f1; }; fi

# Release metadata. Without --version, the newest release, pre-releases included (betas).
api="${RIGEL_API:-https://api.github.com}/repos/$repo/releases"
if [ -n "$version" ]; then url="$api/tags/v${version#v}"; else url="$api?per_page=1"; fi
meta=$(curl -fsSL -H 'Accept: application/vnd.github+json' "$url") \
  || die "could not read releases from github.com/$repo"
meta=$(printf '%s' "$meta" | tr ',{}[]' '\n\n\n\n\n') # one JSON field per line, however it was formatted
tag=$(printf '%s\n' "$meta" | grep -m1 '"tag_name"' | sed 's/.*"tag_name": *"\([^"]*\)".*/\1/')
[ -n "$tag" ] || die "no release found"
assets=$(printf '%s\n' "$meta" | grep '"browser_download_url"' | sed 's/.*"\(https\{0,1\}:[^"]*\)".*/\1/')
pick() { printf '%s\n' "$assets" | grep -E "$1" | head -1; }

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM
sums_url=$(pick '/SHA256SUMS$')
[ -n "$sums_url" ] || die "release $tag has no SHA256SUMS; refusing to install unverified files"
curl -fsSL -o "$tmp/SHA256SUMS" "$sums_url"

fetch() { # url -> path of a verified download
  f="$tmp/$(basename "$1")"
  say "Downloading $(basename "$1")" >&2
  curl -fL --progress-bar -o "$f" "$1"
  want=$(grep " \*\{0,1\}$(basename "$1")\$" "$tmp/SHA256SUMS" | cut -d' ' -f1)
  [ -n "$want" ] || die "$(basename "$1") is not listed in SHA256SUMS"
  [ "$(sha "$f")" = "$want" ] || die "checksum mismatch for $(basename "$1")"
  echo "$f"
}

say "Installing Rigel $tag for $target"
mkdir -p "$bin_dir"

cli=$(pick "/rigel-[^/]*-$target\.tar\.gz\$" | grep -v rigel-desktop || true)
[ -n "$cli" ] || die "release $tag has no CLI build for $target"
f=$(fetch "$cli")
tar -xzf "$f" -C "$tmp"
install -m 0755 "$tmp"/rigel-*-"$target"/rigel "$bin_dir/rigel"
say "Installed the rigel command to $bin_dir/rigel"

if [ "$cli_only" = 0 ]; then
  if [ "$os" = Darwin ]; then
    dmg_url=$(pick "/rigel-desktop-[^/]*-$target\.dmg\$")
    [ -n "$dmg_url" ] || die "release $tag has no macOS app for $target"
    f=$(fetch "$dmg_url")
    mnt="$tmp/mnt"
    mkdir -p "$mnt" "$app_dir"
    hdiutil attach -quiet -nobrowse -readonly -mountpoint "$mnt" "$f"
    rm -rf "$app_dir/Rigel.app.new"
    cp -R "$mnt/Rigel.app" "$app_dir/Rigel.app.new"
    hdiutil detach -quiet "$mnt"
    rm -rf "$app_dir/Rigel.app"
    mv "$app_dir/Rigel.app.new" "$app_dir/Rigel.app"
    say "Installed Rigel.app to $app_dir"
  else
    desk=$(pick "/rigel-desktop-[^/]*-$target\.tar\.gz\$")
    [ -n "$desk" ] || die "release $tag has no desktop build for $target"
    f=$(fetch "$desk")
    tar -xzf "$f" -C "$tmp"
    d=$(echo "$tmp"/rigel-desktop-*-"$target")
    install -m 0755 "$d/rigel-desktop" "$bin_dir/rigel-desktop"
    mkdir -p "$share/applications" "$share/icons/hicolor/256x256/apps"
    install -m 0644 "$d/dev.rigel.Rigel.png" "$share/icons/hicolor/256x256/apps/dev.rigel.Rigel.png"
    sed "s|^Exec=.*|Exec=$bin_dir/rigel-desktop %U|" "$d/dev.rigel.Rigel.desktop" \
      > "$share/applications/dev.rigel.Rigel.desktop"
    say "Installed rigel-desktop to $bin_dir and added a menu entry"
  fi
fi

case ":$PATH:" in
  *":$bin_dir:"*) ;;
  *) say "Add $bin_dir to your PATH, e.g.: echo 'export PATH=\"$bin_dir:\$PATH\"' >> ~/.zshrc" ;;
esac
say "Done. Run \`rigel --help\`$( [ "$cli_only" = 0 ] && echo ', or open Rigel from your applications')."
