# Project audit

A snapshot of where Rigel stands, written for a new contributor or a lead picking up the
project. Audited at `main` = `5fa2aa0` on **2026-12-02**. The sources of truth remain
[REQUIREMENTS.md](../REQUIREMENTS.md) (scope and product focus),
[ARCHITECTURE.md](../ARCHITECTURE.md) (design and budgets) and
[`docs/features.toml`](features.toml) (feature status; print it with
`python3 -I scripts/feature_report.py`). Decisions are recorded in [`decisions/`](decisions/).
Related: [TESTING_STRATEGY.md](TESTING_STRATEGY.md), [COMPETITIVE_ANALYSIS.md](COMPETITIVE_ANALYSIS.md),
the threat model in [SECURITY.md](../SECURITY.md#threat-model).

## 1. Architecture as built

`ARCHITECTURE.md` still shows the original plan (server + web UI + runner agents, a
`rigel-protocols` crate, a `rigel-agent`). What exists today is a Cargo workspace of 17
crates and one app (about 108k lines of Rust), with the server deferred
([ADR 0006](decisions/0006-defer-server-and-enterprise.md)).

```
                 rigel-model  (types + TOML on-disk format; no async, no network)
                      │
   rigel-script ──► rigel-engine ◄── rigel-secrets (OS keychain)
   (QuickJS pm.*)   (vars, templating, HTTP, net, auth, runner, send_one, SendGuard, GraphQL)
                      │
   ┌──────────────┬───┴──────────┬──────────────┬───────────────┐
 rigel-cli      rigel-mcp      rigel-desktop   (rigel-server, deferred)
 run/import/…   MCP server     gpui app
   │  uses: import, codegen, vcs, grpc, realtime, stream, mock, capture
   └─ desktop uses: app-core, workspace, vcs, import, codegen, secrets
```

| Crate / app | Lines | What it does |
|---|---|---|
| `crates/rigel-model` | 1.7k | Collection, folder, request, environment, settings types; TOML format; atomic writes (`src/fs.rs`) |
| `crates/rigel-script` | 1.9k | Language-neutral `ScriptInput`/`ScriptOutput` contract; QuickJS engine with `pm.*`, chai, `require` libraries, host calls (`src/js.rs`) |
| `crates/rigel-engine` | 14.7k | Variable scopes, minijinja templating (`template.rs`), HTTP over reqwest/rustls (`http.rs`), proxy/CA/mTLS (`net/`), 15+ auth schemes (`auth/`), collection runner (`runner.rs`), single-request pipeline and policy hook (`single.rs`), GraphQL introspection (`graphql.rs`) |
| `crates/rigel-import` | 9.1k | Importers (Postman, OpenAPI/Swagger, HAR, Insomnia, Bruno, cURL, Postman env) and exporters (Postman, HAR, OpenAPI) |
| `crates/rigel-codegen` | 2.8k | 22 code-snippet targets |
| `crates/rigel-grpc` | 2.0k | Dynamic gRPC client: reflection or `.proto`, all four call types |
| `crates/rigel-realtime` | 3.6k | WebSocket, SSE, Socket.IO v4, GraphQL subscriptions |
| `crates/rigel-stream` | 3.7k | Kafka (rdkafka) behind `trait StreamClient`, Schema Registry, MSK IAM |
| `crates/rigel-mcp` | 5.3k | `rigel mcp`: compact results, secret masking, `agent-policy.toml`, JSONL audit |
| `crates/rigel-capture` | 2.7k | SMTP, webhook and fake Twilio/SNS/FCM capture servers; `pm.mail/webhook/sms.waitFor` |
| `crates/rigel-mock` | 1.0k | Mock server: a collection's saved examples or an OpenAPI spec's examples (`Prefer`, request validation with 400 problem details), record mode (`rigel mock record`, redacted) |
| `crates/rigel-vcs` | 3.8k | Git (shells out to `git`), GitHub device-flow sign-in, repo browser, publish flow, request-level diff |
| `crates/rigel-workspace` | 2.0k | Parallel loader, binary workspace index, session restore, mmap response cache |
| `crates/rigel-app-core` | 11.7k | GUI-independent editor engine (rope, find/replace, highlight, fold, JSONPath) and view-model |
| `crates/rigel-secrets` | 0.3k | Keychain-backed secret store |
| `crates/rigel-cli` | 4.3k | `rigel` binary: `run`, `import`, `export`, `new`, `clone/pull/status/push/repos`, `grpc`, `ws`, `sse`, `kafka`, `codegen`, `mcp`, `mock`, `capture`; CLI/JSON/JUnit/Markdown/HTML reporters |
| `crates/rigel-server` | 6.4k | axum + Postgres: orgs, RBAC, tokens, OIDC, audit chain. **Deferred; do not deploy `main`'s version** (section 5) |
| `apps/rigel-desktop` | 31.2k | gpui 0.2.2 desktop app; panels under `src/panels/` |
| `apps/spike-*` | – | GUI spikes; not workspace members |

### How desktop, CLI and MCP share the engine

- **One per-request pipeline.** `rigel_engine::send_one` (`crates/rigel-engine/src/single.rs`)
  runs pre-request scripts (collection → folders → request), prepares and interpolates,
  applies auth, sends, retries on a 401 challenge, and runs test scripts. `Runner::run`
  (`runner.rs`) loops over it with iterations, data files and flow control.
- **Desktop:** `apps/rigel-desktop/src/exec.rs` calls `send_one` on a tokio runtime off the UI
  thread, building only the folder chain it needs (`exec::skeleton`) rather than loading the
  whole collection.
- **CLI:** `crates/rigel-cli/src/main.rs` builds `RunOptions` and calls `Runner::run`.
- **MCP:** `crates/rigel-mcp/src/server.rs` uses `Runner` for `run_collection` and the HTTP
  client directly for `run_request`, and installs a `SendGuard`
  (`rigel_engine::single::SendGuard`) so policy is checked before every send, redirect hop and
  `pm.sendRequest`.
- **Shared state:** `HttpClient` caches clients per network/TLS configuration and owns the
  cookie jar; the desktop shares its editable cookie jar with the engine (commit `08ca080`).

## 2. What works, what is partial, what is missing

Scorecard from `python3 -I scripts/feature_report.py` (240 features):

| | Count |
|---|---|
| Done | 116 (48 %) |
| Partial | 41 (17 %) |
| Todo | 83 (35 %) |
| Tested (automated) | 136 |
| Verified (tests + independent review, no open defects) | 73 (30 %) |
| Open review defects | 32 (snapshot; on 2026-12-03 the catalog shows 5, see `docs/defects.md`) |

**The catalog lags the code.** Merged but still `todo` in `features.toml`:
`capture.mail`, `capture.webhook`, `capture.sms` (commit `c065d36`, `crates/rigel-capture`),
and `api.mock`, `api.examples` (commit `d3ef293`, `crates/rigel-mock`, `panels/examples`).
The status markers in `REQUIREMENTS.md` (e.g. protocols, import, desktop shown as ⬜) and the
"Placeholder" list in `docs/desktop.md` (auth, headers, body, scripts panels now exist under
`apps/rigel-desktop/src/panels/request/`) are also out of date. Fixing these is lane-owner
work, not done here.

### Works (done and verified)

- **Request engine:** methods, params, headers, all body modes, redirects, timeouts, cookies,
  decompression, mTLS, custom CAs, variable scopes, secret values never written to project files.
  `crates/rigel-engine/src/{http.rs,net/,vars.rs}`.
- **Authorization:** 18 schemes verified, many against published vectors (Digest RFC 7616,
  SigV4, JWT, NTLM, Hawk, PKCE). `crates/rigel-engine/src/auth/`.
- **Import/export/codegen:** Postman, OpenAPI, HAR, Insomnia, Bruno, cURL in; Postman, HAR,
  OpenAPI out; 22 codegen targets. `crates/rigel-import`, `crates/rigel-codegen`.
- **Protocols:** gRPC, Socket.IO, SSE, GraphQL subscriptions and introspection, Kafka with
  Schema Registry.
- **Version control:** format, clone, pull summary, repos, ops, semantic diff.
- **AI:** `ai.mcp`, `ai.compact`, `ai.secrets`, `ai.benchmark`.

### Partial (41)

- **Engine:** `http.http2`, `http.proxy` (no PAC; 1 defect), `http.timing`, `vars.dynamic`,
  `auth.oauth1`.
- **Scripting:** `script.expect` (Chai BDD subset), `script.visualizer`.
- **Runner:** `run.ci` (GitHub Action exists in `integrations/github-action`; GitLab, Jenkins
  and Azure templates missing).
- **Kafka:** `proto.kafka-auth` (1 defect; no GSSAPI; MSK IAM from environment credentials only).
- **Desktop:** 29 `gui.*` features partial, e.g. session restore, history, console, runner UI,
  search, params/headers tables, find/replace, script editor, tests panel, response tabs,
  JSON folding, settings, zoom. `vars.keychain` partial.
- **AI:** `ai.observe` (1 defect), `ai.cli-json`.
- **Distribution:** `gui.installers`, `dist.linux`, `dist.macos`, `dist.windows`, `dist.cli`
  (packaging exists in `packaging/` and `.github/workflows/release.yml`; never run, unsigned).

### Missing (the end-to-end core)

Everything the product focus needs beyond capture and mocks is still `todo`:
- **Test core:** `test.hooks`, `test.eventually`, `test.fixtures`, `test.datagen`,
  `test.isolation`, `test.flaky`, `test.otp`, `test.parallel`, `test.send`, `test.code-first`.
- **Assertions and report:** `test.report`, `test.contract`, `test.mock-verify`,
  `test.messages`, `test.storage`, `test.observability`, `test.browser`, `test.generate`,
  `test.network`, `test.auth-security`.
- **Databases & plugins:** all 11 (`db.*`, `ext.plugins`).
- **Messaging:** MQTT, AMQP, NATS, Redis pub/sub, cloud queues, SOAP.
- **Other:** `vars.external-secrets`, API lifecycle (spec editor, lint, docs, flows, breaking
  changes), `gui.interceptor`, `gui.trace`, `vcs.merge`, `vcs.providers`, `vcs.pr`,
  `dist.update`, `dist.sbom`, Python scripting.

## 3. Established decisions

Recorded as ADRs in [`decisions/`](decisions/README.md):

| ADR | Decision |
|---|---|
| [0001](decisions/0001-gui-toolkit-gpui.md) | gpui (pinned `=0.2.2` / gpui-component `=0.5.1`) over Tauri and iced, chosen by benchmark |
| [0002](decisions/0002-toml-on-disk-format.md) | TOML, one file per request, `format = 1` |
| [0003](decisions/0003-quickjs-scripting.md) | QuickJS (`rquickjs`) with a `pm.*` prelude and a JSON contract |
| [0004](decisions/0004-apache-2-fully-open-source.md) | Apache-2.0, no paid edition, no required account or telemetry |
| [0005](decisions/0005-end-to-end-testing-focus.md) | End-to-end testing of full-stack apps is the product focus |
| [0006](decisions/0006-defer-server-and-enterprise.md) | Server and enterprise deferred |
| [0007](decisions/0007-github-sign-in-server-auth.md) | GitHub sign-in as default server auth (paused) |
| [0008](decisions/0008-aws-lc-rs-tls-provider.md) | rustls with aws-lc-rs; always `builder_with_provider` |
| [0009](decisions/0009-wasm-plugin-system.md) | WASM plugin system with declared capabilities and signed packages |

Working practices (from `docs/tasks/README.md` and `docs/handoffs/CURRENT_SESSION_HANDOFF.md`):
an Opus lead writes specs in `docs/tasks/`, Sonnet builders implement one lane each in a git
worktree, independent Opus reviews find defects, fixes go back to the builder, and the lead
updates `features.toml` after each merge.

## 4. Dependencies: redundant or risky

`Cargo.lock` has 1,085 packages; 114 crate names appear in more than one version. Most
duplicates are the Windows target crates (`windows-sys` ×4, `windows-*` ×3), `hashbrown` ×4,
`syn` 1/2/3, `rand` 0.8/0.9/0.10, `getrandom` ×3, `toml` 0.8/1. `deny.toml` sets
`multiple-versions = "allow"`, so nothing flags them.

| Issue | Detail | Suggested action |
|---|---|---|
| **Two rustls crypto providers** | `aws-lc-rs` is ours ([ADR 0008](decisions/0008-aws-lc-rs-tls-provider.md)); `ring 0.17` comes in through `gpui`'s `zed-reqwest`, `rigel-grpc` (its own `rustls` features include `ring`, and it enables `tonic`'s `tls-ring`), `reqwest 0.12` (via `openidconnect` → `oauth2`, server) and `sqlx` `tls-rustls` (server). Every rustls config must name its provider or it fails at runtime. | Drop `ring` from `rigel-grpc` (rustls `ring` feature, tonic `tls-ring` → `tls-aws-lc`); accept the gpui and server ones until those move. |
| **Third TLS stack** | `rdkafka-sys` builds librdkafka with `openssl-sys` (and needs CMake). It adds about 11 MB to the CLI (handoff). | Make Kafka a cargo feature or, later, a plugin. |
| **gpui / taffy / grid pin** | `gpui =0.2.2` fixes `taffy 0.9.0`, which requires `grid ^0.18`. `grid 0.18.0` has advisory GHSA-38c5-483c-4qqp (fixed in `grid 1.0.1`); Dependabot's update PRs for `grid` fail repeatedly (GitHub Actions runs on 2026-12-02). | Track a gpui upgrade that moves to a newer taffy; check whether Rigel layouts can reach `Grid::expand_rows`; add a documented `deny.toml` entry or exception meanwhile. |
| **Two reqwest versions** | `reqwest 0.13` (ours) and `0.12` (server's `oauth2`), plus `zed-reqwest 0.12` (gpui). | Resolves when `openidconnect` moves or the server is reworked. |
| **Heavy crates** | `gpui` + `gpui-component` (desktop; tree-sitter, fonts, chrono), `rdkafka`, `tonic`/`prost`, `sqlx` (server only), `aws-lc-sys` (C build). | Keep the CLI lean with cargo features; enforce binary-size budgets in CI (lane W). |
| **Unmaintained / ignored** | `chrono` (RUSTSEC-2026-0543) and `rsa 0.9` (RUSTSEC-2023-0071) ignored in `deny.toml`; both from the server. `chrono` also arrives via `gpui-component`, `quick-junit`, `rmcp`. | Migrate the server to `time` when it resumes. |
| **Exact pins** | `gpui =0.2.2`, `gpui-component =0.5.1` freeze an October 2025 snapshot with no upstream fixes. | Schedule a measured upgrade spike. |

## 5. Technical risks

1. **Desktop panels untested in a running app.** Wave 6 and 7 built most panels in parallel
   lanes. Their logic has unit tests (45 desktop source files contain tests), but no one
   has exercised them end to end in a real window; all `gui.shell` review defects are fixed since (`docs/defects.md`), and
   29 `gui.*` features are partial. The shipped app also regressed against the spike (idle
   CPU 1.2 %, RSS +22 %, 50 MB load +32 %, first cold start 263 ms).
2. **CI is disabled.** `.github/workflows/ci.yml` is `disabled_manually` on GitHub; commits
   are local-only by the owner's choice until every package builds. Gates run only on
   developer machines, Windows has never been built, and the MSRV and `cargo deny` jobs do
   not run.
3. **Release workflow never run.** `.github/workflows/release.yml` has no runs. Packages,
   signing (needs the owner's Apple and Windows certificates), Homebrew and winget files are
   untested.
4. **Flaky timing test.** `send_limit_and_deadline_apply`
   (`crates/rigel-engine/tests/script_host.rs`) asserts that a run with a 5 s delayed mock
   finishes in under 4 s with a 500 ms script timeout. It depends on wall-clock time and
   machine load and has been reported flaky when many agents build at once.
5. **Unmetered agent work.** Tokens are recorded for 36 build and review tasks (5.83M metered
   tokens), but all wave-6 lanes, fix lanes and the lead show "not metered"; real cost is
   unknown and the cost estimate in the scorecard is a lower bound.
6. **Server review findings are closed** (re-verified 2026-12-03: every F1-F16 and S1 F1-F14
   finding has a regression test and the whole `rigel-server` suite passes against Postgres 16).
   Two low-severity hardening items stay open: base images not pinned by digest (`srv.core`) and
   an unkeyed audit hash chain (`ent.audit`). The per-defect register is `docs/defects.md`.
7. **Catalog drift.** `features.toml`, `REQUIREMENTS.md` status markers and `docs/desktop.md`
   disagree with the code (section 2). Progress reports built on them are wrong in both
   directions.
8. **Performance budgets are not enforced.** The budgets in `ARCHITECTURE.md` say "enforced
   in CI", but benchmarks are `#[ignore]` tests and a `--bench` flag that nobody runs
   automatically (see [TESTING_STRATEGY.md](TESTING_STRATEGY.md#performance-budgets)).
9. **Untrusted collections.** Scripts run without a trust prompt, and request files can set a
   proxy or disable TLS verification (see SECURITY.md, open gaps 1–2).
10. **Merge fallout from parallel lanes.** Several "fix merge fallout" commits (`6529c1f`,
    `3d3bb86`, `55e5361`, `9b8da41`) show that struct additions break other crates' test
    literals; the add-only rules in `docs/tasks/wave6.md` reduce but do not remove this.

## 6. Recommended next steps

Aligned with the launch order in [`docs/tasks/wave8.md`](tasks/wave8.md):

0. **Housekeeping first (small, unblocks everything):**
   - update `features.toml` for the capture and mock lanes; refresh the status markers in
     `REQUIREMENTS.md` and the real/placeholder list in `docs/desktop.md`;
   - make `send_limit_and_deadline_apply` deterministic (paused tokio time or a larger
     margin) so the gates are trustworthy;
   - get the full gates green and re-enable CI (`gh workflow enable ci.yml`), then do one
     `workflow_dispatch` dry run of `release.yml`;
   - record tokens for every lane from now on.
1. **Finish wave 7.**
2. **P test core** (hooks, `pm.eventually`, fixtures, isolation, flaky, OTP) and the rest of
   **Q capture** (desktop Inbox window).
3. **N1/N2 database drivers** and **A/B messaging**.
4. **R e2e assertions + unified report** (including Playwright via subprocess and contract
   checks) and **N3 database UI + `pm.db`**.
5. **O plugin system**, then move Kafka (and its OpenSSL) behind a feature or plugin.
6. **I desktop polish** with a manual verification pass in a running app on macOS, Linux and
   Windows, plus re-measured budgets; **G**, **H**, **M** (signing, SBOM), **C**, **F**, **K**.
7. **S, T, U, V, W** as scheduled in wave 8 (test generation, parallel/code-first, infra
   checks, external secrets, benchmarks/SBOM). Lane W should turn the ignored benchmarks
   into CI-enforced budgets.
8. **Last:** D, E, J, L, Python scripting. The server and enterprise work waits for its own
   discussion ([ADR 0006](decisions/0006-defer-server-and-enterprise.md)).

## Could not verify in this audit

- Whether the full test suite passes right now (not run; docs-only change). The last
  recorded count is 602 passing in the handoff; there are now about 1,024 test functions.
- Whether `send_limit_and_deadline_apply` fails on a quiet machine.
- Release-binary sizes of the current CLI and desktop app.
- Whether any gpui code path calls the vulnerable `grid` function.
