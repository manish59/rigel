# Testing strategy

How Rigel is tested, what counts as evidence that a feature works, and where the gaps are.
The rules are in [CLAUDE.md](../CLAUDE.md) and [CONTRIBUTING.md](../CONTRIBUTING.md); the
budgets are in [ARCHITECTURE.md](../ARCHITECTURE.md#performance-budgets); feature status
and evidence are in [`features.toml`](features.toml).

## Gates

Every change must pass, before it is reported done:

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Lanes iterate with `-p <crate>`; the lead runs the full workspace gates after each merge
(`docs/tasks/wave7.md`). CI (`.github/workflows/ci.yml`) runs the same gates on Ubuntu and
macOS, an experimental Windows build, an MSRV check and `cargo deny`, but it is **currently
disabled** (see [PROJECT_AUDIT.md](PROJECT_AUDIT.md#5-technical-risks)). Until it is
re-enabled, the gates are only as good as the last local run.

## Test layers in use

The `verify` field of each feature in `features.toml` names the evidence it has. The same
names are used here.

| Layer | `verify` | What it is | Examples |
|---|---|---|---|
| Unit | `unit` | Pure functions and structs with fixed inputs, in `#[cfg(test)]` modules or `tests/` | `crates/rigel-model/src/fs.rs` round trips; `crates/rigel-app-core/tests/state_*.rs`; desktop logic in plain structs (45 source files in `apps/rigel-desktop/src` carry tests) |
| Local mock server | `mock` | Integration tests against an in-process server: `wiremock`, or the library's own server (hyper/axum/tonic test servers, the capture and mock servers themselves) | `crates/rigel-engine/tests/{runner,net,single,script_host}.rs`; `crates/rigel-mcp/tests/{mcp,security}.rs` (hostile servers that echo credentials); `crates/rigel-capture/tests/{smtp,http,script}.rs`; `crates/rigel-grpc/tests/grpc.rs` |
| Published vectors | `vectors` | Official test vectors from RFCs and vendor docs | Digest (RFC 7616), AWS SigV4, JWT, NTLM, Hawk, OAuth 1.0, PKCE (`crates/rigel-engine/tests/auth_*.rs` and unit tests in `crates/rigel-engine/src/auth/`) |
| Snapshot / exec | `unit` | Generated code compared to snapshots and, where the toolchain exists, executed | `crates/rigel-codegen/tests/{snapshots,exec.rs}` |
| Regression | `unit`/`mock` | One test per review finding, named after it | `tests/review_fixes.rs` in engine, import, codegen, script; `tests/hardening.rs` in grpc and realtime; `tests/net_hardening.rs` |
| Live | `live` | The real CLI or app exercised by hand against a live server | recorded in `features.toml` only; not automated |
| Review | `review` | An independent Opus reviewer read the code and found no open defects | recorded in `features.toml` |

There are about 1,024 test functions in the workspace (`#[test]` and `#[tokio::test]`).

## No network in tests

Default test runs must not touch the internet or need Docker:
- use `wiremock` or an in-process server bound to `127.0.0.1:0`;
- prefer pure functions with fixed inputs and published vectors;
- generate keys and certificates in the test (e.g. with `rcgen`) rather than fetching them;
- never depend on httpbin or any public endpoint.

## Opt-in suites

| Suite | How to run | Needs |
|---|---|---|
| Kafka end to end | `RIGEL_DOCKER_TESTS=1 cargo test -p rigel-stream --test docker_kafka -- --ignored --skip stack_` | Docker |
| Server + Postgres + OIDC | `RIGEL_DOCKER_TESTS=1 cargo test -p rigel-server` | Docker, the `openssl` CLI |
| OS keychain | `cargo test -p rigel-secrets -- --ignored` | a real keychain (touches it) |
| Real services: Postgres, MySQL, SQL Server, MongoDB, Redis, DynamoDB Local, Kafka, RabbitMQ, MQTT, NATS, S3 (RustFS), Loki, Jaeger; OpenSearch with `FULL=1` | `scripts/test-services.sh test` | Docker (about 2.2 GB in use, 5.9 GB of limits; see `testenv/README.md`) |
| Databases only | `scripts/test-services.sh exec cargo test -p rigel-db --features live-db live_tests` | the stack above |

### Real-service suite

`testenv/docker-compose.yml` defines the stack: official images at pinned tags, health checks,
memory limits, every port bound to 127.0.0.1 on a high port (table in `testenv/README.md`).
`scripts/test-services.sh` manages it:

- `up [svc...]` starts what is missing and waits for health. A service that is not healthy afterwards
  (for example RabbitMQ on a stale anonymous volume) is recreated with fresh anonymous volumes; if
  it is still not healthy the command prints its state and logs and exits 1. `docker compose up
  --wait` alone has returned 0 with a crashed container.
- `seed` writes the demo fixtures through Rigel's own write path (`rigel db query --allow-writes`):
  `demo_products` in Postgres, MySQL and SQL Server, `products` in MongoDB, two Redis keys, a
  DynamoDB table and items. The S3 bucket is created by the `s3-setup` one-shot container.
- `test` runs `up`, `seed`, then every live suite with `RIGEL_TEST_SERVICES=1` and the
  `RIGEL_TEST_*` URLs (`scripts/test-services.sh env` prints them): `rigel-db` `live_tests`
  (query, row cap, write guard, schema, inferred-type parameters on pg/mysql/mssql), the Mongo
  driver round trip, `rigel-integrations --test live` (S3, Loki, Jaeger, OpenSearch with `FULL=1`),
  the Kafka publish unit test, the CLI suites `e2e_services`, `e2e_stack`, `db`, `db_nosql`,
  `queues_cli`, and finally `rigel run testenv/collection -e testenv --correlate` (reports in
  `target/testenv/`). It tears the stack down unless `KEEP_UP=1`, and lists failed suites.
- `exec <cmd>` runs one command with the suite's environment against a running stack.

The live tests are `#[ignore]`d, so the default `cargo test` stays offline and lists them as
*ignored*, never as passed; the script runs them with `--include-ignored`, and a live test run
without `RIGEL_TEST_SERVICES=1` fails instead of returning early (see "Tests that cannot run"
below). Every behaviour is a `_passes` / `_fails_correctly` pair: the failing
variant must exit 1 and name the failed test in the JSON result and the JUnit `<failure>`; see
`docs/testing/e2e-matrix.md`. `testenv/collection` is the demo collection, one item per service; the
`e2e_stack` test runs it and asserts each service's item passed.

### Browser step (`pm.browser`)

The DevTools message layer and every browser action are tested against a local fake CDP
WebSocket server (always on, no browser needed). `RIGEL_TEST_BROWSER=1 cargo test -p
rigel-integrations --test browser -- --ignored` additionally drives a real Chrome, Chromium or
Edge against a local page (it fails when none is installed).

### Tests that cannot run

A test that cannot run here must never be counted as passed (RIGEL-AUDIT-005, -021, -056).

**Services.** Every test that needs a real service is `#[ignore = "needs ...; run with ..."]`, so
`cargo test --workspace` reports it as *ignored* and the reason names the command. When it is
asked for (`--ignored` or `--include-ignored`) without its variables it fails; it never returns
early.

| Group | Tests | Run with |
|---|---|---|
| CLI real services | `crates/rigel-cli/tests/e2e_services.rs` (31), `e2e_stack.rs` (9) | `scripts/test-services.sh test` |
| CLI tutorial 05 | `crates/rigel-cli/tests/tutorials.rs` `tutorial_05_end_to_end_services_live` | `scripts/test-services.sh exec cargo test -p rigel-cli --test tutorials tutorial_05 -- --ignored` |
| CLI Kafka publish | `crates/rigel-cli/src/e2e_publish_tests.rs` `kafka_publish_against_a_live_broker_when_opted_in` | `scripts/test-services.sh test` |
| Desktop live `qa_*` | `apps/rigel-desktop/src/e2e_tests/qa_{database,messaging,kafka,conn_window}.rs` (15) | `scripts/test-services.sh exec cargo test -p rigel-desktop qa_ -- --ignored --test-threads=1` |
| Integrations | `crates/rigel-integrations/tests/live.rs` (S3, Loki, Jaeger; OpenSearch with `FULL=1`) | `scripts/test-services.sh test` |
| Real browser | `crates/rigel-integrations/tests/browser.rs` `drives_a_real_browser` | `RIGEL_TEST_BROWSER=1 cargo test -p rigel-integrations --test browser -- --ignored` |
| Kafka in Docker | `crates/rigel-stream/tests/docker_kafka.rs` (2 start Redpanda; 1 uses the running stack) | `RIGEL_DOCKER_TESTS=1 cargo test -p rigel-stream --test docker_kafka -- --ignored --skip stack_`; `scripts/test-services.sh exec cargo test -p rigel-stream --test docker_kafka stack_ -- --ignored` |
| MongoDB driver | `crates/rigel-db-nosql/src/mongo.rs` `live_roundtrip_when_docker_tests_enabled` | `scripts/test-services.sh test` |
| SQL drivers | `crates/rigel-db/src/live_tests.rs` (`--features live-db`) | `scripts/test-services.sh test` |
| Postgres pool | `crates/rigel-hubs/src/db.rs` `postgres_pool_reuses_and_resets_cleanly` | `scripts/test-services.sh exec cargo test -p rigel-hubs postgres_pool -- --ignored` |
| Server + Postgres | `crates/rigel-server/tests/*` (gated by `RIGEL_DOCKER_TESTS=1`, not ignored) | `RIGEL_DOCKER_TESTS=1 cargo test -p rigel-server`; CI job `server-postgres` fails if any printed its skip note |

**Tools.** Tests that run git, python3, node, ruby, a JDK, swift or curl
(`crates/rigel-vcs/{src/stage.rs,tests/*.rs}`, `crates/rigel-assure/{src/freeze.rs,tests/protocol*.rs}`,
`crates/rigel-codegen/tests/exec.rs`, `apps/rigel-desktop/src/{panels/git/model.rs,e2e_tests/protocol_run.rs}`)
check for the tool first. When it is missing:

- if `RIGEL_REQUIRE_TOOLS` names it (space- or comma-separated: `git`, `python3`,
  `python3-requests`, `node`, `ruby`, `java`, `swift`, `curl`), the test **fails**. CI sets it in the
  `test` and `windows` jobs to the tools each runner image has;
- otherwise it prints `SKIPPED, not run: <tool> is not installed` straight to stderr (shown by
  `cargo test` even for a passing test) and returns. Install the tool, or set the variable to
  make the gap an error.

The bash snippet of `crates/rigel-codegen/tests/exec.rs` is `#[ignore]`d on Windows (Git Bash
mangles non-ASCII arguments there; the PowerShell and cmd targets cover Windows).

## Performance budgets

Interactive budgets are in `ARCHITECTURE.md`; scale budgets (thousands of requests, large
responses, 2 GB of RAM) are in `docs/perf/budgets.toml`, with the measurements and the machine
in `docs/perf/budgets.md`.

| What | How to run | Covers |
|---|---|---|
| **Scale budgets (enforced)** | `scripts/bench-scale.sh` | everything below at scale; exits 1 when a metric is more than 20 % over `docs/perf/budgets.toml` |
| Workspace fast open | `cargo test -p rigel-workspace --release --test bench_fast_open -- --ignored --nocapture` | index load, session restore, re-validation of 10k files |
| Editor on a 50 MB document | `cargo test --release -p rigel-app-core --test editor_bench -- --ignored --nocapture` | find, replace, highlight, fold |
| Script runtime | `cargo test --release -p rigel-script --test perf -- --ignored --nocapture` | per-script time, `require` cost |
| Desktop app | `cargo run -p rigel-desktop --release -- --bench` (prints one JSON line) | startup, RSS with 200 tabs, 50 MB load, frame times, idle CPU (`apps/rigel-desktop/src/bench.rs`) |
| Desktop at scale | `rigel-desktop --bench-scale DIR` (one JSON line; used by the script) | open, sidebar filter, expand + scroll, 50 tab opens and 100 switches, responses from `RIGEL_BENCH_FILES_URL`, idle CPU, UI stalls (`apps/rigel-desktop/src/bench_scale.rs`) |
| MCP token benchmark | `crates/rigel-mcp/tests/benchmark.rs`; results in `docs/ai.md` | tokens via raw curl vs `rigel mcp` |

### Scale benchmark (`scripts/bench-scale.sh`)

Not part of `cargo test` (it needs release builds and takes 10 to 20 minutes). Run it before and
after a change that touches loading, the runner, the response viewer or the sidebar, and quote
both numbers in the PR.

- `scripts/gen-scale-fixtures.sh` generates the fixtures under `target/scale-fixtures` (never in
  git): collections of 10,000 and 50,000 requests (5 folder levels, bodies, auth, scripts), a
  1,000-collection monorepo, an environment with 5,000 variables, responses of 1, 50 and 200 MB
  (plus a single-line 50 MB JSON) and a 100,000-row data file.
- CLI scenarios: load 10k / 50k, run 10k requests (with and without stored responses), 100k data
  rows, all 1,000 collections, and `rigel clone` of the monorepo. Peak RSS comes from
  `getrusage`; a killed process (OOM) fails the run.
- Desktop scenarios (macOS): `--bench-scale` on 10k / 50k collections, cold (empty index cache)
  and warm. A watchdog samples the main thread with `sample` when the UI is busy for over 250 ms
  and copies the stacks to `target/bench-stalls/`. The display is kept awake (`caffeinate`):
  gpui draws no frames on a sleeping display.
- Options: `PARTS="cli desktop"`, `QUICK=1` (10k only), `SCENARIOS="d50k_warm"`, `NOBUILD=1`,
  `TOLERANCE=0.2`, `SKIP="metric ..."`, `OUT=target/bench-scale.json`.
- CI: `.github/workflows/bench.yml` (manual, `workflow_dispatch`). The CLI job runs the scenarios
  inside a Docker container limited to `--memory=2g --cpus=2`, the 2 GB-laptop target; the
  macOS job runs the desktop scenarios with a 50 % tolerance (shared runners).

## Timing-sensitive tests

Tests that assert wall-clock bounds are fragile on loaded machines. Known case:
`send_limit_and_deadline_apply` in `crates/rigel-engine/tests/script_host.rs` asserts that
a run finishes in under 4 s. Prefer tokio's paused time (`tokio::time::pause`), generous
margins, or asserting on outcomes (timed out / not timed out) rather than durations.

## How reviews and defects feed the catalog

1. A lane builds a feature with tests and sets `status` and `verify` (`unit`, `mock`,
   `vectors`) in `features.toml`.
2. An independent Opus review of the area lists defects. Each open defect increments
   `defects` on the feature.
3. Fixes go back to the builder; each fix gets a regression test, and the lead checks that
   high-severity regression tests fail on the old code.
4. When the defects are fixed, `defects` returns to 0 and `review` is added to `verify`.
5. A feature counts as **verified** only when it is done or partial, has automated tests,
   passed review and has no open defects. `python3 -I scripts/feature_report.py` prints the
   scorecard.

Keep the catalog current at each merge; it currently lags the code (see
[PROJECT_AUDIT.md](PROJECT_AUDIT.md#2-what-works-what-is-partial-what-is-missing)).

## Desktop verification gaps

- gpui views have no headless test harness here; only logic moved into plain structs and
  `rigel-app-core` is tested. Rendering, focus, keyboard handling, drag and drop, IME,
  dialogs and file pickers are untested.
- Most panels were built in parallel lanes (waves 6 and 7) and have not been exercised
  together in a running app. Open defects are listed in `docs/defects.md`.
- The recorded runs and benchmarks are all on macOS. No run on Linux (X11, Wayland) or Windows is recorded.
- The `--bench` numbers regressed against the spike and have not been re-measured since the
  panel waves.

Until there is automation, each desktop change should include a short manual check list in
its PR (open a collection, send, edit and save, restart and restore) and a window-only
screenshot (never a full-screen capture).

## End-to-end features: how to test them

For the end-to-end lanes (`docs/tasks/wave8.md`), the same rules apply:
- capture servers and mocks are tested in-process on loopback (already done in
  `crates/rigel-capture/tests`);
- SQLite runs in-process; other database drivers use protocol-level fakes in the default run
  and real containers only behind `live-db`;
- the Playwright step is tested with a fake subprocess that prints recorded JSON, not a real
  browser;
- the unified report gets golden-file tests for HTML and JUnit output.
- run history with stored responses (`docs/tasks/run-history-diff.md`) runs two real runs
  against `wiremock` with a changed upstream field and checks the diff, the ignore rules, the
  caps and the baseline exit codes (`crates/rigel-engine/tests/run_history.rs`,
  `crates/rigel-cli/tests/runs.rs`). Masking tests read every file of the record, raw and
  decompressed, and fail if a secret value appears anywhere.
