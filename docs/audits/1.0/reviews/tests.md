# Rigel 1.0 audit: test quality

Reviewer dimension: TEST QUALITY. Commit `326ba79c` (main). Read-only review; no cargo build/test/clippy was run.

## Scope covered

- Every `#[test]`, `#[tokio::test]`, `#[gpui::test]` and macro-generated test (rigel-server `docker_test!` / `oidc_test!` / `github_test!` style macros) under `crates/` and `apps/rigel-desktop/` (spikes excluded: they have no tests).
- `.github/workflows/{ci,bench}.yml`, `.config/nextest.toml`, `scripts/test-services.sh`.
- Env-gated "live" suites, `#[ignore]`d tests, tests that need installed tools, timing-dependent tests, disjunctive and weak assertions, test isolation from developer-machine state.
- Coverage of the core journeys: Postman import -> run, CI run with reports, secret masking end to end, cancellation.
- `docs/TESTING_STRATEGY.md` and `docs/PROJECT_AUDIT.md` claims about tests and CI.

## Method

- Counted test attributes with `rg -c`. Classified tests by the file they live in (inline `src` vs `tests/`, local-server usage, CLI binary use, gpui).
- Ran a brace-matching heuristic script (scratchpad only) over all 3,892 attribute-marked test bodies to find tests with no `assert`/`panic`/`unwrap`/`expect`. It flagged 65; I read them. Nearly all delegate to an asserting helper. The only true "no panic" smoke tests are intentional (for example `crates/rigel-engine/src/graphql/tests.rs:133 sdl_garbage_does_not_panic`).
- Traced each gate (`enabled()`, `live()`, `docker_enabled()`, `have_git()`, `have(...)`) to its return and checked whether any CI workflow sets the variable.
- Traced the CLI trust store, the vault/keychain and the MCP user policy from test helpers to the OS path.

## Suite by layer (approximate)

| Layer | Count | Notes |
|---|---|---|
| Total test functions | ~4,030 | 2,681 `#[test]` + 809 `#[tokio::test]` + 403 `#[gpui::test]` (3,892 attribute sites) + 136 macro-expanded rigel-server tests. README's "3,200+" is an undercount, not an overcount. |
| Inline unit (`src/**` `#[cfg(test)]`) | 2,592 | Includes 806 in desktop `src` outside `e2e_tests/` (panel models, plus 132 gpui view-state tests). |
| Integration (`crates/*/tests`) | 1,300 (+136 macro) | About 1,190 of all tests live in files that start a local server (wiremock, testkit, axum, tonic, raw `TcpListener`). |
| CLI binary-level (spawn `rigel`) | ~330 | `crates/rigel-cli/tests/*.rs` (40 files) |
| Desktop UI click-through (gpui `TestAppContext`) | 271 | `apps/rigel-desktop/src/e2e_tests/` (headless test platform, not real rendering). There is also 1 real-window smoke per OS in CI (`desktop-smoke`). |
| Published vectors | ~41 in `rigel-engine/tests/auth_*.rs` + unit tests in `src/auth/` | RFC/vendor vectors (OAuth1, Hawk, SigV4, Digest...). They are real vectors, not recomputed with the same code. |
| Live / env-gated (pass vacuously by default) | ~202 | See tests-01 and tests-02. |
| Tool-gated (pass vacuously if the tool is missing) | ~35 | 25 git (rigel-vcs), 9 codegen exec, 1 browser. |
| `#[ignore]` | 12 attributes (13 grep hits; one is a doc comment) | 5 perf/scale benches, 5 compose-import tests (feature hidden by owner on 2026-12-11), 1 `needs RIGEL_TEST_PG_URL` (also env-gated, so it never runs even with the variable set unless `--ignored` is passed), 1 `needs a generated scale fixture`. No `BUG:` ignores remain in `e2e_negative_space.rs`. |
| Property-based | 0 | No proptest or quickcheck in the workspace. |
| Fuzz | 0 | No `fuzz/` target anywhere. |
| Perf | 5 ignored bench tests + `bench.yml` (`workflow_dispatch` only) | |
| Mutation | none | |

## Sound (checked, no finding)

- **CI exists and runs tests.** `.github/workflows/ci.yml:57` runs `cargo test --workspace --locked --no-fail-fast` on ubuntu and macOS. Windows runs `cargo nextest run --profile ci` (line 84) plus doctests (87). `.config/nextest.toml` kills hangs after 5 minutes and reports flaky retries instead of hiding them. There are also a real-window desktop smoke, an MSI install smoke, install-script tests and an MSRV check.
- **Postman import -> run is covered end to end through the binary.** `crates/rigel-cli/tests/tutorials.rs:281-308` (`tutorial_08_import_export_load`) runs `rigel import products.postman_collection.json`, then `rigel --json run` against an in-process spec mock. `assert_green` (`tutorials.rs:121-132`) requires exit 0, every test "passed", and a minimum test count. It is not env-gated. The fixture is small (3 tests), but the journey is real.
- **CI run with reports is covered.** `crates/rigel-cli/tests/runs.rs` and `secrets_cli.rs` drive `rigel run` with `-r cli/json/markdown/html/junit`, `--history` and `--report-*`.
- **Secret masking is covered end to end (for simple tokens).** `crates/rigel-cli/tests/secrets_cli.rs:107-171` checks that the token reached the server (wiremock `header(... Bearer VALUE).expect(1)`). It also checks that stdout, stderr, the JSON/MD/HTML reports and every file under `.rigel/` history do not contain it. The `junit` reporter is covered at `secrets_cli.rs:344-375`. `har.rs:91-93` covers HAR. See tests-04 for the limit.
- **Engine-level cancellation is covered.** `crates/rigel-engine/tests/testcore.rs:207,433`, `load.rs:362,651`, `spool.rs:247`, `http3.rs:539`, `rigel-db/tests/sqlite.rs:171,187` and `rigel-hubs/src/db.rs:1423`.
- **Desktop tests never touch the real keychain or user dirs.** `apps/rigel-desktop/src/panels/env/secrets.rs:19-29` uses `MemoryStore` under `cfg!(test)`, and `apps/rigel-desktop/src/paths.rs:1-27` puts all dirs under a per-process temp root. MCP tests null `user_policy` (`crates/rigel-mcp/tests/common/mod.rs:277`). The CLI `env check` tests pass `--no-keychain` (`crates/rigel-cli/tests/project_env.rs:153,165`).
- **Keyring backend logic is tested via a fake `KeyringOps`.** `crates/rigel-secrets/src/vault/keyring_backend.rs:358,470-505` covers malformed items, fallback and reset. The real OS backend is not exercised, which is expected for CI.
- **Auth vectors are independent.** For example `crates/rigel-engine/tests/auth_signatures.rs:86-105` compares against fixed published signatures, and the RSA cases verify with an independent `rsa` verifier (`:398-408`). No re-implemented expected-value logic was found.
- **Assertion-free tests are not a real problem.** The heuristic's 65 candidates nearly all call asserting helpers (`run_case`, `roundtrip`, `verify`, `wait_for`, `sql_case`).
- **Disjunctive asserts are mostly benign** (23 multi-line `assert!(.. || ..)`). For example `qa_kafka.rs:94` is redundant but safe because `received(..., &marker)` already requires the marker. `qa_database.rs:518` is setup (CreateTable may already exist). `protocol_hardening.rs:327` accepts "not a git repo" or "git not installed". The exceptions are in tests-08 and tests-12.

## Findings

### tests-01: All 136 rigel-server integration tests (RBAC, tenancy, OIDC, GitHub, jobs, audit) pass without running, in CI and locally

- **Severity:** P1
- **Status:** Verified (traced the gate; grep of `.github/` shows no `RIGEL_DOCKER_TESTS`)
- **Component:** `crates/rigel-server/tests/*`, `.github/workflows/ci.yml`
- **Evidence:**
  - `crates/rigel-server/tests/common/mod.rs:16-22`: `pub fn docker_enabled() -> bool { if std::env::var("RIGEL_DOCKER_TESTS").as_deref() == Ok("1") { true } else { eprintln!("skipping: ..."); false`
  - `crates/rigel-server/tests/integration.rs:9-18`: the `docker_test!` macro body is `if !docker_enabled() { return; } $body.await;`.
  - Macro uses per file: github 34, oidc 32, jobs 21, identity 14, integration 13, audit_compliance 13, permissions 5, tenancy 4. That is 136 tests, each reported `ok` by cargo/nextest.
  - `rg 'RIGEL_TEST|RIGEL_DOCKER' .github/` returns nothing. Only `scripts/test-services.sh:165` sets it, for one rigel-db-nosql filter.
  - What runs in CI is 83 `src` unit tests (15 rbac, 6 oidc, 6 ratelimit, ...) and 18 non-Postgres tests (saml_validation, siem_sinks, 2 oidc). Every HTTP-level authorization, cross-tenant isolation (`tenancy.rs`), session/cookie and audit-chain test needs Postgres.
- **Impact:** README:32 advertises "orgs, RBAC, OIDC SSO, API tokens and a tamper-evident audit log". A regression in tenant isolation or permission checks would ship with a green CI. The pass count also inflates confidence: about 57% of rigel-server tests are no-ops.
- **Suggested fix:** Add a Linux CI job with a `services: postgres:` container and `RIGEL_DOCKER_TESTS=1 cargo test -p rigel-server`. Make the gate fail rather than pass when `CI=true` and the variable is missing, or mark the tests `#[ignore = "needs Postgres"]` so reports show them as ignored instead of passed.
- **Suggested regression test:** A CI meta-check that `cargo test -p rigel-server -- --list` under `RIGEL_DOCKER_TESTS=1` ran more than N tests with no "skipping:" lines in the output. Plus one cross-tenant read test (already in `tenancy.rs`) that actually executes.

### tests-02: About 66 real-service tests (CLI, desktop, integrations, Kafka, Mongo) report "ok" without running; no workflow runs them

- **Severity:** P2
- **Status:** Verified
- **Component:** `crates/rigel-cli/tests/{e2e_services,e2e_stack,tutorials}.rs`, `apps/rigel-desktop/src/e2e_tests/qa_*.rs`, `crates/rigel-integrations/tests/{live,browser}.rs`, `crates/rigel-stream/tests/docker_kafka.rs`, `crates/rigel-db-nosql/src/mongo.rs`
- **Evidence:**
  - `e2e_services.rs:20-25`: `fn enabled() -> bool { if ... == Ok("1") { return true; } eprintln!("skipped: ..."); false }`. All 31 tests gate on it (direct or via helper).
  - `e2e_stack.rs:20-23`: 9 tests.
  - `tutorials.rs:226-231`: `tutorial_05_end_to_end_services_live`, whose comment says "Skipped (passes) otherwise".
  - `apps/rigel-desktop/src/e2e_tests/qa_ui.rs:75-80`: `live()`. It gates 15 of the 58 `qa_*` tests: qa_database 7/14, qa_messaging 6/8, qa_kafka 1/2, qa_conn_window 1/7.
  - `rigel-integrations/tests/live.rs:14-17` gates 5 tests, and `browser.rs:92-99` 1. `docker_kafka.rs:105,411,485` gates 3, and `mongo.rs:535-539` gates 1.
  - `crates/rigel-db/src/live_tests.rs` (7 tests) is compiled only with `--features live-db` (`crates/rigel-db/src/lib.rs:28`).
  - Total default-vacuous tests are about 66 here plus 136 in tests-01, roughly 202 (~5% of the suite).
- **Impact:** These are the only tests that run Rigel against real Postgres, MySQL, SQL Server, Mongo, Redis, Kafka, NATS, AMQP, MQTT, S3 and Loki, the "full-stack end-to-end testing" core of the product (CLAUDE.md, README "Database checks"). All non-HTTP protocol journeys are verified only against in-process fakes in CI.
- **Suggested fix:** Add a scheduled or label-triggered CI job that runs `scripts/test-services.sh test` (compose stack). Report gated tests as `#[ignore]` (or use nextest filtersets) so the summary shows "ignored" rather than "passed".
- **Suggested regression test:** A CI job asserting that the live suite's stderr contains no `skipped:` / `skip ` lines when `RIGEL_TEST_SERVICES=1`.

### tests-03: No property-based or fuzz testing for untrusted-input parsers

- **Severity:** P2
- **Status:** Verified (absence: no `proptest`, `quickcheck` or `fuzz/` in workspace sources)
- **Component:** `rigel-import` (Postman, OpenAPI, HAR, cURL, Bruno, compose), `rigel-model` TOML, `rigel-engine` template/vars, `rigel-mcp/src/shape.rs` JSONPath, `rigel-spec`
- **Evidence:** `rg proptest` finds 0 hits. `find crates apps -name fuzz -type d` finds nothing. Robustness is tested by hand-picked inputs, for example `graphql/tests.rs:133 sdl_garbage_does_not_panic` (5 strings), `shape.rs:380-387` (one explosive JSONPath) and `compose/yaml.rs:592,603` (one billion-laughs-style input each).
- **Impact:** Importers parse files from strangers (shared Postman/HAR exports), and the MCP JSONPath parses agent input. Panics, hangs and quadratic blowups outside the hand-picked cases go unfound. The code uses `unwrap()` discipline but has no automated search for violations.
- **Suggested fix:** Add `cargo-fuzz` targets for `rigel_import::import`, the cURL parser, `jsonpath` and the template engine, and run a short fuzz smoke (60 s each) on schedule. Add proptest round-trip properties for `rigel-model` fs save/load and Postman export/import.
- **Suggested regression test:** Property: for any `Collection` c, `load(save(c)) == c`. Property: `import(arbitrary bytes)` returns `Ok`/`Err` within a time bound and never panics.

### tests-04: Masking end-to-end tests use only `[A-Za-z0-9-]` secrets, while four different masking implementations differ on encoded forms

- **Severity:** P2
- **Status:** Suspected (the gap is verified; an actual leak was not reproduced)
- **Component:** `crates/rigel-cli/tests/{secrets_cli,runs,har}.rs`, `crates/rigel-engine/tests/run_history.rs`; masking in `rigel-mcp/src/redact.rs`, `rigel-engine/src/run_store.rs:220`, `rigel-engine/src/run_store/responses.rs:227`, `rigel-runner/src/exec.rs:99`
- **Evidence:**
  - Secret values in every E2E masking test are `"tok-env-9f8e7d6c"` (`secrets_cli.rs:14`), `"SUPERSECRET-API-KEY-424242"` (`runs.rs:216`), `"SUPERSECRET-KEY-98765"` (`run_history.rs:19`) and `"har-secret-123456"` (`har.rs:21`). None contains characters that JSON-escape or percent-encode differently, and none is Basic-auth (base64) encoded.
  - Implementations differ:
    - `rigel_mcp::redact::Redactor` (used by the CLI, `cmd_secrets.rs:13`) masks percent-encoded, JSON- and `\u`-escaped forms case-insensitively.
    - `run_store::mask` (`run_store.rs:220-228`) masks raw substrings only, with a short-token rule.
    - `responses::mask_text` masks raw, JSON-escaped and percent-encoded forms (`responses.rs:225-249`).
    - `rigel_runner::exec::redact` masks raw only, with no short-secret rule (`exec.rs:99-108`).
- **Impact:** A secret containing `+`, `/`, `"`, `&` or a space (common in generated passwords and base64 API keys) could survive in one output path (history, HAR, runner, protocol evidence) while the E2E tests stay green. The tests cannot tell the implementations apart.
- **Suggested fix:** Use one masking function, or a shared table-driven test that runs every implementation against the same secret corpus. Extend the CLI E2E tests with a secret like `p@ss w/rd+"x"&y` sent in a query, a form body, Basic auth and a JSON body.
- **Suggested regression test:** `secrets_cli.rs`: run with that secret through every reporter, `--history` and `--har`, then assert that no output contains the raw, percent-encoded, JSON-escaped or base64(`user:secret`) form.

### tests-05: Cancellation is not tested at the user level: CLI first Ctrl-C (graceful), Windows Ctrl-C, desktop Stop/Cancel

- **Severity:** P2
- **Status:** Verified (absence traced by grep and reading)
- **Component:** `crates/rigel-cli/src/main.rs:646-680`, `crates/rigel-cli/tests/run_hang.rs`, `apps/rigel-desktop/src/panels/runner/mod.rs:665-671`, `apps/rigel-desktop/src/app.rs:2020-2027`
- **Evidence:**
  - `main.rs:663-679` promises "First Ctrl-C: stop after the current request, still run teardown and write the reports".
  - The only signal test is `run_hang.rs:91-133 ctrl_c_twice_quits_a_stalled_run`, `#[cfg(unix)]`. It sends two SIGINTs and checks only exit code 130, the hard-exit path.
  - No test sends one SIGINT and checks that teardown ran and reports were written. The engine-level `testcore.rs:207 teardown_and_after_all_run_after_cancel` sets the flag directly, so it skips the signal wiring.
  - Desktop: `panels/runner/mod.rs:665 fn stop` sends on the cancel channel. Its only test is the model state machine (`panels/runner/model.rs:530-545`, `s.cancel()`). No `e2e_tests/*` test clicks Stop on a running collection or cancels an in-flight send (`rg cancel apps/rigel-desktop/src/e2e_tests` finds only rename, prompt and compose dialogs).
- **Impact:** In a CI pipeline, a graceful cancel that drops reports or skips teardown leaves test data behind and loses JUnit output. A desktop Stop that only flips UI state while the engine keeps sending would not be caught. Windows (where "most beta testers are", per `ci.yml:63`) has no Ctrl-C test at all.
- **Suggested fix:** Add a single-SIGINT test, and a Windows variant using `GenerateConsoleCtrlEvent` or a test hook. Add a desktop e2e test that clicks Stop against a slow testkit server and asserts the server saw no further requests.
- **Suggested regression test:** `run_hang.rs`: a stalled request with `--report-junit out.xml` and an after-all hook that writes a marker file. Send one SIGINT, then assert exit != 0, `out.xml` exists, and the marker exists.

### tests-06: CLI tests write tempdir paths into the developer's and CI runner's real trust store

- **Severity:** P3
- **Status:** Verified (code path traced; not executed)
- **Component:** `crates/rigel-cli/tests/spec_cli.rs:12-17,121`, `crates/rigel-cli/tests/validate_cli.rs:7-12,115`, `crates/rigel-cli/src/cmd_new.rs:173-176`, `crates/rigel-cli/src/cmd_trust.rs:24-28,57-63`
- **Evidence:**
  - Both helpers are a bare `Command::new(env!("CARGO_BIN_EXE_rigel")).args(args).output()`, with no `RIGEL_TRUST_FILE` or `RIGEL_CONFIG_DIR`.
  - `rigel new <path>` calls `cmd_trust::trust_new(path)`, which uses `TrustStore::default_store()`. That resolves to the OS config dir (`rigel-workspace/src/trust.rs:49-53`, `ProjectDirs::from("dev","rigel","Rigel")`) and appends the temp path.
  - Contrast: `tests/common/mod.rs:137` and 11 other files set `RIGEL_TRUST_FILE`.
- **Impact:** Every local `cargo test` leaves stale entries in the user's `trusted.toml`. `is_trusted` uses `starts_with` (`trust.rs:101-107`), so a recycled temp path would be silently trusted. Test outcomes for "untrusted run" behaviour can also depend on machine state.
- **Suggested fix:** Have every CLI test helper set `RIGEL_TRUST_FILE` / `RIGEL_CONFIG_DIR` / `RIGEL_DATA_DIR` to a tempdir, ideally through one shared `common::rigel()`.
- **Suggested regression test:** Run the binary with `HOME`/`XDG_CONFIG_HOME` pointed at an empty tempdir for the whole `rigel-cli` test binary, and assert that the dir is still empty at the end.

### tests-07: 55 wall-clock upper-bound assertions and no paused-time tests; the strategy doc lists one

- **Severity:** P3
- **Status:** Verified (counted); flakiness itself Suspected
- **Component:** workspace tests
- **Evidence:**
  - `rg 'elapsed\(\)[^;]*<'` finds 55 sites. Examples: `rigel-engine/tests/parallel.rs:113` (`< 2800ms` for 6 parallel delayed requests, ideal ~0.9 s), `parallel.rs:159`, `rigel-stream/src/kafka.rs:1180` (`< 1s`), `messaging/session.rs:668,809` (`< 1s`), `load.rs:379,668` (`< 4s`, `< 3s`) and `testcore.rs:378,426`.
  - `tokio::time::pause` / `start_paused` has 0 uses.
  - There are 47 `sleep` calls in `tests/` dirs and e2e_tests, and 119 in `src` (mostly test servers).
  - `docs/TESTING_STRATEGY.md:136-142` names only `script_host.rs` as a known case.
- **Impact:** Possible flakes on loaded CI runners, especially the 1 s bounds in debug builds. nextest `retries = 1` on Windows masks one failure but reports it as flaky. Linux and macOS use plain `cargo test` with no retry.
- **Suggested fix:** Convert pure-timer tests to `#[tokio::test(start_paused = true)]`. Widen sub-2 s bounds or assert outcomes (timed out or not) instead of durations.
- **Suggested regression test:** Not applicable. Track via nextest flaky reports in CI.

### tests-08: `connect_timeout_applies` accepts both outcomes and sends packets to a real network address

- **Severity:** P3
- **Status:** Verified (read)
- **Component:** `crates/rigel-engine/tests/net_hardening.rs:394-408`
- **Evidence:** The test sets a 200 ms connect timeout, sends to `http://10.255.255.1:81/`, then `assert!(res.is_err()); assert!(t.elapsed() < Duration::from_secs(10));`. The comment reads: "An unroutable address may also fail fast offline; either way it must not hang". The default connect timeout is 30 s (`http.rs:1567`), so the test detects an ignored setter only on networks that blackhole the address. On networks that refuse or have no route, it passes regardless. The error kind (timeout vs refused) is never checked. It breaks the "No network in tests" rule (CLAUDE.md) by emitting SYNs to a private RFC1918 address that can exist on corporate LANs.
- **Impact:** The test may verify nothing on CI runners, and it is non-hermetic.
- **Suggested fix:** Use a local listener with a full backlog, or a local socket that never completes the handshake. Alternatively, assert on the error classification (`is_timeout`).
- **Suggested regression test:** Same test with a local blackhole helper, asserting that the error is a connect timeout within `[150ms, 2s]`.

### tests-09: Tests that need git, python3, node, ruby, a JDK, swift, curl or Chrome pass silently when the tool is missing

- **Severity:** P3
- **Status:** Verified
- **Component:** `crates/rigel-vcs/tests/{vcs,publish,merge}.rs`, `crates/rigel-codegen/tests/exec.rs`, `crates/rigel-integrations/tests/browser.rs`
- **Evidence:**
  - `vcs.rs:12-13 fn have_git()`, with `if !have_git()` returns in 13 + 6 + 6 = 25 tests.
  - `codegen/tests/exec.rs:197 fn have`, with 9 `eprintln!("skipping: ... not installed"); return;` sites (`:283-382`). Swift runs only where installed, and `python requests` only if pip-installed.
  - `browser.rs:97-99`: no Chrome means a pass.
  - CI runners do provide git, python3, node, ruby and java, so these mostly run in CI. The risk is local runs and runner image changes.
- **Impact:** A runner image change (for example dropping Ruby or JDK) silently removes codegen execution coverage, with a green result.
- **Suggested fix:** In CI (`CI=true`), turn "tool missing" into a failure, or keep an explicit allowlist of tools expected per OS.
- **Suggested regression test:** A CI step that greps test output for `skipping:` and fails if it finds any unexpected entry.

### tests-10: The testing docs are stale: "~1,024 tests", "CI currently disabled", "Live: not automated"

- **Severity:** P3
- **Status:** Verified
- **Component:** `docs/TESTING_STRATEGY.md:19-22,36,39`, `docs/PROJECT_AUDIT.md:180`
- **Evidence:**
  - `TESTING_STRATEGY.md:39`: "There are about 1,024 test functions". The actual count is ~4,030.
  - `TESTING_STRATEGY.md:20-21`: "...an experimental Windows build... but it is **currently disabled**". In fact `ci.yml` runs Windows as release-blocking (`ci.yml:62-87`) and was last changed 2026-12-13.
  - `TESTING_STRATEGY.md:36`: "Live ... not automated". The automated opt-in suites `e2e_services.rs`/`e2e_stack.rs` exist (but see tests-02).
  - `PROJECT_AUDIT.md:180`: "**CI is disabled.**" I did not query GitHub for the workflow's enabled state; the file is active.
- **Impact:** Contributors and auditors get a wrong picture of what is gated.
- **Suggested fix:** Regenerate the counts. State plainly which suites never run in CI.
- **Suggested regression test:** Not applicable.

### tests-11: The server container build is not exercised by CI, and `deploy/Dockerfile` pins Rust 1.93 below the workspace MSRV 1.97

- **Severity:** P2
- **Status:** Suspected (docker build not run)
- **Component:** `deploy/Dockerfile:2-5`, `Cargo.toml:9`, `crates/rigel-server/Cargo.toml:10`
- **Evidence:** The Dockerfile has `FROM rust:1.93-bookworm AS build` and `RUN cargo build --release -p rigel-server --locked`, while `Cargo.toml:9` sets `rust-version = "1.97"`, which rigel-server inherits (`rust-version.workspace = true`). Cargo refuses to build a package whose `rust-version` exceeds the toolchain. No workflow builds this image (`ci.yml` and `release.yml` have no docker build).
- **Impact:** The documented self-host path (`docker build -f deploy/Dockerfile`) likely fails at build time, and nothing would catch it.
- **Suggested fix:** Bump the base image to >= 1.97. Add a CI job that runs `docker build -f deploy/Dockerfile .` (combine with tests-01's Postgres job).
- **Suggested regression test:** A CI docker build plus `docker run ... rigel-server --version`, or `/healthz` against a Postgres service.

### tests-12: Process-environment mutation from parallel tests (`unsafe { set_var }`)

- **Severity:** P3
- **Status:** Suspected
- **Component:** `crates/rigel-mcp/tests/{mcp.rs:357,669,697, security.rs:34, common/mod.rs:101}`, `crates/rigel-cli/src/cmd_messaging.rs:904`
- **Evidence:** The SAFETY comments say "unique key per test" or "no other test reads this variable". The actual hazard in Rust 2024 / glibc is any concurrent `getenv` in another thread during `setenv`, and the test binaries run tests in parallel threads (ubuntu/macOS CI use `cargo test`). The engine and MCP read `RIGEL_SECRET_*`, proxy variables and others while serving.
- **Impact:** A rare, non-reproducible crash or corrupt read in CI on Linux.
- **Suggested fix:** Pass secrets through an injected env map or resolver in tests, or run these tests in their own process (nextest default, or `serial_test`).
- **Suggested regression test:** Not applicable (design change).

### tests-13: Weak negative assertions are pervasive: 507 `assert!(x.is_err())` with no error kind

- **Severity:** P4
- **Status:** Verified (counted); individual false-passes not shown
- **Component:** workspace. Clusters in `rigel-stream/src/registry.rs` (12), `desktop .../kafka/model.rs` (12), `rigel-app-core/tests/editor_format.rs` (11), `rigel-model/src/connection.rs` (10), `rigel-policy/src/matching.rs` (7).
- **Evidence:** Searching for `assert!([^;]*\.is_err\(\))` finds 507 hits. Examples include `rigel-plugin/src/manifest.rs:329-330`. Also redundant disjunctions: `rigel-spec/tests/spec.rs:331-333` (`html.contains("requests.get") || html.contains("requests.")`, where the first is subsumed by the second) and `rigel-server/tests/tenancy.rs:622-623` (404 or 400 accepted).
- **Impact:** A test passes when the input fails for an unrelated reason (for example a typo in the fixture), so validation regressions can hide.
- **Suggested fix:** For security-relevant validators (policy matching, plugin manifest capabilities, connection URLs), assert on the error variant or message.
- **Suggested regression test:** Not applicable.

## Where mutation testing (cargo-mutants) would pay off most

Not run. In priority order:

1. `rigel-mcp/src/redact.rs`, `rigel-engine/src/run_store.rs` (`mask`, `replace_secret`, `SHORT_SECRET_LEN`), `run_store/responses.rs` (`mask_text`, `mask_header`), `rigel-cli/src/cmd_secrets.rs` (`mask_result`, `mask_summary`). These are secret leaks, with several near-duplicate implementations.
2. `rigel-workspace/src/trust.rs` (`is_trusted` uses `starts_with`) and `rigel-cli/src/cmd_trust.rs::decide`. This is the gate for scripts and file reads.
3. `rigel-policy/src/{eval,matching,guard}.rs`. This is agent/network policy.
4. `rigel-server/src/rbac/*`, but only once tests-01 makes the integration tests run.
5. Exit code / result aggregation in the runner and testcore (`summary.success()`, baseline comparison in `run_store`), which is what CI users depend on.
6. Script sandbox limits in `rigel-script` (time/memory/`send` limits).

## Not covered / blocked

- No tests were executed (cargo forbidden by brief). Flakiness, actual pass/fail and the vacuous-pass counts are from static reading.
- GitHub-side workflow enabled/disabled state was not queried. Only the workflow files were read.
- The desktop e2e tests' fidelity to real rendering (gpui `TestAppContext`) was not assessed beyond reading the harness header.
- I did not audit each of the ~1,190 local-server tests for "asserting the mock rather than the product". A spot check of wiremock tests showed them asserting on Rigel's output and on server-received requests (for example `secrets_cli.rs:111 header(...).expect(1)`).
- `apps/spike-*` (no tests) and `third_party/` were excluded.
- Coverage percentage (llvm-cov) was not measured.
