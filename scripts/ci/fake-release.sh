#!/usr/bin/env bash
# CI: build a fake GitHub release directory for the install scripts, with the same file names
# and SHA256SUMS as .github/workflows/release.yml, from a real `rigel` binary.
# The desktop "app" is the CLI binary again (the installer only copies it).
#
#   scripts/ci/fake-release.sh <version> <target-triple> <rigel binary> <outdir>
set -euo pipefail
version=$1 target=$2 cli=$3 out=$4
root=$(cd "$(dirname "$0")/../.." && pwd)
mkdir -p "$out"
out=$(cd "$out" && pwd)
pk="$root/packaging/scripts"

"$pk/build-tarball.sh" rigel "$version" "$target" "$cli" "$out" >/dev/null
case "$target" in
  *apple-darwin)
    tmp=$(mktemp -d)
    app=$("$pk/build-macos-app.sh" "$version" "$cli" "$tmp")
    "$pk/build-dmg.sh" "$app" "$out/rigel-desktop-$version-$target.dmg" >/dev/null
    ;;
  *windows*)
    tmp=$(mktemp -d)
    cp "$cli" "$tmp/rigel-desktop.exe"
    "$pk/build-tarball.sh" rigel-desktop "$version" "$target" "$tmp/rigel-desktop.exe" "$out" >/dev/null
    ;;
  *)
    tmp=$(mktemp -d)
    cp "$cli" "$tmp/rigel-desktop"
    "$pk/build-tarball.sh" rigel-desktop "$version" "$target" "$tmp/rigel-desktop" "$out" >/dev/null
    ;;
esac
# Same "<hash>  <name>" lines as release.yml (Git Bash's sha256sum would add a `*`).
if command -v sha256sum >/dev/null 2>&1; then sha() { sha256sum "$1" | cut -d' ' -f1; }
else sha() { shasum -a 256 "$1" | cut -d' ' -f1; }; fi
(cd "$out" && for f in rigel*; do printf '%s  %s\n' "$(sha "$f")" "$f"; done > SHA256SUMS)
cat "$out/SHA256SUMS"
