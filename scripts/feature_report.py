#!/usr/bin/env python3
"""Print Rigel's feature scorecard from docs/features.toml (stdlib only)."""

import sys
import tomllib
from collections import OrderedDict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TESTED = {"unit", "mock", "vectors"}

# Sonnet 5.5 / Opus 5.5 list prices, $ per million tokens (input, output).
PRICES = {"sonnet-5.5": (2.0, 10.0), "opus-5.5": (4.0, 20.0)}


def is_verified(f):
    v = set(f.get("verify", []))
    return f["status"] != "todo" and bool(v & TESTED) and "review" in v and f.get("defects", 0) == 0


def main():
    data = tomllib.loads((ROOT / "docs/features.toml").read_text())
    all_feats, tasks = data["features"], data["tasks"]
    # Rows tagged release = "2.0" (AI/MCP, deferred by the owner on 2026-12-03) are out of 1.0.
    later = [f for f in all_feats if f.get("release", "1.0") != "1.0"]
    feats = [f for f in all_feats if f.get("release", "1.0") == "1.0"]

    n = len(feats)
    done = sum(f["status"] == "done" for f in feats)
    partial = sum(f["status"] == "partial" for f in feats)
    todo = n - done - partial
    tested = sum(f["status"] != "todo" and bool(set(f.get("verify", [])) & TESTED) for f in feats)
    verified = sum(is_verified(f) for f in feats)
    defects = sum(f.get("defects", 0) for f in feats if f["status"] != "todo")
    pct = lambda x: f"{100 * x / n:.0f}%"

    print("## Rigel scorecard\n")
    print("| Features | Count | Share |\n|---|---|---|")
    print(f"| Release 1.0 scope (Postman parity + e2e + server + enterprise) | {n} | 100% |")
    print(f"| Implemented (done) | {done} | {pct(done)} |")
    print(f"| Partially implemented | {partial} | {pct(partial)} |")
    print(f"| Left to build | {todo} | {pct(todo)} |")
    print(f"| Tested (automated tests) | {tested} | {pct(tested)} |")
    print(f"| Verified (tests + independent review, 0 open defects) | {verified} | {pct(verified)} |")
    print(f"| Open review defects | {defects} | |")
    print(f"| Release 2.0 (AI/MCP, not counted above) | {len(later)} | |")

    areas = OrderedDict()
    for f in feats:
        a = areas.setdefault(f["area"], [0, 0, 0, 0])
        a[0] += f["status"] == "done"
        a[1] += f["status"] == "partial"
        a[2] += f["status"] == "todo"
        a[3] += is_verified(f)
    print("\n| Area | Done | Partial | Left | Verified |\n|---|---|---|---|---|")
    for area, (d, p, t, v) in areas.items():
        print(f"| {area} | {d} | {p} | {t} | {v} |")

    print("\n| Build task | Model | Features | Tokens | Tests | Minutes |\n|---|---|---|---|---|---|")
    total_tokens = 0
    for name, t in tasks.items():
        count = sum(f.get("task") == name for f in all_feats)
        tok = t.get("tokens")
        total_tokens += tok or 0
        tok_s = f"{tok:,}" if tok else "not metered"
        print(f"| {name} | {t['model']} | {count} | {tok_s} | {t.get('tests', '–')} | {t.get('minutes', '–')} |")
    print(f"\nMetered agent tokens so far: **{total_tokens:,}**.")
    # Bounds: all input (cheapest) to 20% output (typical for coding agents).
    lo = sum(t.get("tokens", 0) * PRICES[t["model"]][0] for t in tasks.values()) / 1e6
    hi = sum(t.get("tokens", 0) * (0.8 * PRICES[t["model"]][0] + 0.2 * PRICES[t["model"]][1]) for t in tasks.values()) / 1e6
    print(f"Estimated API cost of metered agents: ${lo:.2f}–${hi:.2f} (list prices, before cache discounts).")
    return 0


if __name__ == "__main__":
    sys.exit(main())
