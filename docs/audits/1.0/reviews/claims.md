# 1.0 release audit: public claims registry

Reviewer dimension: public claims. Commit `326ba79c` (main). Date 2026-12-14. Read-only review
(no build or test run).

## Scope covered

- `README.md` (all 244 lines), `CHANGELOG.md`, `SECURITY.md`
- `site/src/introduction.md`, `site/src/getting-started/install.md` (other site pages sampled for
  subcommand names only)
- `docs/release/0.9.0-beta.3.md` (beta.1 and beta.2 not reviewed line by line)
- `docs/perf/budgets.md`, `docs/desktop.md` (benchmark section), `docs/ai.md` (benchmark section),
  `docs/code-signing-policy.md` (privacy section), `docs/environments.md`, `docs/testing-guide.md`
  (variables), `docs/PROJECT_AUDIT.md` (risks section), `docs/server.md` (header)
- ADRs 0016, 0019, 0030, 0037, 0041
- `examples/*/README.md` (command lines only)
- `scripts/install.sh`, `scripts/install.ps1` (flags and release resolution)
- `.github/workflows/ci.yml`, `.github/workflows/release.yml`, live GitHub state via `gh`
  (releases, latest CI run on `326ba79c`)

## Method

Pulled every factual claim (numbers, capabilities, versions, flags, platform support, privacy and
security statements) from the files above. Checked each against code (clap definitions,
`prelude.js`, model enums, install scripts), CI config, measurement files and the live GitHub
release and CI state. A claim is "Verified" when its code path or the external fact was traced
end to end; "Suspected" when only plausible from the code.

## Claims registry (summary)

| # | Claim | Source | Evidence | Status |
|---|---|---|---|---|
| 1 | "~160 ms cold start, 200 tabs in ~100 MB, a 50 MB response opens in ~150 ms" | README.md:27 | docs/desktop.md:272-282 (2026-12-02, early shell, best 2 of 3 runs; first run 263 ms / 245 ms); docs/perf/budgets.md:56-76 (2026-12-03: startup 246-415 ms, 50 MB shown 800 ms, only 50 tabs measured); 323 desktop commits since | Stale / contradicted by newest measurement (claims-01) |
| 2 | "3,200+ tests on Windows, macOS and Linux" | README.md:18 | 3,489 `#[test]`/`#[tokio::test]`/`#[gpui::test]` attributes (13 `#[ignore]`); ci.yml runs the workspace tests on ubuntu, macos, windows-2022; latest main run all green | Supported (static count) |
| 3 | "plus click-through UI tests" | README.md:18 | `apps/rigel-desktop/src/qa/` scenarios; desktop smoke job on 3 OSes | Supported |
| 4 | "Status: beta (0.9.0-beta.3)", release notes beta.3, `--version 0.9.0-beta.3` | README.md:17-21,89; site/src/introduction.md:13; site/src/getting-started/install.md:39; CHANGELOG.md:28; docs/release/0.9.0-beta.3.md:22 | `gh release list`: latest is v0.9.0-beta.2; no v0.9.0-beta.3 tag | Contradicted (claims-02) |
| 5 | "Self-hostable: rigel-server ..." | README.md:32,230; CHANGELOG.md:177 | ADR 0019 pauses the server and removes it from 1.0; SECURITY.md:139 "not safe to deploy"; PROJECT_AUDIT.md:50 "do not deploy"; no server artifact in release.yml | Contradicted (claims-03) |
| 6 | "Postman-compatible ... Postman scripts run unchanged" | README.md:5,29,213 | prelude.js: no `pm.response.cookies`; `pm.request.body` is raw-only; `set` never persists (ADR 0030) | Partially supported (claims-04) |
| 7 | "Secrets ... never written to disk" | README.md:30 | ADR 0037: encrypted per-project vault file on disk; Linux key-file fallback | Partially supported (claims-05) |
| 8 | "no telemetry" | README.md:6; site/src/introduction.md:5 | No telemetry code; but an automatic daily update check (updater.rs:22-24), disclosed only in docs/code-signing-policy.md:37-45 | Supported, incomplete disclosure (claims-06) |
| 9 | "AI-native: `rigel mcp` ... policy guardrails and secret masking ... up to 99% fewer tokens" | README.md:31 | Code exists (33 `#[tool]`s); docs/ai.md:410-418 benchmark measured with 8 tools; features.toml tags `ai.policy`, `ai.secrets`, `ai.compact` as release 2.0 while ADR 0041 brings `ai.mcp` back into 1.0 | Partially supported / stale (claims-09) |
| 10 | "every auth scheme" + list | README.md:6,58-59 | `Auth` enum rigel-model/src/lib.rs:241-269 has exactly the listed schemes; OAuth2 grants lib.rs:282-291; engine modules in crates/rigel-engine/src/auth/ | Supported (marketing "every" = Postman's set) |
| 11 | Protocols: HTTP, GraphQL, SOAP, gRPC, WS, SSE, Socket.IO, GQL subs, Kafka, Postgres/MySQL/MSSQL/SQLite/Mongo/Redis/DynamoDB, RabbitMQ/NATS/MQTT/SQS/SNS/PubSub/ServiceBus, S3, Loki, Jaeger/OTLP | README.md:38-47,65-67 | crates rigel-db (postgres/mysql/mssql/sqlite), rigel-db-nosql (mongo/dynamo/redis), rigel-messaging (amqp/mqtt/nats/smtp), rigel-queues (sqs/sns/pubsub/servicebus/redis), rigel-integrations (storage/observability), CLI subcommands exist | Supported (implementations exist; depth not exercised here) |
| 12 | "Export: Postman v2.1 (lossless round trip)" | README.md:63 | crates/rigel-import/tests/export.rs:18-36 tests Rigel -> Postman -> Rigel only; Postman collection variables go to environments (lib.rs:43-46) and are not re-exported | Partially supported (claims-10) |
| 13 | "Code generation: 22 targets" | README.md:64 | 22 `ti(` entries in crates/rigel-codegen/src/lib.rs | Supported |
| 14 | Every CLI command/flag in README "CLI" and "Quick start" sections | README.md:51,146-147,179-186 | `run -e --env-var -d -n --folder --bail -r --report-junit` (main.rs:217-259, Reporter enum main.rs:205-211); `export --format postman/har/postman-env` (cmd_export.rs:11-27); `codegen -t python-requests` (codegen lib.rs:125); `new --template crud-flow`, `--list-templates` (cmd_new.rs:19-34); clone/pull/status/push/repos/grpc/ws/sse/kafka/mcp all in `Command` | Supported |
| 15 | Install flags `--version --channel --cli-only --uninstall --from-source --deps --check --with-mcp --no-mcp`; PS `-Version -Channel -CliOnly -Uninstall -FromSource`; `RIGEL_VERSION`/`RIGEL_CHANNEL`; paths `~/Applications/Rigel.app`, `~/.local/bin`; SHA256SUMS check | README.md:84-117; site install.md | scripts/install.sh:35-67,203-215; install.ps1:36-45 | Supported |
| 16 | Example README commands (`protocol run/sign-step/verify/freeze`, `mcp install --client --project --write`, `run --capture --seed --no-quarantine`, `mock --port`) | examples/*/README.md | cmd_protocol.rs:29-84; cmd_mcp.rs:51-143; main.rs:300-330 | Supported |
| 17 | Scripts sandbox "64 MB memory cap and a 5 s timeout" | README.md:215 | crates/rigel-script/src/lib.rs:207-208; js.rs:77 | Supported |
| 18 | Response cap "512 MiB default" | SECURITY.md:90 | crates/rigel-engine/src/http.rs:1565 | Supported |
| 19 | Palette "Ctrl+K or Ctrl+Shift+P"; "Report a problem... attaches a redacted log" | README.md:20,141 | apps/rigel-desktop/src/actions.rs:142-143; app.rs:384; `rigel bug-report` | Supported |
| 20 | Windows "Release-blocking ... linted and tested in CI, desktop smoke-tested, MSI installed and uninstalled on every change" | README.md:132 | ci.yml:59-91 (windows-2022 clippy + nextest + doctests), 93-140 smoke (only Windows blocking), 142+ MSI smoke; all green on 326ba79c | Supported |
| 21 | Linux "Built and tested in CI" | README.md:131 | ci.yml:36-57 ubuntu-latest clippy + test | Supported |
| 22 | "ARM64 runs the x64 build until a native one ships"; system requirements list "Linux x64" only | README.md:132,134-136 | ci.yml:278-296 builds ARM64 (experimental, green); release ships aarch64 Linux and macOS packages | Partially accurate (claims-11) |
| 23 | "macOS 11+" | README.md:134 | packaging/macos/Info.plist:14 `LSMinimumSystemVersion 11.0`; no `MACOSX_DEPLOYMENT_TARGET` set for C deps | Unverifiable here |
| 24 | "MSRV 1.97" badge, "Rust 1.97+" | README.md:10,104 | Cargo.toml:9; ci.yml msrv job checks only rigel-cli/engine/model/script, not rigel-desktop | Partially supported (claims-12) |
| 25 | "Updates are signed, and a mismatched signature is refused" | site install.md:"Updates" | crates/rigel-update/src/keys.rs `RELEASE_KEYS` holds one key; release assets include `latest-beta.json.sig` | Supported |
| 26 | SECURITY.md threat model (gaps 3, 10, 11) | SECURITY.md:36,139,171,178 | Release workflow has run (beta.1, beta.2); `RELEASE_KEYS` non-empty; rigel-db and rigel-plugin built; defects.md:22-23 lists only 2 low server items open | Stale (claims-07) |
| 27 | PROJECT_AUDIT "CI is disabled", "Release workflow never run", "Windows has never been built" | docs/PROJECT_AUDIT.md:180-186 | `gh run list`: CI green on main incl. windows; 2 releases published | Stale (claims-08) |
| 28 | beta.3 known issue: Linux smoke test times out | docs/release/0.9.0-beta.3.md:113 | latest main run: `desktop smoke (ubuntu-latest): success` | Stale (minor, folded into claims-02) |
| 29 | Site: "Loki and Elasticsearch logs, Jaeger and Tempo traces", "JUnit and HTML reports" | site/src/introduction.md | crates/rigel-integrations/src/observability.rs mentions elasticsearch/opensearch/tempo; `Reporter::Html` main.rs:210 | Supported |
| 30 | CHANGELOG covers all releases | CHANGELOG.md | No `[0.9.0-beta.1]` section although v0.9.0-beta.1 is published | Minor gap (P4, not a separate finding) |

## Sound (checked, no issue found)

- Test count claim (3,489 test attributes) and three-OS CI coverage; latest main CI run all 14 jobs green.
- Auth scheme list matches the `Auth` enum exactly; OAuth 2.0 grants include client credentials,
  password, authorization code (PKCE default on), implicit and device code.
- Every README, site and example CLI subcommand and flag exists in clap (`rigel audit` in
  docs/defects.md is a server command, not a CLI one).
- Install script flags, env vars, install paths, SHA256SUMS verification (install.sh:203-215).
- Codegen 22 targets; export formats; template ids.
- Script sandbox limits; response size cap; palette shortcuts; Report a problem.
- No telemetry/analytics code (only the update checker and opt-in bug report).
- Protocol and backend list: an implementation module exists for every named system.

## Findings

### claims-01: README performance headline is stale and contradicted by the newest measurement

- Severity: P2
- Status: Verified (document trace; numbers not re-measured)
- Component: README / perf
- Evidence:
  - README.md:27: "~160 ms cold start, 200 tabs in ~100 MB, a 50 MB response opens in ~150 ms."
  - The only source is docs/desktop.md:272-282, a `--bench` run of the early desktop shell on
    2026-12-02 (added by commit 769b86ff "desktop: gpui app foundation"). The median comes from the
    best two of three runs; the first run was 263 ms startup and 245.8 ms for the 50 MB load. The README
    line comes from f73f5ef4 the same day.
  - docs/perf/budgets.md:56-76 (2026-12-03, a real 10k/50k project, under heavy machine load):
    startup to first frame 246-415 ms; a 50 MB response "Shown" in 800 ms (748 ms for one line); only
    50 tabs measured (79-169 MB). There is no 200-tab number on the current app.
  - docs/PROJECT_AUDIT.md:178-179 itself says the app "regressed against the spike (... 50 MB load
    +32 %, first cold start 263 ms)". There have been 323 commits under `apps/rigel-desktop` since
    2026-12-03.
  - The `--bench` "load_50mb" step builds the viewer from an in-memory document. It does not open a
    received response through the send path, so "a 50 MB response opens" also overstates what was
    measured.
- Impact: The first proof point in the README is not reproducible on the current build. The
  repository's own later measurement contradicts it, so a user or reviewer who checks will lose
  trust in the other claims.
- Suggested fix: re-run `--bench` and `PARTS=desktop scripts/bench-scale.sh` on an idle machine
  before 1.0 and quote those numbers with their date and machine. Until then, replace with:
  "**Fast** | Native GPU UI ([gpui](https://www.gpui.rs/)), no Electron. Opens a
  10,000-request project and draws its first frame in well under a second, and scrolls at
  display rate. Numbers, machine and method: [docs/perf/budgets.md](docs/perf/budgets.md)."
- Suggested regression test: a CI or release check (bench.yml) that writes the `--bench` JSON
  to an artifact, plus a docs lint that fails if README numbers differ from the latest
  `docs/perf/` results file by more than its tolerance.

### claims-02: Docs present 0.9.0-beta.3 as released, but it is not published; `--version 0.9.0-beta.3` fails

- Severity: P2
- Status: Verified (`gh release list -R manish59/rigel`: latest `v0.9.0-beta.2`; tags only beta.1
  and beta.2; install.sh logic traced)
- Component: README, site, release notes, CHANGELOG
- Evidence:
  - README.md:17 "Status: beta (0.9.0-beta.3)", README.md:21 links beta.3 notes, README.md:89
    `sh -s -- --version 0.9.0-beta.3`; site/src/getting-started/install.md:39 the same command;
    site/src/introduction.md:13 "Rigel is at version 0.9.0-beta.3".
  - CHANGELOG.md:28 `## [0.9.0-beta.3] - 2026-12-11`. docs/release/0.9.0-beta.3.md:22 "Already on
    beta.2? Use **Check for updates** in the app."
  - scripts/install.sh:202-205: with `--version 0.9.0-beta.3` it fetches
    `.../releases/download/v0.9.0-beta.3/SHA256SUMS` and exits with "release 0.9.0-beta.3 has no
    SHA256SUMS ... (no such release? try --from-source)".
  - The default one-line install resolves `/releases/latest` (install.sh:184-186) and installs
    beta.2, not the version the README names. "Check for updates" on beta.2 finds nothing.
  - docs/release/0.9.0-beta.3.md:113 "Known issues: the Linux desktop smoke test ... times out"
    is also stale: `desktop smoke (ubuntu-latest)` passed on 326ba79c.
- Impact: The documented pinned install command fails. Users who follow the release notes get
  beta.2 and features they cannot find (MCP install, validation protocols).
- Suggested fix: publish v0.9.0-beta.3 before 1.0, or until then change README.md:17-21 to
  "**Status: beta.** The latest release is 0.9.0-beta.2; `main` is heading for 0.9.0-beta.3
  ([draft notes](docs/release/0.9.0-beta.3.md))", use `--version 0.9.0-beta.2` in examples (or a
  `<version>` placeholder), mark CHANGELOG as `## [0.9.0-beta.3] - unreleased`, and drop the
  Linux smoke known issue.
- Suggested regression test: a CI docs check that every `--version X` / "version X" string in
  README and site matches a published tag (or `Cargo.toml` once tagged), and the release
  workflow fails if `CHANGELOG.md` has no section for the tag.

### claims-03: README and CHANGELOG advertise a self-hostable team server that is paused, unshipped and called unsafe to deploy

- Severity: P2
- Status: Verified (document and workflow trace; the server's own security was not reviewed here)
- Component: README, CHANGELOG, docs/server.md
- Evidence:
  - README.md:32 "**Self-hostable** | `rigel-server`: orgs, RBAC, OIDC SSO, API tokens and a
    tamper-evident audit log, on Postgres"; README.md:230 "Self-hosted team server";
    CHANGELOG.md:177 "Self-hosted team server: ...".
  - docs/decisions/0019-git-native-team-mode.md:1-5 "the team server is paused ... the server and
    enterprise rows leave the 1.0 scope".
  - SECURITY.md:139 "**The team server on `main` is not safe to deploy.**"; docs/PROJECT_AUDIT.md:50
    "**Deferred; do not deploy `main`'s version**".
  - docs/server.md:1-20 starts with "Run it" (`docker compose ... up`) and has no deferred or
    do-not-deploy warning.
  - .github/workflows/release.yml builds no server artifact or image.
  - The repository's sources also contradict each other: docs/defects.md:22-23 and
    PROJECT_AUDIT.md:194-197 say only two low-severity server items stay open.
- Impact: The README's headline table invites teams to deploy a component the project paused for
  1.0 and that its own security policy calls unsafe. That is a security-relevant expectation gap,
  and 1.0 scope is unclear.
- Suggested fix: remove the "Self-hostable" row from "Why Rigel". In the layout table, change
  README.md:230 to "`crates/rigel-server` | Team server (paused, not part of 1.0, see ADR 0019;
  do not deploy)". Add the same banner at the top of docs/server.md, and in CHANGELOG move the
  line under a "Not in this release" note. Then resolve SECURITY.md gap 3 against defects.md
  (see claims-07).
- Suggested regression test: a docs check that README's feature table only names features whose
  `docs/features.toml` rows are `release = "1.0"` and in scope.

### claims-04: "Postman scripts run unchanged" overstates `pm.*` compatibility

- Severity: P2
- Status: Verified (code read of the full `pm` object; not executed)
- Component: rigel-script / README
- Evidence:
  - README.md:213 "`pm` is kept so Postman scripts run unchanged"; README.md:29 "runs `pm.*`
    scripts"; CHANGELOG.md:13 "imported Postman collections run as they are".
  - `pm.response` (crates/rigel-script/src/prelude.js:483-605, `makeResponse`) has no `cookies`
    member. `pm.response.cookies.get('x')`, a common Postman idiom, throws a TypeError. Only
    `pm.cookies` (extras.js:305-318) exists.
  - `pm.request.body` (prelude.js:635-641) is always `mode: "raw"` with `raw`, `toString` and
    `update` only. `pm.request.body.urlencoded` and `.formdata` are undefined, so Postman scripts
    that iterate them throw.
  - `pm.environment.set`, `pm.collectionVariables.set` and `pm.globals.set` write run-only values
    that are never saved (prelude.js:734-736 `runScope`; ADR 0030:73-75; docs/environments.md:50-60).
    In Postman they update the environment. This is documented as intended, but the README does not
    mention it.
  - `pm.response.to.have.jsonBody(path)` splits on `.` only (prelude.js:557-560), so Postman/lodash
    paths like `items[0].id` fail.
  - No compatibility table exists in docs or the site (grep for "not supported" / "differences from
    postman" returns nothing).
- Impact: Imported Postman suites that use these APIs fail after import, against an explicit
  "unchanged" promise. Postman migration is the main way new users arrive.
- Suggested fix: change README.md:213 to "`rigel` and `pm` are the same object, so most Postman
  scripts run as they are. Differences: values set with `pm.environment.set` and the like last
  for the run only and are never saved; `pm.response.cookies` and form-mode `pm.request.body`
  are not available yet ([details](docs/testing-guide.md#postman-differences))". Add that
  section. Better still, implement `pm.response.cookies` and `body.urlencoded`/`formdata` before 1.0.
- Suggested regression test: a `rigel-script` test that runs a corpus of Postman-documented
  snippets (`pm.response.cookies.get`, `pm.request.body.urlencoded.each`,
  `pm.response.to.have.jsonBody("a[0].b")`) and asserts each either works or appears in the
  documented-differences list.

### claims-05: "Secrets ... never written to disk" is inaccurate

- Severity: P3
- Status: Verified
- Component: README / rigel-secrets
- Evidence: README.md:30 "Secrets are marked `secret = true`, never written to disk". ADR
  0037:16-28: every secret value is stored in `<secrets dir>/<project id>.vault`, encrypted with
  AES-256-GCM. On Windows the master key is a DPAPI-sealed file. On Linux without a keychain it
  "falls back to a 0600 key file" (keyring_backend.rs:28-40 `key_file_fallback_in_use`).
- Impact: A security-sensitive user may rely on a false absolute. In the Linux fallback the key
  and ciphertext sit side by side on disk.
- Suggested fix: "**Secret-safe** | Secret values never go into project files or git: they are
  kept encrypted in a per-user vault (key in the OS keychain), and masked in reports, the GUI
  and agent output."
- Suggested regression test: none needed beyond a docs review; optionally a test that the
  project directory contains no secret value after saving one (likely exists already).

### claims-06: "No telemetry" omits the automatic update check

- Severity: P3
- Status: Verified
- Component: README, site
- Evidence: README.md:6 and site/src/introduction.md:5 say "no telemetry". The claim holds: no
  analytics code exists. But apps/rigel-desktop/src/updater.rs:22-24 (`FIRST_CHECK` 30 s, `DAILY`)
  and crates/rigel-update/src/policy.rs:292 (`check_automatically: true`) make the desktop app
  contact GitHub automatically, with a User-Agent that names the version, OS and CPU. Only
  docs/code-signing-policy.md:37-45 discloses this.
- Impact: Privacy-minded users and air-gapped organizations see an unexpected outbound
  connection. SignPath's OSS policy expects this to be disclosed.
- Suggested fix: README.md:6 "No forced login, no telemetry (the only automatic network call
  is a daily update check you can turn off), no Electron, no paid edition."; same on the site intro.
- Suggested regression test: none (docs).

### claims-07: SECURITY.md threat model is stale (closed gaps listed as open, built features listed as unbuilt)

- Severity: P3
- Status: Verified
- Component: SECURITY.md
- Evidence:
  - SECURITY.md:36 "It reflects `main` on 2026-12-02".
  - SECURITY.md:171-177 gap 10: "the workflow has never run; no release key exists yet
    (`RELEASE_KEYS` is empty ...)". But two releases are published (`gh release list`) and
    crates/rigel-update/src/keys.rs has one key in `RELEASE_KEYS`.
  - SECURITY.md:178-181 gap 11: "Database connections ... plugins ... exist only as rules". But
    `crates/rigel-db` (postgres/mysql/mssql/sqlite, classify.rs) and `crates/rigel-plugin` (WASM
    runtime, manifest) are built and shipped.
  - SECURITY.md:139-142 gap 3: the takeover is "fixed only on the parked branch", which
    docs/defects.md:22-23 contradicts (only 2 low items open).
- Impact: Researchers and reviewers cannot trust the threat model. The database and plugin attack
  surfaces that now ship are listed as "not built", so their trust boundaries are not described.
- Suggested fix: re-date the model, close gap 10 (keep the "no manifest expiry" and "not
  OS-signed" points), replace gap 11 with real rows for `rigel.db` and WASM plugins (read-only
  default, capability grants), and reconcile gap 3 with defects.md.
- Suggested regression test: a docs check that SECURITY.md's "reflects main on" date is no older
  than N days at release tag time.

### claims-08: docs/PROJECT_AUDIT.md risk list is stale but is the file agents are told to read first

- Severity: P3
- Status: Verified (`gh run list` / `gh release list`)
- Component: docs/PROJECT_AUDIT.md
- Evidence: PROJECT_AUDIT.md:180-186 "**CI is disabled** ... Windows has never been built, and
  the MSRV and `cargo deny` jobs do not run" and "**Release workflow never run**". The latest main
  CI run (326ba79c) passed all 14 jobs, including Windows, MSRV and cargo-deny. v0.9.0-beta.1 and
  beta.2 are published by release.yml. Last edited 2026-12-03 (`git log`). CLAUDE.md "Read first"
  points agents to it.
- Impact: Contributors, and AI agents in particular, start from a wrong picture of project state.
- Suggested fix: update section 5 or add a dated "superseded by docs/audits/1.0/" banner.
- Suggested regression test: none (docs).

### claims-09: MCP/AI claims are inconsistent with the 1.0 scope, and the token benchmark is stale

- Severity: P3
- Status: Verified
- Component: README, docs/ai.md, docs/features.toml
- Evidence:
  - README.md:31 advertises `rigel mcp` "with policy guardrails and secret masking, using up to
    99% fewer tokens".
  - ADR 0016 moves AI/MCP to 2.0. ADR 0041 brings MCP back "for this feature only". features.toml
    then tags `ai.mcp` as 1.0 but `ai.policy`, `ai.secrets` and `ai.compact` (the three things the
    README row names) as `release = "2.0"` (features.toml:314-316).
  - docs/ai.md:418 "the eight tool definitions are 4,764 bytes (~1,200 tokens)", but the server now
    registers 33 `#[tool]` handlers (`rg -c '#\[tool\(' crates/rigel-mcp/src`). The fixed cost is
    several times larger, and small-call results (tasks 3 and 5, already negative) are worse.
  - The 99% figure is measured (docs/ai.md:410-415), so "up to" is supported for large responses.
- Impact: Users cannot tell whether the advertised guardrails are a supported 1.0 feature. The
  token-cost disclosure understates the per-session overhead.
- Suggested fix: decide the scope and retag the features.toml rows. If they stay in 1.0, update
  ADR 0016's status. Re-run `cargo test -p rigel-mcp --test benchmark` and update docs/ai.md:418
  with the real tool-definition size.
- Suggested regression test: have the benchmark test compute and assert the tool-definition
  byte count against the figure in docs/ai.md (or print it into the doc).

### claims-10: "Postman v2.1 (lossless round trip)" holds only for Rigel -> Postman -> Rigel

- Severity: P3
- Status: Verified
- Component: rigel-import / README
- Evidence: README.md:63. The round-trip test (crates/rigel-import/tests/export.rs:18-36) imports
  a Postman fixture, exports it and compares the *Rigel* collection. The `Imported.variables`
  field (crates/rigel-import/src/lib.rs:43-46) moves Postman collection variables into
  environments, and the Postman exporter does not write a top-level `variable` array (its only
  `"variable"` key is the URL path variables, export/postman.rs:651). Postman -> Rigel -> Postman
  therefore drops collection variables, and Postman-only fields Rigel does not model.
- Impact: Users who round-trip with Postman teammates lose collection variables silently.
- Suggested fix: "**Export:** Postman v2.1 (a Rigel collection survives export and re-import
  unchanged; Postman collection variables become environment values), HAR, OpenAPI, Insomnia,
  Bruno, cURL."
- Suggested regression test: Postman -> Rigel -> Postman test asserting collection variables
  are preserved, or a warning is emitted.

### claims-11: Platform/system-requirement text is imprecise about ARM

- Severity: P4
- Status: Suspected (the Windows 10 on ARM part rests on Microsoft's emulation support, not tested here)
- Component: README platform table
- Evidence: README.md:132 "ARM64 runs the x64 build until a native one ships". x64 emulation is
  available on Windows 11 on ARM only, not Windows 10 on ARM. README.md:134-136 lists only
  "Linux x64", but the v0.9.0-beta.2 release ships `aarch64-unknown-linux-gnu` tarballs,
  `.deb`/`.rpm`/AppImage and `aarch64-apple-darwin`. Linux aarch64 has no CI test job; it is only
  built in release.yml:60.
- Impact: Minor confusion for ARM users. The ARM Linux packages ship untested.
- Suggested fix: "Windows 11 on ARM runs the x64 build (Windows 10 on ARM is not supported).
  Linux x64 and arm64 (arm64 is built but not tested in CI)."
- Suggested regression test: add an ubuntu-24.04-arm `cargo test -p rigel-cli` job, or a smoke
  `--version` job.

### claims-12: MSRV 1.97 is checked only for four library/CLI crates

- Severity: P4
- Status: Verified (CI config)
- Component: CI / README badge
- Evidence: README.md:10 badge "MSRV 1.97", README.md:104 "Rust 1.97+". The ci.yml `msrv` job runs
  `cargo check --locked -p rigel-cli -p rigel-engine -p rigel-model -p rigel-script` only.
  rigel-desktop (gpui) and the server inherit `rust-version.workspace = true` but are never built
  on 1.97.
- Impact: A from-source desktop build on 1.97 may fail despite the badge.
- Suggested fix: add `-p rigel-desktop` to the MSRV job, or say "MSRV 1.97 for the CLI".
- Suggested regression test: the extended MSRV job itself.

## Not covered / blocked

- Numbers were not re-measured (no build allowed), so performance and test counts are static or
  document-based.
- Protocol and auth implementations were checked for existence, not depth (for example "gRPC all
  streaming modes", "OAuth 2.0 all grants" end to end, DB "read-only by default").
- Site pages other than the introduction and install pages were only scanned for subcommand names;
  docs/tutorials, docs/cli.md and the validation pages were not checked flag by flag.
- docs/release/0.9.0-beta.1.md and 0.9.0-beta.2.md were not reviewed line by line.
- "macOS 11+" (C dependencies' deployment target) and Windows "1809+" could not be verified
  without the target OS.
- The truth of the server-security statements (claims-03/07) belongs to the security reviewer;
  only the documents' consistency was checked here.
