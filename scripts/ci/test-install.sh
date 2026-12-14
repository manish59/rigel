#!/usr/bin/env bash
# CI: exercise scripts/install.sh against a fake local release (no network to github.com):
# install, `rigel --version`, a tampered download must fail, uninstall leaves nothing.
#
#   scripts/ci/test-install.sh <rigel binary>
set -euo pipefail
cli=$1
root=$(cd "$(dirname "$0")/../.." && pwd)
version=0.0.0-ci
arch=$(uname -m); case "$arch" in arm64|aarch64) arch=aarch64 ;; *) arch=x86_64 ;; esac
case "$(uname -s)" in Darwin) target=$arch-apple-darwin ;; *) target=$arch-unknown-linux-gnu ;; esac

work=$(mktemp -d)
rel="$work/release"
"$root/scripts/ci/fake-release.sh" "$version" "$target" "$cli" "$rel"
port=8765
python3 -m http.server "$port" --bind 127.0.0.1 --directory "$rel" >/dev/null 2>&1 &
server=$!
trap 'kill $server 2>/dev/null || true; rm -rf "$work"' EXIT
for _ in $(seq 1 40); do curl -fsS "http://127.0.0.1:$port/SHA256SUMS" >/dev/null 2>&1 && break; sleep 0.25; done

export HOME="$work/home" XDG_DATA_HOME="$work/home/.local/share"
mkdir -p "$HOME"
export RIGEL_RELEASE_BASE_URL="http://127.0.0.1:$port" RIGEL_VERSION=$version

echo "== a download cut off part-way installs nothing (RIGEL-AUDIT-068)"
size=$(wc -c < "$root/scripts/install.sh")
for pct in 10 25 50 75 90 99; do
  head -c $((size * pct / 100)) "$root/scripts/install.sh" | sh >/dev/null 2>&1 || true
  if [ -n "$(ls -A "$HOME")" ]; then
    echo "a script cut at $pct% changed \$HOME:" >&2; ls -AR "$HOME" >&2; exit 1
  fi
done

echo "== install (piped, as the one-liner does)"
sh < "$root/scripts/install.sh"
"$HOME/.local/bin/rigel" --version
if [ "$(uname -s)" = Darwin ]; then
  test -x "$HOME/Applications/Rigel.app/Contents/MacOS/rigel-desktop"
  codesign --verify "$HOME/Applications/Rigel.app"
  # curl downloads carry no quarantine flag: Gatekeeper never asks.
  if xattr "$HOME/Applications/Rigel.app" | grep -q com.apple.quarantine; then
    echo "Rigel.app is quarantined" >&2; exit 1
  fi
else
  test -x "$HOME/.local/bin/rigel-desktop"
  test -f "$XDG_DATA_HOME/applications/dev.rigel.Rigel.desktop"
  grep -q "^Exec=$HOME/.local/bin/rigel-desktop" "$XDG_DATA_HOME/applications/dev.rigel.Rigel.desktop"
fi

echo "== a tampered download is refused"
cp "$rel/SHA256SUMS" "$work/sums.bak"
sed "s/^[0-9a-f]\{8\}/00000000/" "$work/sums.bak" > "$rel/SHA256SUMS"
rm -f "$HOME/.local/bin/rigel"
if sh "$root/scripts/install.sh" --cli-only; then
  echo "install succeeded with a bad checksum" >&2; exit 1
fi
test ! -e "$HOME/.local/bin/rigel"
cp "$work/sums.bak" "$rel/SHA256SUMS"

echo "== no such release"
if RIGEL_VERSION=9.9.9 sh "$root/scripts/install.sh" 2>"$work/err"; then
  echo "install of a missing release succeeded" >&2; exit 1
fi
grep -q "from-source" "$work/err"

echo "== uninstall"
sh "$root/scripts/install.sh" --uninstall
test ! -e "$HOME/.local/bin/rigel"
test ! -e "$HOME/.local/bin/rigel-desktop"
test ! -e "$HOME/Applications/Rigel.app"
test ! -e "$XDG_DATA_HOME/applications/dev.rigel.Rigel.desktop"
echo "install.sh OK"
