# 1.0 audit — execution status

Persistent state for the 1.0 audit and hardening program, so a later session resumes from
verified state instead of restarting. Update this file at the end of every working session.

- Program brief: the maintainer's "Comprehensive Engineering Audit, Quality Hardening and 1.0
  Release Program" (2026-12-14). Feature freeze is in effect: fixes, tests, performance,
  docs and simplification only.
- Audit home: `docs/audits/1.0/` (extends the existing `docs/audits/` convention; earlier
  audits `docs/audits/PRODUCT_AUDIT.md` and `docs/audits/REMEDIATION_ROADMAP.md` are inputs,
  not trusted as current).
- Findings register: [`findings.md`](findings.md) (IDs `RIGEL-AUDIT-NNN`).

## Baseline

| Item | Value |
|---|---|
| Commit | `326ba79c46214a09367279b25e400a4835d23e85` (`main`) |
| Workspace version | `0.9.0-beta.3` (latest GitHub release: `v0.9.0-beta.2`) |
| Toolchain | rustc 1.100.1, cargo 1.100.1 (MSRV declared 1.97) |
| Machine | Apple M1 Max, 10 cores, 32 GB, macOS 26.5 (25F71) |
| Uncommitted at start | maintainer's edits under `examples/cross-service-e2e/` and `docs/qa/screens/` — **not touched by the audit** |
| Agent worktrees | 8 locked `.claude/worktrees/agent-*` — **not touched** |

Gate results: see [`baseline.md`](baseline.md).

## Completed

- Phase 0 discovery started 2026-12-14: workspace map, CI gates, budgets, ignored tests,
  env-gated live tests, headline-claim sources.

- Seven independent read-only reviews written to `reviews/` (architecture, security, mcp,
  tests, validation, claims, dependencies). 70 findings consolidated in `findings.md`:
  0 P0, 6 P1, 25 P2, 33 P3, 6 P4.
- Baseline gates on `326ba79c`: fmt, clippy pass; 4,049 tests passed (see `baseline.md`).
- P1 fixes on branch `audit/1.0-hardening`, each reproduced first (test failing on
  unpatched code), with regression tests:
  - RIGEL-AUDIT-003 MCP credential redirect: `8b769291`.
  - RIGEL-AUDIT-001 desktop Runs/Runner/Load skip policy and secret refs: `1425f8ec`.
  - RIGEL-AUDIT-005 server tests not run in CI: `78d03afc` (237 rigel-server tests pass
    against Docker Postgres locally; the CI job has not run on GitHub yet).
  - RIGEL-AUDIT-006 sign-step re-seal: `50da57f8`.

- Independent re-review of the fixes (separate agent): gaps fixed in `9567678b`, `1f9ae1eb`,
  `e977e5d0`, `b6b5c1f4`; the rest filed as RIGEL-AUDIT-071..076.
- Full gate on `779638ce`: fmt and clippy pass; 4,062 tests passed, 0 failed, 12 ignored
  (232 binaries).

## In progress

- Next: the remaining P2 findings, starting with RIGEL-AUDIT-071 (OAuth token fetch outside
  the send guard).

## Waiting on the maintainer

- RIGEL-AUDIT-004 (MCP writes to production): the strict fix changes behaviour three existing
  tests deliberately assert, so it is a public-behaviour change. Parked on branch
  `audit/004-prod-read-only-strict` (`0c6124b7`). Options: refuse; always ask in production;
  or correct the docs only.
- RIGEL-AUDIT-002 (licensing): keep Python (maintainer, 2026-12-14). Proposed: ship
  third-party notices + LGPL/GPL texts in every artifact, document relinking malachite,
  attach its source to releases, recommend legal review. Awaiting confirmation.

## Remediation order (P1 first)

| Order | Finding | Plan | Needs owner? |
|---|---|---|---|
| 1 | RIGEL-AUDIT-003 MCP credential redirect | Done `8b769291` | no |
| 2 | RIGEL-AUDIT-004 MCP production HTTP writes | Refuse HTTP writes to a production env from MCP unless an explicit flag allows it; fix help text | **yes**: changes asserted behaviour |
| 3 | RIGEL-AUDIT-001 desktop Run/Runner/Load skip policy and secret refs | Done `1425f8ec` | no |
| 4 | RIGEL-AUDIT-006 validation sign-step re-seal | Done `50da57f8` | no |
| 5 | RIGEL-AUDIT-005 server tests no-op in CI | Done `78d03afc` (CI job) | no |
| 6 | RIGEL-AUDIT-002 licensing | Third-party notices in every artifact | **yes**: malachite (LGPL-3.0, statically linked via the default `python` feature) |

Then P2s that are verified and cheap, then claims corrections (perf numbers only after
re-measuring).

## Pending

Phases 1–17 of the brief. Order: independent read-only reviews → consolidated findings
register → reproduce P0/P1 → fix with regression tests → independent re-review → release
readiness → launch and interview material.

## Blockers (record, do not simulate)

- Desktop performance and UX runs need an unlocked, attended screen (gpui draws no frames on
  a locked screen; see `docs/perf/budgets.md`).
- Hardware not available here: macOS Intel, Linux (bare metal), Windows x64/ARM64. Only CI
  evidence can cover them.
- Live-model MCP benchmark: approved; runs through `claude -p` on the subscription (no API
  key), token use logged below.

## Decisions requiring maintainer approval

Approved by the maintainer on 2026-12-14 ("ok for everything", in reply to the blocker list):
- Desktop performance and UX runs on this machine (maintainer keeps the screen unlocked).
- A live-model MCP benchmark. The maintainer has a Claude subscription, not API credits:
  run it through Claude Code headless (`claude -p --output-format json`, Rigel MCP via
  `--strict-mcp-config --mcp-config`) and log the token usage it reports. No API key.

## Token ledger (subscription usage, as reported by the tools)

| Step | Agents | Tokens |
|---|---|---|
| Phase 0 independent review (7 read-only reviewers) | 7 | 1,131,347 |
| Coordinator (main session) | 1 | not reported by the harness |

Still needs explicit approval at the time (not covered by the above): version bumps, tags,
releases, publishing artifacts, posts or announcements, breaking public interfaces, removing
substantial functionality, licensing changes, destructive migrations, force pushes.

## Verification commands

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast        # or: cargo nextest run --workspace
scripts/test-services.sh test                 # real services (Docker, ~2.2 GB)
PARTS=desktop scripts/bench-scale.sh          # desktop budgets, unlocked screen
```
