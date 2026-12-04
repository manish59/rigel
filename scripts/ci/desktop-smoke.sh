#!/bin/sh
# CI: run `rigel-desktop --smoke-test` (macOS, Linux under Xvfb), screenshot the screen while
# it shows the response, collect logs into OUTDIR, fail on a non-zero exit or a timeout.
#
#   scripts/ci/desktop-smoke.sh target/debug/rigel-desktop smoke-out
set -u
exe=$1 out=${2:-smoke-out}
mkdir -p "$out"
out=$(cd "$out" && pwd)
result="$out/smoke-result.json"
rm -f "$result"

"$exe" --smoke-test "--smoke-out=$result" --smoke-hold-ms=5000 >"$out/stdout.txt" 2>"$out/stderr.txt" &
pid=$!
i=0
while [ ! -f "$result" ] && kill -0 "$pid" 2>/dev/null && [ "$i" -lt 360 ]; do
  sleep 0.25; i=$((i + 1))
done
sleep 1.5
case "$(uname -s)" in
  Darwin) screencapture -x "$out/smoke-macos.png" || echo "screenshot failed" ;;
  *) if command -v import >/dev/null 2>&1; then import -window root "$out/smoke-linux.png" || echo "screenshot failed"; fi ;;
esac
wait "$pid"
code=$?
d="${TMPDIR:-/tmp}"; d="${d%/}/rigel-demo-diag-$pid"
[ -d "$d" ] && cp -R "$d" "$out/"
echo "--- stdout"; cat "$out/stdout.txt"
echo "--- stderr"; cat "$out/stderr.txt"
[ "$code" = 0 ] || { echo "rigel-desktop --smoke-test exited with $code" >&2; exit 1; }
grep -q '"smoke":"ok"' "$result" || { echo "smoke test failed: $(cat "$result")" >&2; exit 1; }
echo "smoke OK: $(cat "$result")"
