#!/usr/bin/env bash
# Run desktop QA cases (docs/qa/README.md): each case launches its own app window with
# throwaway settings, cache and data directories, drives it, checks the result and saves
# window-only screenshots to docs/qa/screens/<case>/.
#
#   scripts/qa/run.sh A1.1 D2.3     # these cases
#   scripts/qa/run.sh D             # every case of suite D
#   scripts/qa/run.sh all           # every case
#   scripts/qa/run.sh list          # list the cases
#
# Env: NOBUILD=1 (use the existing binary), RELEASE=1 (release build), OUT=<dir>
# (screenshots, default docs/qa/screens), KEEP=1 (keep the temp directories),
# CASE_TIMEOUT=<s> (default 240).
#
# macOS only for screenshots (CoreGraphics window number + screencapture); elsewhere the
# cases still run and check, without pictures. Never touches the user's Rigel settings,
# keychain or collections, and only ever kills the processes it started.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"
OUT="${OUT:-$ROOT/docs/qa/screens}"
PROFILE=debug
BUILD_FLAGS=()
if [[ "${RELEASE:-}" == 1 ]]; then
  PROFILE=release
  BUILD_FLAGS=(--release)
fi
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
APP="$TARGET_DIR/$PROFILE/rigel-desktop"
CLI="$TARGET_DIR/$PROFILE/rigel"

if [[ "${NOBUILD:-}" != 1 ]]; then
  cargo build -q -p rigel-desktop -p rigel-cli ${BUILD_FLAGS[@]+"${BUILD_FLAGS[@]}"}
fi

if [[ "${1:-}" == list ]]; then
  "$APP" --qa=list
  exit 0
fi

TMP="$(mktemp -d "${TMPDIR%/}/rigel-qa.XXXXXX")"
SERVER_PID=""
APP_PID=""
cleanup() {
  [[ -n "$APP_PID" ]] && kill "$APP_PID" 2>/dev/null || true
  [[ -n "$SERVER_PID" ]] && kill "$SERVER_PID" 2>/dev/null || true
  if [[ "${KEEP:-}" != 1 ]]; then rm -rf "$TMP"; else echo "kept $TMP"; fi
}
trap cleanup EXIT

# Window-number helper (compiled once per run).
WINID=""
if [[ "$(uname)" == Darwin ]] && command -v swiftc >/dev/null; then
  swiftc -O "$ROOT/scripts/qa/winid.swift" -o "$TMP/winid" 2>/dev/null && WINID="$TMP/winid"
fi

# Our own copy of the test API on a free port (never 18080: that one is the user's).
PORT="$(python3 -I -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1])')"
python3 -I "$ROOT/testenv/api-server/server.py" --port "$PORT" >"$TMP/server.log" 2>&1 &
SERVER_PID=$!
for _ in $(seq 1 100); do
  curl -fs "http://127.0.0.1:$PORT/health" >/dev/null 2>&1 && break
  sleep 0.1
done
BASE="http://127.0.0.1:$PORT"

# Which cases.
ALL="$("$APP" --qa=list | cut -f1)"
CASES=()
if [[ $# -eq 0 ]]; then set -- all; fi
for a in "$@"; do
  if [[ "$a" == all ]]; then
    while read -r c; do CASES+=("$c"); done <<<"$ALL"
  elif [[ "$a" =~ ^[A-Z]$ ]]; then
    while read -r c; do [[ "$c" == "$a"* ]] && CASES+=("$c"); done <<<"$ALL"
  else
    CASES+=("$a")
  fi
done

mkdir -p "$OUT"
SUMMARY="$TMP/summary.tsv"
: >"$SUMMARY"
pass=0
fail=0
for id in "${CASES[@]}"; do
  case_dir="$TMP/$id"
  mkdir -p "$case_dir"/{config,cache,data,tmp}
  coll="$case_dir/collection"
  cp -R "$ROOT/testenv/api-server/collection" "$coll"
  sed -i.bak "s#http://127.0.0.1:18080#$BASE#" "$coll/environments/local.toml" && rm -f "$coll/environments/local.toml.bak"
  # Trusted, as a user would after "Trust": the collection's scripts run.
  RIGEL_CONFIG_DIR="$case_dir/config" "$CLI" trust "$coll" >/dev/null 2>&1 || true
  curl -fs -X POST "$BASE/reset" >/dev/null 2>&1 || true
  # Git never reads your ~/.gitconfig (identity, credential helpers, hooks) in a QA run.
  printf '[user]\n\tname = Rigel QA\n\temail = qa@example.test\n[init]\n\tdefaultBranch = main\n' \
    >"$case_dir/gitconfig"
  phase=1
  code=0
  while :; do
    env RIGEL_CONFIG_DIR="$case_dir/config" RIGEL_CACHE_DIR="$case_dir/cache" \
      RIGEL_DATA_DIR="$case_dir/data" RIGEL_COLLECTIONS_DIR="$case_dir/collections" \
      RIGEL_THEME=light RIGEL_REPORT_DRY_RUN=1 \
      RIGEL_QA_OUT="$OUT" RIGEL_QA_COLLECTION="$coll" RIGEL_QA_BASE_URL="$BASE" \
      RIGEL_QA_TMP="$case_dir/tmp" RIGEL_QA_PHASE="$phase" RIGEL_QA_WINID="$WINID" \
      GIT_CONFIG_GLOBAL="$case_dir/gitconfig" GIT_CONFIG_NOSYSTEM=1 GIT_TERMINAL_PROMPT=0 \
      RIGEL_QA_DATA="$ROOT/docs/qa/data" \
      "$APP" --qa="$id" >>"$case_dir/app.log" 2>&1 &
    APP_PID=$!
    waited=0
    while kill -0 "$APP_PID" 2>/dev/null; do
      sleep 1
      waited=$((waited + 1))
      if ((waited > ${CASE_TIMEOUT:-240})); then
        echo "fail: case timed out after ${waited}s" >>"$OUT/$id/result.txt"
        kill "$APP_PID" 2>/dev/null || true
        break
      fi
    done
    set +e
    wait "$APP_PID"
    code=$?
    set -e
    APP_PID=""
    if [[ $code == 75 && $phase -lt 5 ]]; then
      phase=$((phase + 1))
      continue
    fi
    break
  done
  if [[ $code == 0 ]]; then
    verdict=PASS
    pass=$((pass + 1))
  else
    verdict=FAIL
    fail=$((fail + 1))
  fi
  printf '%s\t%s\n' "$id" "$verdict" | tee -a "$SUMMARY"
  if [[ $verdict == FAIL ]]; then
    # A restarted case writes one result file per launch; one with no failures is fine.
    for f in "$OUT/$id"/result*.txt; do
      [[ -f "$f" ]] && { grep '^fail' "$f" | sed 's/^/    /' || true; }
    done
    { tail -5 "$case_dir/app.log" | sed 's/^/    log: /'; } || true
  fi
done
cp "$SUMMARY" "$OUT/last-run.tsv"
echo "passed $pass, failed $fail (screens in $OUT)"
[[ $fail == 0 ]]
