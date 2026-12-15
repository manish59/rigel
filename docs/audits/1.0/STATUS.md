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

- Security and integrity fixes (2026-12-14, second session), each with a regression test shown
  failing without its fix unless noted in `findings.md`: 019, 020, 007, 077–079, 083, 085–090,
  080, 063, 062, 048, 049 (docs), 053, 064, 084, 075, 051 (partly: import machinery closed;
  heap cap documented as soft), 068 (partly), 089, 091 (new, from review). Also fixed:
  `rigel-runner` did not build on its own (undeclared uuid `serde` feature).
- Parallel agents (worktrees, cherry-picked): validation evidence 024–029 and 060; masking
  030 (leaks reproduced in all four maskers, now one shared `secret_forms`).
- Independent review of the above (separate agent): confirmed gaps fixed in follow-ups
  (080 Redis keys/SMTP/storage, 063 Generic dialect and Unicode spaces, 091 cloud hosts,
  062 `http_router`, 048 project anchor, 020 non-empty `rigel new`).
- Behaviour changes users will notice: `rigel protocol run` exits 1 for INCOMPLETE runs;
  a validation step with no check fails; `rigel new` in a non-empty folder trusts nothing;
  MCP `--http` refuses tokens under 32 characters; tunnels refuse connection strings that
  would bypass them. MCP `verify_evidence` keeps its old `result` field.

- 2026-12-15: `v0.9.0-beta.3` released by the maintainer (PR #22 merged, `1c857db6`; a normal
  release, not a pre-release, because the in-app updater reads `releases/latest`). Windows build
  tested by the maintainer. Docs for beta.3: PR #23 (awaiting merge approval).
- 097 (SSE redirects) and 098 (`forbid_insecure_tls` on grpc/ws/sse `--insecure`): PR #24,
  independent review approved with nits, nits fixed. Gate 4,114 passed, 0 failed.
- 099 (`forbid_insecure_tls` on every other path that skips certificate checks): PR #25,
  stacked on #24. Two independent reviews (changes required, then approve with nits); all
  fixed. Gate on `1bca9819`: 4,126 passed, 0 failed, 79 ignored. New findings from review:
  101 (MCP run tools skip the governance policy) and 102 (database TLS outside `[tls]`).
- 100: Dependabot advisories not fixable by a lockfile update (tracked upstream).

## In progress

- Desktop bug reported by the maintainer (2026-12-14): zoom sometimes sticks. Cause: a
  hidden per-editor offset changed by ⌘-scroll (one step per wheel event, never reset by ⌘0).
  Fix in progress: ⌘-scroll drives the app zoom, one step per notch.
- Maintainer decisions 2026-12-14: 074 accepted for 1.0 (fails closed, documented); 082 split
  now; 081 and 076 fixed before 1.0 (agents running).
- Open security items: 074 (confirm rules have no desktop UI; fails closed), 076 (sign-step
  log line), 081 (hub address filter / `[hosts]`), 082 (needs maintainer decision), 089 done.
- Open for 1.0 (2026-12-15): 101, 102 (102 needs a maintainer decision on verifying database
  TLS by default), 096 (maintainer decision), the project-switch bug (needs the maintainer's
  About version and folder listing), user tests on all three platforms, perf re-measure, MCP
  token benchmark. No 1.0 tag without the maintainer's explicit approval.
- Then: claims/docs P2s (010–013, 016, 017), 021–023, 031, 008, 015, 009/014 (approval);
  re-measure performance; feature test pass before any release decision.

- Full gate on `64726f74` (all six P1 fixes): fmt, clippy pass; 4,065 tests passed, 0 failed,
  12 ignored (232 binaries); third-party notices `--check` and `cargo deny check licenses` pass.

## Maintainer decisions (2026-12-14)

- RIGEL-AUDIT-004: always ask in production. Done `6d081cd7`. Parked strict branch
  `audit/004-prod-read-only-strict` is superseded (left in place; delete when convenient).
- RIGEL-AUDIT-002: keep Python with license notices. Done `62bd924f` (ADR 0043); .deb, .rpm
  and MSI contents first verified by the next release run.

## Remediation order (P1 first)

| Order | Finding | Plan | Needs owner? |
|---|---|---|---|
| 1 | RIGEL-AUDIT-003 MCP credential redirect | Done `8b769291` | no |
| 2 | RIGEL-AUDIT-004 MCP production HTTP writes | Always ask before agent HTTP writes in production, flag or not; fix help text | Done `6d081cd7` |
| 3 | RIGEL-AUDIT-001 desktop Run/Runner/Load skip policy and secret refs | Done `1425f8ec` | no |
| 4 | RIGEL-AUDIT-006 validation sign-step re-seal | Done `50da57f8` | no |
| 5 | RIGEL-AUDIT-005 server tests no-op in CI | Done `78d03afc` (CI job) | no |
| 6 | RIGEL-AUDIT-002 licensing | Third-party notices, FSF texts and LGPL sources in every release | Done `62bd924f` (keep Python, comply) |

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
