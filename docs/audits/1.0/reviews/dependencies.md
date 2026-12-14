# 1.0 review: dependencies and maintainability

Reviewer: independent audit agent. Commit `326ba79c` (main). Date 2026-12-14.

## Scope covered

- `cargo deny check` (default features and `--all-features`): advisories, bans, licenses, sources.
- `cargo tree -d --workspace -e normal` (offline, from the lockfile) for duplicate versions;
  targeted `cargo tree -i` traces for crypto stacks, patched crates, LGPL crates.
- Root `Cargo.toml`: `[workspace.dependencies]`, `[patch.crates-io]`, profiles.
- `third_party/` (xattr, xz-core, gpui-component): diffed against the pristine crates.io
  sources in `~/.cargo/registry`.
- Every member manifest (`crates/*`, `apps/rigel-desktop`) for unused dependencies (grep of the
  crate identifier in `src/`, `tests/`, `benches/`, `examples/`), per-crate version pins,
  feature flags.
- `NOTICE`, `deny.toml`, release packaging (`packaging/scripts/build-tarball.sh`,
  `release.yml`), CI (`ci.yml`, `bench.yml`, `dependabot.yml`).
- `apps/spike-*`, `ARCHITECTURE.md` / `REQUIREMENTS.md` claims about lean baseline and size
  budgets, `docs/perf/budgets.{toml,md}`, size of `target/` and local binaries.

## Method

Read-only. No `cargo build/test/clippy`. Commands run: `cargo deny check`,
`cargo deny --all-features check`, `cargo tree --offline ...`, `diff -r` against registry
sources, grep/rg, `ls`/`du` on `target/`. A small Python script (in the session scratchpad,
not in the repo) listed manifest dependencies whose identifier does not occur in the crate's
sources; every hit was then re-checked by hand.

## Sound (checked, no finding)

- `cargo deny check`: `advisories ok, bans ok, licenses ok, sources ok`, also with
  `--all-features`. Only diagnostic: `warning[no-license-field]` for `syn-ext 0.5.1+deprecated`
  (build-time proc-macro dep of rustpython-derive-impl).
- No advisory ignore is stale (cargo-deny reports unmatched ignores; none were reported).
  The ignores are justified and traced: `rsa 0.9.10` only via `openidconnect` in rigel-server
  (rigel-engine uses `rsa 0.10.0`, which is the patched line for RUSTSEC-2023-0071);
  `rustls-webpki 0.102.8` only via `rumqttc 0.25.1`; `curve25519-dalek 4.1.3` only via
  `nkeys -> async-nats`. Each carries a 2027-01-31 re-check date.
- Sources: crates.io only, no git dependencies; `wildcards = "deny"`.
- `cargo-deny` runs in CI (`ci.yml:312-320`); Dependabot covers cargo and actions weekly.
- `[patch.crates-io]` entries are all used (no `[[patch.unused]]` in `Cargo.lock`).
  `xattr` diff is exactly the documented ENOATTR fix plus `uint32_t -> u32`; `xz-core` diff is
  exactly the documented one-line `.CRT$XIB -> .CRT$XCU` change; gpui-component diffs match
  the 7 items listed in `third_party/gpui-component/RIGEL-PATCHES.md` (the files touched are
  the ones it names).
- rustls with both `ring` and `aws-lc-rs` features: every rigel call site found uses
  `builder_with_provider(aws_lc_rs::default_provider())`, and `rigel-grpc/src/connect.rs:164`
  documents why; rigel-queues installs a default provider. No `ClientConfig::builder()` panic
  path found.
- Build profiles: `release` (thin LTO, cgu=1, strip), `local` (no LTO, cgu=16) for source
  installs, `dev` line-tables-only with no debuginfo for deps, opt-level 2 for
  cranelift/wasmtime/regalloc2 in dev. Reasonable and commented.
- CI builds `rigel-cli --no-default-features` (`ci.yml:265`), so the Python-off build is kept
  compiling.
- Licenses allowed in `deny.toml` are permissive or weak-copyleft (MPL-2.0) and compatible
  with Apache-2.0 distribution, apart from the LGPL exception (finding 01).

## Findings

### dependencies-01: Shipped binaries carry no third-party license notices; statically linked LGPL-3.0 `malachite` is still an open owner decision

- Severity: P1 (release blocker for a public 1.0 binary distribution: a licensing decision, not a code fix)
- Status: Verified (packaging contents and dependency path traced; no legal opinion given)
- Component: licensing / release packaging
- Evidence:
  - `deny.toml:66-69`: "OWNER DECISION NEEDED: the `malachite` big-integer crates are
    LGPL-3.0-only and are linked statically into rigel-cli / rigel-desktop through
    rustpython-vm (the `python` feature, on by default)". `docs/decisions/0012-python-scripting-on-rustpython.md:13`
    repeats "pending an owner decision".
  - `cargo tree -i malachite-nz`: `malachite-nz -> malachite-bigint -> rustpython-vm ->
    rigel-script`; `python` is default in `crates/rigel-cli/Cargo.toml` and
    `apps/rigel-desktop/Cargo.toml` (`default = ["python"]`).
  - `packaging/scripts/build-tarball.sh:12`: archives contain only
    `cp "$root/LICENSE" "$root/README.md"`: no `NOTICE`, no third-party license texts, no
    LGPL/GPL text. `.deb`/`.rpm` assets (`crates/rigel-cli/Cargo.toml` `[package.metadata.*]`)
    likewise ship only the binary, README and Rigel's LICENSE.
  - `NOTICE`: "Rust dependencies are listed in Cargo.lock; their licenses are checked with
    cargo-deny" — this is not an attribution. The ~700 (CLI) / ~970 (desktop) crates in the
    normal dependency graph include MIT/BSD/ISC crates whose licenses require the copyright
    notice to accompany binary distributions. The ten JS libraries embedded with
    `include_str!` (`crates/rigel-script/src/js.rs:272-317`) have license texts in
    `crates/rigel-script/vendor/licenses/` but those are not in any release artifact, and most
    minified bundles (e.g. `chai.js`, `moment.js`, `uuid.js`) have no license banner.
- Impact: Release binaries likely do not meet the notice requirements of MIT/BSD dependencies
  and of LGPL-3.0 §4 (prominent notice, copy of GPL+LGPL texts with the combined work). Also
  Rigel's own Apache-2.0 §4(d) NOTICE file is not shipped. A 1.0 tag would publish these
  artifacts widely.
- Suggested fix: Owner decides on malachite (keep and comply, or make `python` non-default /
  swap the bigint backend). Generate a third-party notice file at release time
  (`cargo about generate` or `cargo-bundle-licenses`) including the vendored JS licenses and
  the LGPL/GPL texts, ship it plus `NOTICE` in tarballs/zip/deb/rpm/msi/dmg, and expose it via
  `rigel --licenses` / an About screen.
- Suggested regression test: release-packaging CI step that unpacks each artifact and asserts
  `LICENSE`, `NOTICE` and `THIRD-PARTY-LICENSES*` are present and that the third-party file
  lists every crate in `cargo metadata` for that binary.

### dependencies-02: "Lean baseline" and "binary size budgets enforced" are not true: heavy modules are unconditional and no size budget exists

- Severity: P2
- Status: Verified
- Component: workspace features / performance budgets
- Evidence:
  - `REQUIREMENTS.md:18-19`: "Startup, idle memory and binary size budgets in
    `ARCHITECTURE.md` are enforced"; `REQUIREMENTS.md:28-33`: optional capabilities
    "(databases, messaging, browser automation, ...) are separate modules: compiled in behind
    cargo features or loaded as plugins".
  - The only real feature flag is `python` (`rigel-cli`, `rigel-desktop`, `rigel-script`).
    `crates/rigel-cli/Cargo.toml:40-48` and `apps/rigel-desktop/Cargo.toml:40-50` depend
    unconditionally on `rigel-stream` (rdkafka `cmake-build` + `ssl-vendored`),
    `rigel-messaging`, `rigel-db` (sqlx + tiberius + SQLite), `rigel-db-nosql` (mongodb),
    `rigel-integrations`, `rigel-plugin` (wasmtime + cranelift).
  - `ARCHITECTURE.md` "Performance budgets" (lines 105-119) has no binary-size row;
    `docs/perf/budgets.toml` (checked by `bench.yml`) has no size metric. Size is only
    described once in `docs/perf/budgets.md:184-225` ("88 MB stripped" CLI, "102 MB" desktop)
    with an unexecuted plan: "The gating was not done here".
  - Local artefacts: `target/local/rigel` 114,538,160 B, `target/local/rigel-desktop`
    132,038,720 B.
- Impact: Product claims ("lean baseline", "a lane that breaks a budget is not merged") are
  not backed by the build; every user and every contributor compiles Kafka/OpenSSL, wasmtime,
  MongoDB, SQL drivers and RustPython. Size can regress silently.
- Suggested fix: Either execute the gating plan in `docs/perf/budgets.md` (`plugins`, `kafka`,
  `mongodb`, `sql`, `messaging` features, default on for release if desired) or correct
  `REQUIREMENTS.md`. Add `cli_binary_stripped_mb` / `desktop_binary_stripped_mb` to
  `docs/perf/budgets.toml` and a size row to `ARCHITECTURE.md`.
- Suggested regression test: CI step after the release build that fails when the stripped
  binary exceeds the budget; a `cargo check -p rigel-cli --no-default-features` job that
  asserts (via `cargo tree -e normal`) that `rdkafka`, `wasmtime`, `mongodb` are absent.

### dependencies-03: gpui-component is now a growing fork with Rigel-only APIs, and its patch tests never run in CI

- Severity: P2
- Status: Verified
- Component: `third_party/gpui-component`, `[patch.crates-io]`
- Evidence:
  - `Cargo.toml:101-106` patches three crates; `third_party/gpui-component/RIGEL-PATCHES.md`
    lists 7 patches incl. a new module `src/layer.rs` and new public APIs
    (`InputState::text_bounds`, `is_masked`, `PROBE`). Diff vs crates.io 0.5.1 touches 19
    files. The desktop depends on them: `layer::deferred` 34 uses, `text_bounds` 1,
    `is_masked` 2, `PROBE` 1 in `apps/rigel-desktop/src`. "Drop this copy once upstream ships
    the fix" is no longer possible without upstreaming the API additions.
  - Workspace members are `["crates/*", "apps/rigel-desktop"]` (`Cargo.toml:3`); CI runs
    `cargo test --workspace` / `clippy --workspace` (`ci.yml:56-57,79-87`), which does not
    test path-patched non-members. The crash regression test
    `test_placeholder_lines_give_each_line_only_its_runs`
    (`third_party/gpui-component/src/input/element.rs:1672`) therefore never runs in CI.
  - gpui / gpui-component are exact-pinned (`=0.2.2`, `=0.5.1`); Dependabot cannot update
    path-patched crates, and `xz-core` is a pre-release (`0.1.0-rc.0`).
- Impact: Every gpui upgrade requires re-porting 7 patches by hand; fixes for two desktop
  crashes (GitHub #13, 2026-12-10 placeholder panic) are guarded by tests that do not run.
- Suggested fix: Add `cargo test --manifest-path third_party/gpui-component/Cargo.toml` (or
  `-p gpui-component`) to CI; upstream the patches (or move to a maintained git fork with
  a branch per upstream version); record an upgrade owner/date like the deny.toml re-checks.
  Add a `RIGEL-PATCHES.md` to `third_party/xattr` for parity.
- Suggested regression test: the CI job above; a script that diffs `third_party/*` against the
  registry source and fails if a changed file is not listed in `RIGEL-PATCHES.md`.

### dependencies-04: Unused dependencies in member manifests

- Severity: P3
- Status: Verified (identifier absent from all crate sources/tests; not compile-checked with cargo-machete/udeps, which are not installed)
- Component: crate manifests
- Evidence (identifier never referenced in the crate):
  - `crates/rigel-assure/Cargo.toml:26` `regex`
  - `crates/rigel-capture/Cargo.toml:15` `thiserror`
  - `crates/rigel-mcp/Cargo.toml:28` `thiserror`
  - `crates/rigel-stream/Cargo.toml:15` `thiserror`
  - `crates/rigel-import/Cargo.toml:16` `serde` (only `serde_json` used), `:22` `quick-xml`
  - `crates/rigel-cli/Cargo.toml:60` `quick-junit` (JUnit is produced in rigel-engine)
  - `crates/rigel-grpc/Cargo.toml:14` `tonic-prost` (crate uses its own `codec.rs`)
  - `crates/rigel-server/Cargo.toml:23` `tower` in `[dependencies]` (only used in `tests/`,
    already in dev-deps at `:55`)
  - dev-deps: `wiremock` in `crates/rigel-hubs/Cargo.toml:32` and `crates/rigel-runner/Cargo.toml:36`
- Impact: Extra compile time and graph weight; `tonic-prost` and `quick-junit` pull extra
  crates into builds that do not need them.
- Suggested fix: remove them; add `cargo machete` (fast, no build) to CI.
- Suggested regression test: `cargo machete` CI step (with an ignore list for intentional
  feature-activation deps such as `rustpython-host_env` in `rigel-script`).

### dependencies-05: Workspace dependency inconsistencies (own pins instead of `workspace = true`)

- Severity: P3
- Status: Verified
- Component: manifests
- Evidence:
  - `sha2 = "0.10"` in `crates/rigel-plugin/Cargo.toml:18` and `crates/rigel-server/Cargo.toml:35`
    while the workspace pins `sha2 = "0.11"`: `cargo tree -d` shows `sha2 v0.10.9` and
    `v0.11.3` both linked (also noted in `docs/perf/budgets.md:219`).
  - `axum` re-declared in `rigel-mcp:34`, `rigel-mock:14`, `rigel-server:21` (server with
    default features); `aws-lc-rs = "1"` in `rigel-capture:27`, `rigel-server:41`; `rustls`
    re-declared in `rigel-engine:18` and `rigel-grpc:20`; `memchr = "2"` in
    `apps/rigel-desktop/Cargo.toml:69`. All exist in `[workspace.dependencies]`.
  - `crates/rigel-server/Cargo.toml:25` declares its own `sqlx` with `tls-rustls`, which in
    sqlx 0.9.1 is `tls-rustls-ring-webpki` (registry `sqlx-0.9.1/Cargo.toml:221,230`), while the
    workspace uses `tls-rustls-aws-lc-rs`. A standalone `cargo build -p rigel-server` therefore
    uses ring + bundled webpki roots for Postgres TLS (Suspected behaviour difference vs the
    workspace build; not exercised).
  - `jsonwebtoken = { version = ">=10.3" ... }` (`rigel-server/Cargo.toml:54`): open upper
    bound, not caught by `wildcards = "deny"`.
  - Internal crates `rigel-hubs`, `rigel-runner`, `rigel-mock`, `rigel-secretscan`,
    `rigel-diag`, `rigel-db-nosql`, `rigel-testkit` are referenced by relative `path` instead
    of `[workspace.dependencies]`; `rigel-app-core` and `rigel-hubs` lack
    `rust-version.workspace = true`.
- Impact: Version drift and duplicate crates; MSRV not enforced on two crates; server TLS
  provider depends on what else is in the build.
- Suggested fix: move these to `workspace = true`; bump plugin/server to `sha2 0.11`; use
  `tls-rustls-aws-lc-rs` in rigel-server; bound jsonwebtoken (`"10"`).
- Suggested regression test: a CI grep that fails on `version =` in member manifests for any
  name present in `[workspace.dependencies]`; `cargo deny` with
  `[[bans.deny]] name = "sha2" ...` or a targeted `skip`-list once duplicates are reduced.

### dependencies-06: Three native crypto stacks and two CMake builds; duplicates are unmonitored

- Severity: P3
- Status: Verified
- Component: dependency graph / contributor build cost
- Evidence:
  - `aws-lc-sys` (via rustls, quinn, async-nats, capture, secrets, server), `ring 0.17.14`
    (via `rigel-grpc/Cargo.toml:20` `features = ["ring", "aws-lc-rs", "std"]`, tonic `tls-ring`,
    rcgen) and vendored OpenSSL 3 (`openssl-src v300.6.1` via `rdkafka-sys`,
    `crates/rigel-stream/Cargo.toml:24` `ssl-vendored`). `cmake` is a build dep of both
    `aws-lc-sys` and `rdkafka-sys`.
  - `deny.toml:84` `multiple-versions = "allow"`; `cargo tree -d` reports 125 crates in more
    than one version (e.g. `reqwest 0.12/0.13` via oauth2, `ropey 1.6.1/2.0.0-beta.1`,
    `syn 1/2/3`, `rand 0.8/0.9/0.10`, `getrandom 0.2/0.3/0.4`, `toml 0.8/1.2`).
  - `Cargo.lock` has 1,323 packages; `target/` is 21 GB locally (12 GB `target/local`,
    5 GB `target/debug`). `cargo test --workspace` compiles all of it (gpui, wasmtime,
    RustPython, librdkafka, OpenSSL, mongodb, sqlx, tiberius).
- Impact: Long first builds and high disk use for contributors; three TLS/crypto libraries to
  track for CVEs; native toolchain requirements (CMake, Perl/NASM on Windows) for any build.
- Suggested fix: drop `ring` from rigel-grpc (tonic `tls-aws-lc`), put rdkafka (and its vendored
  OpenSSL + CMake build) behind a `kafka` feature (see 02); switch
  `multiple-versions` to `warn` with a `skip` list so new duplicates surface in review.
- Suggested regression test: `cargo deny check bans` with `multiple-versions = "warn"` plus a
  `[[bans.deny]] name = "ring"` once removed.

### dependencies-07: `apps/spike-*` are dead, non-compiling code with unscanned lockfiles

- Severity: P3
- Status: Verified (spike-iced API mismatch); Suspected for spike-gpui/tauri build state
- Component: `apps/spike-gpui`, `apps/spike-iced`, `apps/spike-tauri`
- Evidence:
  - Each has its own `[workspace]` and `Cargo.lock` (851 / 543 / 500 packages), not workspace
    members, not built in CI, not covered by `cargo deny` or Dependabot (`directory: /` only).
  - `apps/spike-iced/src/main.rs:379` calls
    `http::prepare(&req, &view, &rigel_model::Auth::None, &vars, ".".as_ref())` synchronously
    with 5 args; `crates/rigel-engine/src/http.rs:363-370` is now `pub async fn prepare(...,
    base_dir: &Path, allow_outside_files: bool)`. The spike cannot compile against the path
    dependency.
  - `apps/spike-gpui/rust-toolchain.toml`: `channel = "nightly"`. Decision recorded
    (ARCHITECTURE.md "Decision: desktop UI framework = gpui (2026-12-02)").
- Impact: Confusing for contributors and AI agents (grep hits, stale APIs); GitHub dependency
  alerts may fire on the spike lockfiles.
- Suggested fix: delete `apps/spike-*` (history keeps them; `docs/spikes/*.md` already record
  results) or move to an archive branch/tag.
- Suggested regression test: none needed after deletion; otherwise a CI check that every
  `Cargo.toml` under `apps/` is a workspace member.

### dependencies-08: Architecture and agent docs describe a dependency/crate layout that no longer exists

- Severity: P3
- Status: Verified
- Component: `ARCHITECTURE.md`, `CLAUDE.md`
- Evidence: `ARCHITECTURE.md:40-47` marks `rigel-codegen`, `rigel-vcs`, `rigel-desktop`,
  `rigel-server` as "planned" (all exist under `crates/`/`apps/`) and lists `rigel-protocols`
  and `rigel-agent`, which do not exist; it omits ~20 real crates (rigel-db, rigel-stream,
  rigel-plugin, rigel-mcp, ...). `ARCHITECTURE.md:103` "Python (future): CPython compiled to
  WASI, run in wasmtime" vs actual RustPython (`rigel-script` `rustpython-vm`, ADR 0012).
  `ARCHITECTURE.md:135` "gpui preferred; spike to confirm" although the decision is made.
  `CLAUDE.md` "Layout" lists 5 of 32 crates.
- Impact: Contributors and agents (CLAUDE.md is the agent entry point) get a wrong map of the
  dependency graph; "No new dependencies ... declared in the root Cargo.toml" is already not
  followed (finding 05).
- Suggested fix: regenerate the crate table from `cargo metadata`; update the Python line.
- Suggested regression test: a docs check script that compares the crate table in
  `ARCHITECTURE.md` with `cargo metadata --no-deps` member names.

### dependencies-09: `deny.toml` comment drift and a deprecated, unlicensed build dependency

- Severity: P4
- Status: Verified
- Component: `deny.toml`
- Evidence: `deny.toml:13-15` the Marvin/RSA comment sits above the chrono ignore, and the
  TODO says "(sqlx 0.8 supports it)" while the workspace is on sqlx 0.9. cargo-deny warns
  `no-license-field` for `syn-ext 0.5.1+deprecated` (via `rustpython-derive-impl`, build-time).
- Impact: Minor confusion when re-checking ignores; an unlicensed crate is in the build graph
  (proc-macro, not linked into binaries).
- Suggested fix: reorder comments, fix the sqlx version; add a `[[licenses.clarify]]` for
  `syn-ext` after checking its upstream license, or track the rustpython upgrade that drops it.
- Suggested regression test: none.

## Not covered / blocked

- No build was run (per brief), so unused-dependency results are grep-based, not
  `cargo udeps`; spike-gpui/spike-tauri build state was not exercised.
- Release binary size of the actual CI artefacts (only local `target/local` and an older
  `target/release/rigel-desktop` were measured).
- Upstream status of gpui-component/xattr/xz-core fixes was not checked online (no network
  lookups made); judgement is based on the vendored notes and diffs.
- Legal interpretation of LGPL-3.0 obligations is for the owner/counsel; finding 01 states
  only what the artefacts contain.
- Platform-specific dependency trees (`--target all`) were not enumerated; Windows-only deps
  (`windows-sys`, `rustpython-host_env`) were only read in manifests.
