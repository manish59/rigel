#!/usr/bin/env bash
# Scale benchmark and regression guard: thousands of requests, huge responses,
# long runs. Compares every metric with docs/perf/budgets.toml and exits 1 when
# one is more than 20 % over its budget (TOLERANCE=0.2).
#
#   scripts/bench-scale.sh                      # CLI + desktop, everything
#   PARTS=cli scripts/bench-scale.sh            # CLI only (works on Linux / in Docker)
#   NOBUILD=1 FIXTURES=/tmp/scale scripts/bench-scale.sh
#
# Fixtures come from scripts/gen-scale-fixtures.sh (generated on first use under
# $FIXTURES, default target/scale-fixtures; never committed). No network leaves
# the machine: requests go to crates/rigel-cli/examples/bench_server.rs.
#
# Env: PARTS ("cli desktop"), FIXTURES, NOBUILD, BIN, DESKTOP_BIN, OUT (results
#      JSON, default target/bench-scale.json), TOLERANCE (0.2), SKIP (space-
#      separated metric names not to check), QUICK=1 (10k scenarios only),
#      SCENARIOS (desktop runs to do, e.g. "d50k_cold d50k_warm"; default all).
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD

PARTS=${PARTS:-"cli desktop"}
TARGET=${CARGO_TARGET_DIR:-target}
FIXTURES=${FIXTURES:-$TARGET/scale-fixtures}
BIN=${BIN:-$TARGET/release/rigel}
DESKTOP_BIN=${DESKTOP_BIN:-$TARGET/release/rigel-desktop}
SERVER=$TARGET/release/examples/bench_server
OUT=${OUT:-$TARGET/bench-scale.json}
TOLERANCE=${TOLERANCE:-0.2}

if [ -z "${NOBUILD:-}" ]; then
  cargo build --release -p rigel-cli --bin rigel --example bench_server
  case " $PARTS " in *" desktop "*) cargo build --release -p rigel-desktop ;; esac
fi

QUICK=${QUICK:-}
if [ -n "$QUICK" ]; then GEN="coll10k data responses"; else GEN="coll10k coll50k monorepo data responses"; fi
OUT="$FIXTURES" ONLY="$GEN" scripts/gen-scale-fixtures.sh >&2
FIXTURES=$(cd "$FIXTURES" && pwd)

WORK=$(mktemp -d)
cleanup() {
  [ -n "${SERVER_PID:-}" ] && kill "$SERVER_PID" 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT
RESULTS=$WORK/results.ndjson
: >"$RESULTS"

# Sandbox every per-user directory (settings, caches, trust, keychain-free).
export RIGEL_CONFIG_DIR=$WORK/config RIGEL_CACHE_DIR=$WORK/cache RIGEL_DATA_DIR=$WORK/data
mkdir -p "$RIGEL_CONFIG_DIR" "$RIGEL_CACHE_DIR" "$RIGEL_DATA_DIR"

BENCH_FILES_DIR=$FIXTURES/responses "$SERVER" >"$WORK/server.out" &
SERVER_PID=$!
for _ in $(seq 50); do grep -q listening "$WORK/server.out" && break; sleep 0.1; done
ADDR=$(awk '/listening/ {print $2}' "$WORK/server.out")
[ -n "$ADDR" ] || { echo "bench server did not start" >&2; exit 1; }

record() { # name value
  printf '{"metric":"%s","value":%s}\n' "$1" "$2" >>"$RESULTS"
  printf '  %-40s %s\n' "$1" "$2" >&2
}

# measure NAME -- cmd...: wall time (ms) and peak RSS (MB) of a command.
# Records NAME_ms and NAME_rss_mb. The command's own exit status is ignored
# (some scenarios end on purpose with an error after the part being timed).
measure() {
  local name=$1; shift; shift
  local line
  line=$(python3 -I - "$@" <<'PY'
import resource, subprocess, sys, time
t = time.monotonic()
p = subprocess.run(sys.argv[1:], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
ms = (time.monotonic() - t) * 1000
rss = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
rss = rss / 1048576 if sys.platform == "darwin" else rss / 1024
sys.stderr.write(p.stderr.decode(errors="replace")[-400:] if p.returncode not in (0, 1) else "")
print(f"{ms:.1f} {rss:.1f} {p.returncode}")
PY
)
  set -- $line
  record "${name}_ms" "$1"
  record "${name}_rss_mb" "$2"
  # SIGKILL (-9) is how the kernel's OOM killer ends a process in a cgroup.
  if [ "$3" = "-9" ]; then
    echo "  $name was killed (out of memory?)" >&2
    KILLED=$((KILLED + 1))
  fi
}
KILLED=0

cli() {
  echo "== CLI ($BIN)" >&2
  local c10=$FIXTURES/coll10k c50=$FIXTURES/coll50k
  # Load only: --folder that does not exist fails right after loading.
  measure cli_load_10k -- "$BIN" run "$c10" --folder zz-none-zz
  [ -n "$QUICK" ] || measure cli_load_50k -- "$BIN" run "$c50" --folder zz-none-zz

  # 10k requests against the local server; results stream to the reporter.
  local run_args=(--trust -e big --env-var "base=http://$ADDR" --timeout-script 5000)
  rm -rf "$c10/.rigel"
  measure cli_run_10k -- "$BIN" run "$c10" "${run_args[@]}" --report-json "$WORK/r.json"
  # Stored responses on: 10k responses of 8 KiB (80 MiB > the 50 MiB run cap).
  measure cli_run_10k_stored -- "$BIN" run "$c10" --trust -e big \
    --env-var "base=http://$ADDR/kb/8" --save-results --save-responses all
  rm -rf "$c10/.rigel"

  # 100,000 data rows through a one-request collection.
  local one=$WORK/one
  mkdir -p "$one"
  printf 'name = "one"\n' >"$one/rigel.toml"
  printf 'name = "row"\nmethod = "GET"\nurl = "http://%s/row/{{id}}?u={{user}}"\n' "$ADDR" >"$one/row.req.toml"
  measure cli_run_data100k -- "$BIN" run "$one" --trust -d "$FIXTURES/data100k.csv"

  if [ -z "$QUICK" ]; then
    # Discovery: run all 1,000 collections of the monorepo (load + run 50k requests).
    local dirs=()
    while IFS= read -r d; do dirs+=("$d"); done < <(find "$FIXTURES/monorepo/services" -name rigel.toml -exec dirname {} \; | sort)
    measure cli_run_1000_collections -- "$BIN" run "${dirs[@]}" --trust --parallel 4 \
      --env-var "base=http://$ADDR"
    # `rigel clone` lists every collection of a cloned repo.
    if command -v git >/dev/null; then
      local repo=$FIXTURES/monorepo
      if [ ! -d "$repo/.git" ]; then
        git -C "$repo" init -q && git -C "$repo" add -A &&
          git -C "$repo" -c user.name=bench -c user.email=bench@localhost commit -qm fixtures
      fi
      rm -rf "$WORK/clone"
      measure cli_clone_discover_1000 -- "$BIN" clone "file://$repo" "$WORK/clone"
      rm -rf "$WORK/clone"
    fi
  fi
}

# gpui draws no frames while the display sleeps, which a long run would read as
# a hang: keep the display awake for each desktop process on macOS.
AWAKE=""
if [ "$(uname)" = Darwin ] && command -v caffeinate >/dev/null; then AWAKE="caffeinate -d -i"; fi

# desktop_run NAME DIR [extra env...]: one --bench-scale run, metrics prefixed NAME_.
desktop_run() {
  local name=$1 dir=$2; shift 2
  local json
  case " ${SCENARIOS:-$name} " in *" $name "*) ;; *) return 0 ;; esac
  mkdir -p "$WORK/stalls-$name"
  json=$(env "$@" RIGEL_BENCH_STALL_DIR="$WORK/stalls-$name" $AWAKE "$DESKTOP_BIN" --bench-scale "$dir" 2>"$WORK/desktop-$name.err" | tail -1)
  if [ -z "$json" ] || ! printf '%s' "$json" | python3 -I -c 'import json,sys; json.load(sys.stdin)' 2>/dev/null; then
    echo "desktop $name: no result" >&2
    tail -20 "$WORK/desktop-$name.err" >&2
    return 1
  fi
  printf '%s' "$json" | python3 -I -c '
import json, sys
name = sys.argv[1]
with open(sys.argv[2], "a") as out:
    for k, v in json.load(sys.stdin).items():
        metric = f"{name}_{k}"
        out.write(json.dumps({"metric": metric, "value": v}) + "\n")
        print(f"  {metric:<40} {v}", file=sys.stderr)
' "$name" "$RESULTS"
  # Stall samples (stall-N.txt) and the idle sample (idle.txt), per scenario.
  if ls "$WORK/stalls-$name"/*.txt >/dev/null 2>&1; then
    mkdir -p "$TARGET/bench-stalls"
    for f in "$WORK/stalls-$name"/*.txt; do cp "$f" "$TARGET/bench-stalls/$name-$(basename "$f")"; done
    echo "  samples copied to $TARGET/bench-stalls/$name-*.txt" >&2
  fi
}

desktop() {
  echo "== desktop ($DESKTOP_BIN)" >&2
  # A locked screen draws no frames either: every scenario would time out.
  if [ "$(uname)" = Darwin ] && ioreg -n Root -d1 -a 2>/dev/null |
    grep -A1 CGSSessionScreenIsLocked | grep -q '<true/>'; then
    echo "desktop: the screen is locked (no frames are drawn); unlock it and rerun" >&2
    record desktop_screen_locked 1
    return 0
  fi
  local rs="resp-1mb.json,resp-50mb.json,resp-50mb-oneline.json,resp-200mb.json"
  # Cold: empty index cache. Warm: the second open of the same collection.
  rm -rf "$RIGEL_CACHE_DIR"/*
  desktop_run d10k_cold "$FIXTURES/coll10k"
  desktop_run d10k_warm "$FIXTURES/coll10k" RIGEL_BENCH_FILES_URL="http://$ADDR/files" RIGEL_BENCH_RESPONSES="$rs"
  if [ -z "$QUICK" ]; then
    desktop_run d50k_cold "$FIXTURES/coll50k"
    desktop_run d50k_warm "$FIXTURES/coll50k"
  fi
  # Demo collection idle footprint: the --bench run without the 200 tabs.
  local demo
  demo=$($AWAKE "$DESKTOP_BIN" --bench 2>/dev/null | tail -1)
  printf '%s' "$demo" | python3 -I -c '
import json, sys
d = json.load(sys.stdin)
for k in ("startup_ms", "idle_cpu_pct", "rss_mb_200_tabs", "load_50mb_ms", "frame_p99_ms"):
    if k in d: print(json.dumps({"metric": f"demo_{k}", "value": d[k]}))
' >>"$RESULTS" || true
}

for part in $PARTS; do "$part"; done
record killed_processes "$KILLED"

python3 -I - "$RESULTS" "$ROOT/docs/perf/budgets.toml" "$OUT" "$TOLERANCE" "${SKIP:-}" <<'PY'
import json, sys, tomllib, platform, os
results, budgets_path, out, tol, skip = sys.argv[1], sys.argv[2], sys.argv[3], float(sys.argv[4]), sys.argv[5].split()
vals = {}
for line in open(results):
    d = json.loads(line); vals[d["metric"]] = d["value"]
with open(budgets_path, "rb") as f:
    budgets = tomllib.load(f)["budget"]
# Derived: memory a response adds on top of the open collection.
for k in list(vals):
    if k.endswith("_peak_footprint_mb"):
        base = vals.get(k.split("_resp_")[0] + "_tabs_footprint_mb")
        if base is not None:
            vals[k.replace("_peak_footprint_mb", "_delta_mb")] = round(vals[k] - base, 1)
over = []
print(f"\n{'metric':<44}{'value':>10}{'budget':>10}  status")
for name, b in budgets.items():
    if name not in vals or name in skip:
        continue
    v = vals[name]
    limit = b * (1 + tol)
    status = "ok" if v <= b else ("over (within tolerance)" if v <= limit else "OVER")
    if v > limit:
        over.append(name)
    print(f"{name:<44}{v:>10}{b:>10}  {status}")
json.dump({"machine": f"{platform.system()} {platform.machine()}", "cpus": os.cpu_count(),
           "metrics": vals, "over": over}, open(out, "w"), indent=1)
print(f"\nwrote {out}")
if over:
    print(f"over budget by more than {int(tol * 100)} %: {', '.join(over)}")
    sys.exit(1)
PY
