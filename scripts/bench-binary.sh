#!/usr/bin/env bash
# Binary size and CLI startup benchmark / budget guard (macOS & Linux).
#
# Measures:
#   - CLI binary size (`rigel`) in bytes and MiB (and desktop binary if present)
#   - Median warm CLI startup latency (`rigel --version` over N runs) and peak RSS
#   - Median `rigel validate` latency and peak RSS on an example project
#
# Compares measured metrics against `[binary]` in `docs/perf/budgets.toml`,
# prints a Markdown table, and exits non-zero only when `--check` is passed and
# one or more budgets are exceeded.
#
# Usage:
#   scripts/bench-binary.sh                              # build --profile local & measure
#   scripts/bench-binary.sh --no-build --check           # measure existing binary & enforce budgets
#   scripts/bench-binary.sh --profile release --desktop --check
#   scripts/bench-binary.sh --bin target/local/rigel --runs 20 --json target/bench-binary.json
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD

PROFILE=${PROFILE:-local}
NO_BUILD=${NOBUILD:-0}
BUILD_DESKTOP=0
CHECK=0
RUNS=${RUNS:-10}
BIN=""
DESKTOP_BIN=""
VALIDATE_PATH="examples/cross-service-e2e/project"
SKIP_VALIDATE=0
BUDGETS="$ROOT/docs/perf/budgets.toml"
JSON_OUT=""

usage() {
  cat <<'EOF'
Usage: scripts/bench-binary.sh [OPTIONS]

Options:
  --profile <NAME>       Cargo profile to build/measure (default: local)
  --no-build             Skip cargo build and use existing binaries
  --desktop              Also build rigel-desktop when building
  --bin <PATH>           Path to rigel CLI binary (default: target/<profile>/rigel)
  --desktop-bin <PATH>   Path to rigel-desktop binary (default: target/<profile>/rigel-desktop)
  --runs <N>             Number of warm runs for median timing/RSS (default: 10)
  --validate-path <PATH> Project path for `rigel validate` timing
                         (default: examples/cross-service-e2e/project)
  --no-validate          Skip the `rigel validate` benchmark
  --budgets <PATH>       Path to budgets.toml (default: docs/perf/budgets.toml)
  --check                Exit non-zero if any measured metric exceeds its budget
  --json <PATH>          Write raw results to a JSON file
  -h, --help             Show this help message
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --profile)
      PROFILE=${2:?--profile requires a value}; shift 2 ;;
    --no-build)
      NO_BUILD=1; shift ;;
    --desktop)
      BUILD_DESKTOP=1; shift ;;
    --bin)
      BIN=${2:?--bin requires a value}; shift 2 ;;
    --desktop-bin)
      DESKTOP_BIN=${2:?--desktop-bin requires a value}; shift 2 ;;
    --runs)
      RUNS=${2:?--runs requires a value}; shift 2 ;;
    --validate-path)
      VALIDATE_PATH=${2:?--validate-path requires a value}; shift 2 ;;
    --no-validate)
      SKIP_VALIDATE=1; shift ;;
    --budgets)
      BUDGETS=${2:?--budgets requires a value}; shift 2 ;;
    --check)
      CHECK=1; shift ;;
    --json)
      JSON_OUT=${2:?--json requires a value}; shift 2 ;;
    -h|--help)
      usage; exit 0 ;;
    *)
      echo "error: unknown argument: $1" >&2
      usage >&2
      exit 2 ;;
  esac
done

case "$RUNS" in
  ''|*[!0-9]*|0)
    echo "error: --runs must be a positive integer (got: $RUNS)" >&2
    exit 2 ;;
esac

TARGET=${CARGO_TARGET_DIR:-target}
if [ "$PROFILE" = "dev" ]; then
  PROFILE_DIR="debug"
else
  PROFILE_DIR="$PROFILE"
fi

[ -n "$BIN" ] || BIN="$TARGET/$PROFILE_DIR/rigel"
[ -n "$DESKTOP_BIN" ] || DESKTOP_BIN="$TARGET/$PROFILE_DIR/rigel-desktop"

if [ "$NO_BUILD" -eq 0 ]; then
  echo "Building rigel-cli (--profile $PROFILE)..." >&2
  cargo build --profile "$PROFILE" -p rigel-cli --bin rigel >&2
  if [ "$BUILD_DESKTOP" -eq 1 ]; then
    echo "Building rigel-desktop (--profile $PROFILE)..." >&2
    cargo build --profile "$PROFILE" -p rigel-desktop >&2
  fi
fi

if [ ! -x "$BIN" ]; then
  echo "error: CLI binary not found or not executable: $BIN" >&2
  echo "hint: build it first (cargo build --profile $PROFILE -p rigel-cli --bin rigel) or omit --no-build" >&2
  exit 1
fi

if [ ! -f "$BUDGETS" ]; then
  echo "error: budgets file not found: $BUDGETS" >&2
  exit 1
fi

if [ "$SKIP_VALIDATE" -eq 1 ]; then
  VALIDATE_PATH=""
elif [ -n "$VALIDATE_PATH" ] && [ ! -e "$VALIDATE_PATH" ]; then
  echo "note: validate path not found ($VALIDATE_PATH); skipping validate timing" >&2
  VALIDATE_PATH=""
fi

python3 -I - "$BIN" "$DESKTOP_BIN" "$BUDGETS" "$RUNS" "$VALIDATE_PATH" "$CHECK" "$JSON_OUT" "$PROFILE" <<'PY'
import json
import os
import platform
import re
import statistics
import subprocess
import sys
import time

(
    cli_bin,
    desktop_bin,
    budgets_path,
    runs_s,
    validate_path,
    check_s,
    json_out,
    profile,
) = sys.argv[1:9]

runs = int(runs_s)
check = check_s == "1"
MIB = 1_048_576.0


def load_binary_budgets(path: str) -> dict[str, float]:
    try:
        import tomllib

        with open(path, "rb") as f:
            data = tomllib.load(f)
        return {k: float(v) for k, v in data.get("binary", {}).items()}
    except ImportError:
        # Fallback for Python < 3.11: parse simple `key = number` under `[binary]`.
        budgets: dict[str, float] = {}
        in_binary = False
        with open(path, "r", encoding="utf-8") as f:
            for raw in f:
                line = raw.split("#", 1)[0].strip()
                if not line:
                    continue
                if line.startswith("["):
                    in_binary = line == "[binary]"
                    continue
                if in_binary and "=" in line:
                    k, v = [p.strip() for p in line.split("=", 1)]
                    if re.fullmatch(r"[0-9]+(?:\.[0-9]+)?", v):
                        budgets[k] = float(v)
        return budgets


def run_measured(cmd: list[str]) -> tuple[float, int, int]:
    """Run cmd and return (elapsed_ms, peak_rss_bytes, exit_code)."""
    t0 = time.perf_counter()
    proc = subprocess.Popen(
        cmd,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    _, status, rusage = os.wait4(proc.pid, 0)
    elapsed_ms = (time.perf_counter() - t0) * 1000.0
    if hasattr(os, "waitstatus_to_exitcode"):
        rc = os.waitstatus_to_exitcode(status)
    else:
        rc = os.WEXITSTATUS(status) if os.WIFEXITED(status) else -os.WTERMSIG(status)
    # macOS ru_maxrss is in bytes; Linux ru_maxrss is in KiB.
    rss_bytes = rusage.ru_maxrss if sys.platform == "darwin" else rusage.ru_maxrss * 1024
    return elapsed_ms, int(rss_bytes), rc


def bench_command(cmd: list[str], n: int) -> dict[str, float | int]:
    # Warmup run (also verifies command succeeds).
    _, _, rc = run_measured(cmd)
    if rc != 0:
        # Re-run capturing stderr for diagnostics.
        diag = subprocess.run(cmd, capture_output=True, text=True)
        sys.stderr.write(f"error: command failed (exit {rc}): {' '.join(cmd)}\n")
        if diag.stderr:
            sys.stderr.write(diag.stderr[-500:] + "\n")
        sys.exit(1)

    times_ms: list[float] = []
    rss_bytes_list: list[int] = []
    for _ in range(n):
        ms, rss_b, rc = run_measured(cmd)
        if rc != 0:
            sys.stderr.write(f"error: command failed on run (exit {rc}): {' '.join(cmd)}\n")
            sys.exit(1)
        times_ms.append(ms)
        rss_bytes_list.append(rss_b)

    med_ms = statistics.median(times_ms)
    med_rss_b = int(round(statistics.median(rss_bytes_list)))
    max_rss_b = max(rss_bytes_list)
    return {
        "median_ms": round(med_ms, 2),
        "min_ms": round(min(times_ms), 2),
        "max_ms": round(max(times_ms), 2),
        "median_rss_bytes": med_rss_b,
        "median_rss_mb": round(med_rss_b / MIB, 2),
        "max_rss_bytes": max_rss_b,
        "max_rss_mb": round(max_rss_b / MIB, 2),
    }


budgets = load_binary_budgets(budgets_path)
version_out = subprocess.run([cli_bin, "--version"], capture_output=True, text=True, check=True).stdout.strip()

cli_bytes = os.path.getsize(cli_bin)
cli_mib = round(cli_bytes / MIB, 2)

startup = bench_command([cli_bin, "--version"], runs)

rows: list[tuple[str, str, float, str, float | None, str]] = []
metrics: dict[str, float | int] = {
    "cli_binary_bytes": cli_bytes,
    "cli_binary_mb": cli_mib,
    "cli_startup_ms": startup["median_ms"],
    "cli_startup_min_ms": startup["min_ms"],
    "cli_startup_max_ms": startup["max_ms"],
    "cli_startup_rss_bytes": startup["median_rss_bytes"],
    "cli_startup_rss_mb": startup["median_rss_mb"],
}

over: list[str] = []


def add_row(key: str, label: str, val: float, display: str, unit: str) -> None:
    budget = budgets.get(key)
    if budget is None:
        status = "-"
        budget_s = "-"
    else:
        budget_s = f"<= {budget:g} {unit}"
        if val <= budget:
            status = "PASS"
        else:
            status = "OVER"
            over.append(key)
    rows.append((key, label, val, display, budget, status))


add_row(
    "cli_binary_mb",
    "CLI binary size (`rigel`)",
    cli_mib,
    f"{cli_mib:.2f} MiB ({cli_bytes:,} B)",
    "MiB",
)

if desktop_bin and os.path.isfile(desktop_bin):
    desk_bytes = os.path.getsize(desktop_bin)
    desk_mib = round(desk_bytes / MIB, 2)
    metrics["desktop_binary_bytes"] = desk_bytes
    metrics["desktop_binary_mb"] = desk_mib
    add_row(
        "desktop_binary_mb",
        "Desktop binary size (`rigel-desktop`)",
        desk_mib,
        f"{desk_mib:.2f} MiB ({desk_bytes:,} B)",
        "MiB",
    )

add_row(
    "cli_startup_ms",
    f"CLI startup `--version` (median/{runs})",
    float(startup["median_ms"]),
    f"{startup['median_ms']:.2f} ms (min {startup['min_ms']:.2f}, max {startup['max_ms']:.2f})",
    "ms",
)
add_row(
    "cli_startup_rss_mb",
    f"CLI startup `--version` peak RSS (median/{runs})",
    float(startup["median_rss_mb"]),
    f"{startup['median_rss_mb']:.2f} MiB ({startup['median_rss_bytes']:,} B)",
    "MiB",
)

if validate_path:
    val = bench_command([cli_bin, "validate", validate_path], runs)
    metrics["cli_validate_example_ms"] = val["median_ms"]
    metrics["cli_validate_example_min_ms"] = val["min_ms"]
    metrics["cli_validate_example_max_ms"] = val["max_ms"]
    metrics["cli_validate_example_rss_bytes"] = val["median_rss_bytes"]
    metrics["cli_validate_example_rss_mb"] = val["median_rss_mb"]
    add_row(
        "cli_validate_example_ms",
        f"`rigel validate` `{validate_path}` (median/{runs})",
        float(val["median_ms"]),
        f"{val['median_ms']:.2f} ms (min {val['min_ms']:.2f}, max {val['max_ms']:.2f})",
        "ms",
    )
    add_row(
        "cli_validate_example_rss_mb",
        f"`rigel validate` peak RSS (median/{runs})",
        float(val["median_rss_mb"]),
        f"{val['median_rss_mb']:.2f} MiB ({val['median_rss_bytes']:,} B)",
        "MiB",
    )

print(f"### Binary & CLI Startup Benchmark (`{version_out}`, profile `{profile}`, {platform.system()} {platform.machine()})\n")
print("| Metric | Measured | Budget | Status |")
print("| --- | --- | --- | --- |")
for key, label, _val, display, budget, status in rows:
    unit = "ms" if key.endswith("_ms") else "MiB"
    budget_str = f"<= {budget:g} {unit}" if budget is not None else "-"
    print(f"| {label} | {display} | {budget_str} | {status} |")

if json_out:
    out_dir = os.path.dirname(json_out)
    if out_dir:
        os.makedirs(out_dir, exist_ok=True)
    with open(json_out, "w", encoding="utf-8") as f:
        json.dump(
            {
                "version": version_out,
                "profile": profile,
                "machine": f"{platform.system()} {platform.machine()}",
                "cpus": os.cpu_count(),
                "runs": runs,
                "metrics": metrics,
                "budgets": budgets,
                "over": over,
            },
            f,
            indent=2,
        )
    print(f"\nWrote {json_out}", file=sys.stderr)

if over:
    msg = f"over budget: {', '.join(over)}"
    if check:
        print(f"\nFAIL: {msg}", file=sys.stderr)
        sys.exit(1)
    else:
        print(f"\nNOTE: {msg} (pass --check to fail on budget violations)", file=sys.stderr)
PY
