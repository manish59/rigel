# Phase 0 baseline

Commit `326ba79c46214a09367279b25e400a4835d23e85` (`main`), 2026-12-14, Apple M1 Max (10 cores,
32 GB), macOS 26.5, rustc/cargo 1.100.1. Run by the coordinator; logs kept outside the repo.

| Gate | Command | Result | Wall time |
|---|---|---|---|
| Format | `cargo fmt --all -- --check` | pass | — |
| Lint | `cargo clippy --workspace --all-targets -- -D warnings` | pass (exit 0) | — |
| Tests | `cargo test --workspace --no-fail-fast` | **4,049 passed, 0 failed, 12 ignored**, 232 test binaries | 15 min total (09:22–09:37 UTC, incl. clippy) |

## What the pass count does not show

- About 200 of the 4,049 passes are live-service tests that return early when
  `RIGEL_DOCKER_TESTS` / `RIGEL_TEST_SERVICES` is unset (136 in `rigel-server` alone,
  RIGEL-AUDIT-005; ~66 more, see the tests review). They were **not run** in this baseline.
- Real-service suites (`scripts/test-services.sh test`) were not run in Phase 0.
- Only this machine (macOS arm64) was exercised. Windows and Linux evidence comes from CI only.

## Repository facts

| Fact | Value |
|---|---|
| Workspace members | 31 crates under `crates/`, `apps/rigel-desktop`; `apps/spike-*` are not members |
| Rust lines (approx.) | ~480k incl. tests; desktop 171k |
| Test attributes | ~3,900 (`#[test]`, `#[tokio::test]`, `#[gpui::test]`) |
| `#[ignore]` | 13 (benches, scale fixtures, hidden compose import, 1 known bug) |
| `unsafe` sites | 71 lines across 20 files (reviewed in `reviews/security.md`) |
| ADRs | 42 files, three numbered 0014 |
| CI | ubuntu + macOS (clippy + test), Windows (clippy + nextest + doctests, blocking), desktop smoke on 3 OS (only Windows blocking), MSI install/uninstall, install scripts, Windows ARM64 build, MSRV (subset), cargo deny |
| Perf budgets | `docs/perf/budgets.toml`, checked by `scripts/bench-scale.sh` (not in CI per-PR; `bench.yml`) |
