#!/usr/bin/env bash
# Load-generator benchmark: `rigel load` (release) against a fast local Rust
# server, workers=1 versus workers=N, for three request shapes:
#   trivial   GET
#   script    GET with a pre-request JavaScript
#   post      POST JSON body with {{variables}}
#
# No network leaves the machine. Prints a table; with OUT=file also writes it.
#
#   scripts/bench-load.sh                       # workers "1 <cores>", 10s each
#   WORKERS="1 2 4 8" DURATION=5s VUS=64 scripts/bench-load.sh
#   BIN=/path/to/other/rigel scripts/bench-load.sh   # compare a baseline binary
#
# Env: BIN, DURATION (10s), VUS (64), WORKERS, SHAPES, SERVER_THREADS (2),
#      NOBUILD=1 to skip cargo, EXTRA (extra `rigel load` flags).
set -euo pipefail
cd "$(dirname "$0")/.."

CORES=$(getconf _NPROCESSORS_ONLN 2>/dev/null || sysctl -n hw.ncpu)
DURATION=${DURATION:-10s}
VUS=${VUS:-64}
WORKERS=${WORKERS:-"1 $CORES"}
SHAPES=${SHAPES:-"trivial script post"}
SERVER_THREADS=${SERVER_THREADS:-2}
TARGET=${CARGO_TARGET_DIR:-target}
BIN=${BIN:-$TARGET/release/rigel}
SERVER=$TARGET/release/examples/bench_server

if [ -z "${NOBUILD:-}" ]; then
  cargo build --release -p rigel-cli --no-default-features --example bench_server --bin rigel
fi

WORK=$(mktemp -d)
cleanup() { [ -n "${SERVER_PID:-}" ] && kill "$SERVER_PID" 2>/dev/null || true; rm -rf "$WORK"; }
trap cleanup EXIT

TOKIO_WORKER_THREADS=$SERVER_THREADS "$SERVER" >"$WORK/server.out" &
SERVER_PID=$!
for _ in $(seq 50); do grep -q listening "$WORK/server.out" && break; sleep 0.1; done
ADDR=$(awk '/listening/ {print $2}' "$WORK/server.out")
[ -n "$ADDR" ] || { echo "bench server did not start" >&2; exit 1; }

# One collection holds all three shapes (run one at a time with --request).
C=$WORK/coll
mkdir -p "$C"
cat >"$C/rigel.toml" <<EOF
name = "bench"

[[variables]]
key = "base_url"
value = "http://$ADDR"

[[variables]]
key = "user"
value = "alice"

[[variables]]
key = "token"
value = "tok-0123456789abcdef"
EOF
cat >"$C/trivial.req.toml" <<'EOF'
name = "trivial"
method = "GET"
url = "{{base_url}}/ping"
EOF
cat >"$C/script.req.toml" <<'EOF'
name = "script"
method = "GET"
url = "{{base_url}}/ping?n={{n}}"

[scripts.pre_request]
code = '''
const n = Math.floor(Math.random() * 1000);
pm.variables.set("n", String(n));
pm.variables.set("sig", "s" + (n * 31 % 97));
'''
EOF
cat >"$C/post.req.toml" <<'EOF'
name = "post"
method = "POST"
url = "{{base_url}}/orders"

[[headers]]
key = "Authorization"
value = "Bearer {{token}}"

[body]
type = "json"
text = '{"user": "{{user}}", "token": "{{token}}", "items": [{"sku": "a-{{user}}", "qty": 2}, {"sku": "b-{{user}}", "qty": 1}], "note": "{{user}} bench"}'
EOF

export BENCH_BIN=$BIN BENCH_COLL=$C BENCH_DUR=$DURATION BENCH_VUS=$VUS
export BENCH_WORKERS=$WORKERS BENCH_SHAPES=$SHAPES BENCH_EXTRA=${EXTRA:-}
export BENCH_CORES=$CORES BENCH_OUT=${OUT:-}
python3 -I - <<'PY'
import json, os, resource, subprocess, sys, time

binp, coll = os.environ["BENCH_BIN"], os.environ["BENCH_COLL"]
dur, vus = os.environ["BENCH_DUR"], os.environ["BENCH_VUS"]
workers = os.environ["BENCH_WORKERS"].split()
shapes = os.environ["BENCH_SHAPES"].split()
extra = os.environ["BENCH_EXTRA"].split()
help_text = subprocess.run([binp, "load", "--help"], capture_output=True, text=True).stdout
has_workers = "--workers" in help_text
rows = []
for shape in shapes:
    for w in workers:
        out = os.path.join(coll, f"report-{shape}-{w}.json")
        cmd = [binp, "load", coll, "--request", shape, "--vus", vus,
               "--duration", dur, "--trust", "--yes", "--seed", "1", "--out", out, *extra]
        if has_workers:
            cmd += ["--workers", w]
        elif w != workers[0]:
            continue  # a baseline binary has one thread: run it once
        before = resource.getrusage(resource.RUSAGE_CHILDREN)
        t0 = time.time()
        r = subprocess.run(cmd, capture_output=True, text=True)
        wall = time.time() - t0
        after = resource.getrusage(resource.RUSAGE_CHILDREN)
        if r.returncode != 0 and not os.path.exists(out):
            sys.exit(r.stderr)
        rep = json.load(open(out))["stats"]
        cpu = (after.ru_utime - before.ru_utime) + (after.ru_stime - before.ru_stime)
        rows.append((shape, w if has_workers else "1 (old)", rep["requests"] / (rep["elapsed_ms"] / 1000),
                     rep["latency"]["p50_ms"], rep["latency"]["p99_ms"], cpu / wall, rep["failed"]))

lines = [f"{'shape':8} {'workers':8} {'req/s':>10} {'p50 ms':>8} {'p99 ms':>8} {'cores':>6} {'speedup':>8} {'failed':>6}"]
base = {}
for shape, w, rps, p50, p99, cores, failed in rows:
    base.setdefault(shape, rps)
    lines.append(f"{shape:8} {w:8} {rps:10.0f} {p50:8.2f} {p99:8.2f} {cores:6.2f} {rps / base[shape]:7.2f}x {failed:6d}")
text = "\n".join(lines)
print(text)
if os.environ.get("BENCH_OUT"):
    open(os.environ["BENCH_OUT"], "w").write(text + "\n")
PY
