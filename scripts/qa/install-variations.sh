#!/usr/bin/env bash
# QA suite P1: install.sh variations against a fake local release (no network, temp HOME).
# Usage: scripts/qa/install-variations.sh <rigel binary>   (after scripts/ci/test-install.sh)
set -uo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd) cli=$1
version=0.0.0-qa
arch=$(uname -m); case "$arch" in arm64|aarch64) arch=aarch64 ;; *) arch=x86_64 ;; esac
case "$(uname -s)" in Darwin) target=$arch-apple-darwin ;; *) target=$arch-unknown-linux-gnu ;; esac
work=$(mktemp -d)
rel="$work/release"
"$root/scripts/ci/fake-release.sh" "$version" "$target" "$cli" "$rel" >/dev/null
port=$(python3 -I -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1])')
python3 -I -m http.server "$port" --bind 127.0.0.1 --directory "$rel" >/dev/null 2>&1 &
server=$!
trap 'kill $server 2>/dev/null; rm -rf "$work"' EXIT
for _ in $(seq 1 40); do curl -fsS "http://127.0.0.1:$port/SHA256SUMS" >/dev/null 2>&1 && break; sleep 0.25; done
export HOME="$work/home" XDG_DATA_HOME="$work/home/.local/share" RIGEL_RUST_DIR="$work/rust"
mkdir -p "$HOME"
export RIGEL_RELEASE_BASE_URL="http://127.0.0.1:$port"
export RIGEL_BIN_DIR="$work/bin dir with spaces" RIGEL_APP_DIR="$work/Apps"
ok=0; bad=0
check() { if eval "$2"; then echo "PASS $1"; ok=$((ok+1)); else echo "FAIL $1"; bad=$((bad+1)); fi; }

sh "$root/scripts/install.sh" --bogus >/dev/null 2>&1; code=$?
check "P1.4 unknown option exits 2" '[ $code = 2 ]'
sh "$root/scripts/install.sh" --channel nightly >/dev/null 2>&1; code=$?
check "P1.4 bad channel exits 2" '[ $code = 2 ]'
out=$(sh "$root/scripts/install.sh" --check 2>&1); code=$?
check "P1.5 --check reports prerequisites" '[ $code = 0 ] && echo "$out" | grep -q "Prerequisites OK"'
out=$(sh "$root/scripts/install.sh" --help 2>&1); code=$?
check "P1.5 --help prints usage" '[ $code = 0 ] && echo "$out" | grep -q -- "--cli-only"'
RIGEL_VERSION= sh "$root/scripts/install.sh" >"$work/err" 2>&1; code=$?
check "P1.3 a base URL without a version is refused" '[ $code != 0 ] && grep -q "needs RIGEL_VERSION" "$work/err"'

sh "$root/scripts/install.sh" --cli-only --version "v$version" >"$work/out" 2>&1; code=$?
check "P1.2 --cli-only with a v-prefixed version installs" '[ $code = 0 ]'
check "P1.2 rigel lands in RIGEL_BIN_DIR (path with spaces)" '[ -x "$RIGEL_BIN_DIR/rigel" ]'
check "P1.2 --cli-only installs no app" '[ ! -e "$RIGEL_APP_DIR/Rigel.app" ] && [ ! -e "$RIGEL_BIN_DIR/rigel-desktop" ]'
check "P1.2 the installed rigel runs" '"$RIGEL_BIN_DIR/rigel" --version | grep -q rigel'
check "P1.2 PATH note names the bin dir" 'grep -q "is not on your PATH" "$work/out"'

sh "$root/scripts/install.sh" --version "$version" >/dev/null 2>&1; code=$?
check "P1.1 full install into RIGEL_APP_DIR" '[ $code = 0 ]'
if [ "$(uname -s)" = Darwin ]; then
  check "P1.1 Rigel.app installed and signed" '[ -x "$RIGEL_APP_DIR/Rigel.app/Contents/MacOS/rigel-desktop" ] && codesign --verify "$RIGEL_APP_DIR/Rigel.app"'
  check "P1.1 no quarantine flag" '! xattr "$RIGEL_APP_DIR/Rigel.app" | grep -q com.apple.quarantine'
  check "P1.1 Info.plist has the numeric version" 'grep -q "${version%%-*}" "$RIGEL_APP_DIR/Rigel.app/Contents/Info.plist"'
fi
sh "$root/scripts/install.sh" --version "$version" >/dev/null 2>&1; code=$?
check "P1.1 installing again over an install works" '[ $code = 0 ] && [ -x "$RIGEL_BIN_DIR/rigel" ]'

# A missing SHA256SUMS refuses.
mv "$rel/SHA256SUMS" "$rel/SUMS.bak"
rm -f "$RIGEL_BIN_DIR/rigel"
sh "$root/scripts/install.sh" --cli-only --version "$version" >"$work/err" 2>&1; code=$?
check "P1.3 no SHA256SUMS: refused, nothing installed" '[ $code != 0 ] && [ ! -e "$RIGEL_BIN_DIR/rigel" ] && grep -q "refusing to install unverified" "$work/err"'
mv "$rel/SUMS.bak" "$rel/SHA256SUMS"
# An asset missing from SHA256SUMS refuses.
grep -v "rigel-$version-$target.tar.gz" "$rel/SHA256SUMS" > "$work/s" && cp "$rel/SHA256SUMS" "$work/s.bak" && cp "$work/s" "$rel/SHA256SUMS"
sh "$root/scripts/install.sh" --cli-only --version "$version" >"$work/err" 2>&1; code=$?
check "P1.3 an asset not listed in SHA256SUMS is refused" '[ $code != 0 ] && grep -q "not listed in SHA256SUMS" "$work/err"'
cp "$work/s.bak" "$rel/SHA256SUMS"

sh "$root/scripts/install.sh" --uninstall >/dev/null 2>&1
check "P1.6 uninstall removes the CLI and the app" '[ ! -e "$RIGEL_BIN_DIR/rigel" ] && [ ! -e "$RIGEL_APP_DIR/Rigel.app" ]'
mkdir -p "$HOME/Documents/Rigel/keep" && echo x > "$HOME/Documents/Rigel/keep/rigel.toml"
sh "$root/scripts/install.sh" --uninstall >/dev/null 2>&1
check "P1.6 uninstall leaves collections in place (twice is fine)" '[ -f "$HOME/Documents/Rigel/keep/rigel.toml" ]'
echo "passed $ok, failed $bad"
[ $bad = 0 ]
