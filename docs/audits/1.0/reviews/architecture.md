# Rigel 1.0 audit: architecture and ADRs

Reviewer dimension: architecture, ADRs, crate boundaries, cross-surface execution paths.
Commit audited: `326ba79c` (main). Read-only review; nothing was built or run except
`cargo metadata --no-deps --offline` and `cargo tree --offline` (no compilation).

## Scope covered

- `ARCHITECTURE.md`, `REQUIREMENTS.md`, `CLAUDE.md`, all 44 files in `docs/decisions/` (incl. the three `0014-*`).
- Crate graph from `cargo metadata` plus every `Cargo.toml` `[features]` section.
- End-to-end traces (file:line below): desktop HTTP send, CLI `rigel run`, desktop Runs/Runner/Load,
  streaming (WebSocket/SSE session), DB assertion (`pm.db`), MCP tool call, secret resolution,
  load test, validation evidence (protocol run), workspace persistence/recovery.
- Cross-cutting checks: duplicated execution setup, blocking I/O on async/UI threads, unbounded
  channels, timeouts/cancellation, module size, how real the crate boundaries are.

## Method

Read the docs as claims, then followed each claim into the code with `rg` and file reads. Where a
claim is about wiring (for example "every desktop send goes through the policy guard"), I listed
every place that builds the execution options (`RunOptions {` / `SendOptions`) and checked
which fields each one sets.

## Crate dependency graph (normal deps, internal only)

`rigel-cli` and `rigel-desktop` each depend on 28 internal crates. Every internal dependency is
non-optional: `cargo metadata` reports no `optional = true` internal dep anywhere, and the only
cargo feature in the binaries is `python`.

```mermaid
graph TD
  model[rigel-model]
  script[rigel-script] --> model
  secretscan[rigel-secretscan]
  engine[rigel-engine] --> model & script & secretscan
  appcore[rigel-app-core] --> engine
  secrets[rigel-secrets] --> engine
  db[rigel-db] --> engine & secrets
  queues[rigel-queues] --> engine
  dbnosql[rigel-db-nosql] --> db & queues
  stream[rigel-stream] --> model
  messaging[rigel-messaging]
  capture[rigel-capture] --> script
  integrations[rigel-integrations] --> engine & secrets
  hubs[rigel-hubs] --> db & dbnosql & queues & stream & messaging & integrations & secrets
  policy[rigel-policy] --> engine
  realtime[rigel-realtime] --> engine
  grpc[rigel-grpc]
  codegen[rigel-codegen] --> engine
  import[rigel-import] --> engine
  spec[rigel-spec] --> codegen & import
  workspace[rigel-workspace] --> model & secretscan
  assure[rigel-assure] --> hubs & policy & realtime & grpc & spec & workspace & secrets
  mcp[rigel-mcp] --> assure & hubs & policy & db & workspace
  mock[rigel-mock] --> import
  plugin[rigel-plugin] --> db & import
  runner[rigel-runner] --> engine & policy
  vcs[rigel-vcs] --> model
  server[rigel-server] --> secretscan
  update[rigel-update]
  diag[rigel-diag] --> secretscan
  cli[rigel-cli] --> mcp & assure & hubs & plugin & mock & vcs & update & diag & runner & capture & stream
  desktop[rigel-desktop] --> appcore & mcp & assure & hubs & plugin & mock & vcs & update & diag & capture & stream
```

Size (non-test and test lines of `src/**/*.rs`): `rigel-desktop` 171.0k (about 27k is
`#[cfg(test)]`, 350 files, 270 of which import gpui), `rigel-engine` 33.7k, `rigel-server` 21.4k
(paused, ADR 0019), `rigel-cli` 18.3k, `rigel-import` 15.9k, `rigel-mcp` 11.9k,
`rigel-app-core` 10.7k. The largest desktop file is `panels/database/mod.rs` (3,784 lines). No
single file is a god module, but the desktop crate as a whole holds behaviour that ADR 0001
assigns to `rigel-app-core` (see architecture-05).

## Verdict: modular or merely distributed?

**Modular at the engine, distributed at the edges.** The execution core is shared. Desktop
(`apps/rigel-desktop/src/exec.rs:492`), CLI (`crates/rigel-cli/src/cmd_send.rs:791`) and MCP all
send through `rigel_engine::send_one` / `Runner`. Validation evidence is built in one place
(`rigel-assure`) and used by the CLI, MCP and desktop. Scripts run off the async workers.

What is *not* shared is the **run-session assembly**: picking the policy, building the guard,
attaching the secret resolver, hubs, capture, integrations, trust and timeouts. That code is
written again at about 17 `RunOptions {` construction sites (CLI `main.rs:976`, `cmd_test.rs:238`,
`cmd_load.rs:280`; MCP `server.rs:3903`; assure `protocol.rs:1192`, `local.rs:50`; desktop
`runs/exec.rs:77`, `runner/model.rs:63`, `load/mod.rs:178`, `assure_ui.rs:374`, and others).
Each site sets a different subset of the safety fields. The most important drift is
architecture-01. There are also two policy loaders with different semantics (architecture-02).

## Sound (checked, no finding)

- **One engine.** Desktop single send, CLI send/run, MCP send/run, protocol runs and load tests
  all execute through `rigel_engine::{send_one, Runner}`.
- **Scripts off async workers.** `rigel_engine::single::run_script` uses `spawn_blocking`
  (`crates/rigel-engine/src/single.rs:1439`). Host calls (`pm.db`, `pm.messages`, `pm.vault`) use
  `Handle::block_on` from that blocking thread (`crates/rigel-hubs/src/db.rs:1090`,
  `single.rs:1717`), so they do not stall a tokio worker.
- **Desktop send threading.** `exec::spawn` runs `setup` and the `!Send` engine future on a
  blocking thread with `block_on`, and cancels with a oneshot `select!`
  (`apps/rigel-desktop/src/exec.rs:825-843`). JSON indexing runs in `spawn_blocking`
  (`exec.rs:556`). Stale completions are dropped through `inflight.finish(gen_)`
  (`app.rs:1916-1923`).
- **Desktop single send policy and secrets.** `send_env` → `send_safety` loads the effective
  policy and builds the guard and resolver (`panels/preview/env.rs:97-100`,
  `panels/safety/app.rs:77-102`). A policy load error blocks the send (`app.rs:1884-1889`).
- **Streaming is bounded.** The WebSocket/SSE session uses unbounded command and event channels
  (`panels/protocols/realtime/session.rs:34-36`), but the producer polls a ring log capped at
  32 MiB / 256 KiB per entry (`crates/rigel-realtime/src/log.rs:72-75`), and the UI log is a
  `LineLog::new(LOG_CAP)` (`panels/protocols/logpane.rs:60`).
- **Load test (ADR 0014-load).** Implementation matches the ADR: `HostGate` wraps the inner guard
  (`crates/rigel-engine/src/load/exec.rs:422-424`), workers use a current-thread runtime plus
  `LocalSet` (`load/exec.rs:607`), there is a stop-on-drop guard (`load/exec.rs:481`), and the
  desktop sets a per-request timeout (`panels/load/mod.rs:794`). The missing workspace policy is
  covered in architecture-01.
- **Validation evidence (ADR 0041).** One implementation, `rigel_assure::protocol::run_protocol`
  (`crates/rigel-assure/src/protocol.rs:986`): trust required (`:987`), planning and package
  writing in `spawn_blocking`, the policy hook passed to the guard and hubs (`:1173-1186`),
  production hubs read-only (`:1178-1184`), and `SHA256SUMS` plus a fingerprint
  (`:1332`, `:1387`). Desktop (`panels/requirements/protocol_ui.rs:334`), CLI
  (`cmd_protocol.rs:200`) and MCP (`server.rs:3394`) all pass a governance policy.
- **Default timeouts** on CLI (`main.rs:1069` `DEFAULT_REQUEST_TIMEOUT_MS`), MCP
  (`server.rs:1256`) and protocol runs (`protocol.rs:518`). There is a 30 s connect timeout
  everywhere (`http.rs:1567`).
- **Workspace persistence.** Request saves use `atomic_write` (temp file, `sync_all`, rename;
  `crates/rigel-model/src/fs.rs:257-275`). The session and index use `write_atomic`
  (`crates/rigel-workspace/src/util.rs:8-25`). A corrupt session file falls back to the default
  (`session.rs:224-230`). A bounded folder search (ADR 0025) is in `rigel-workspace/src/find.rs`
  (max depth 4, directory cap, cancel).
- **ADR 0008 (TLS).** aws-lc-rs is the explicit provider (`net/tls.rs:113`, `checks/tls.rs:296`).
  The process default is installed before redis TLS (`rigel-queues/src/redis_client.rs:158`) and
  before gRPC (`rigel-grpc/src/connect.rs:168`). ring and OpenSSL (via librdkafka) are still
  linked, as the ADR itself says.
- **ADR 0003 / 0012 (scripting).** QuickJS has a 64 MiB memory limit, a 5 s interrupt and 20
  sends (`crates/rigel-script/src/lib.rs:204-211`, `js.rs:77,87`). RustPython sits behind the
  `python` feature.
- **ADR 0037 (vault).** AES-256-GCM via aws-lc-rs (`crates/rigel-secrets/src/vault/mod.rs:33,684`).
- **ADR 0039 (HTTP/3).** quinn plus h3 with the aws-lc-rs provider (`rigel-engine/Cargo.toml:46-48`).
- **ADR 0040.** No `lettre` in `Cargo.lock`.
- **ADR 0006 → 0010, 0011 → 0039, 0026/0027/0036 → 0032/0038.** The supersession chains are
  recorded in the ADR headers.

## Findings

### architecture-01: Desktop collection runs, Runner and load tests skip the workspace policy and do not resolve secret references

- **Severity:** P1
- **Status:** Verified (code path traced; not executed)
- **Component:** `apps/rigel-desktop` (`panels/runs/exec.rs`, `panels/runner/*`, `panels/load/mod.rs`)
- **Evidence:**
  - ADR 0014-safety-window says "Every desktop send goes through the policy guard", and its own
    "Not done" section adds: "Runs started from the Runner and Runs windows are not yet guarded by
    the policy". That is still the case at 1.0:
  - `panels/runs/exec.rs:77-83` builds `RunOptions { base_dir, allowed_outside_files, trust, seed,
    contract, ..RunOptions::default() }`. No `guard` and no `secret_resolver` are set anywhere in
    the function (`:63-230`). The run executes at `:166-176`.
  - `panels/runner/model.rs:63-80` and `panels/load/mod.rs:178-182` likewise set neither field.
    `rg "guard" apps/rigel-desktop/src/panels/{runs,runner,load}` finds no wiring.
    `crates/rigel-engine/src/load/exec.rs:423-424` wraps `options.guard.take()`, which is `None`
    on the desktop, so only the load host gate applies.
  - With `secret_resolver == None` the runner skips reference resolution
    (`crates/rigel-engine/src/runner.rs:631`). A secret variable holding `vault://…` or
    `aws-sm://…` is therefore interpolated literally. `fill_run_secrets`
    (`panels/env/host.rs:51-72`) fills only the local vault and overlay values, not external
    references.
  - For comparison, the same project run with the CLI gets both: `crates/rigel-cli/src/main.rs:898`
    (`resolver_for`), `:911-936` (policy preflight plus guard), `:1017` (`guard:`). The desktop
    single send gets both too (`panels/preview/env.rs:97-100`).
- **Impact:** An org policy (`RIGEL_POLICY`, for example deny production hosts or deny methods)
  is enforced on desktop Send and on `rigel run`, but clicking Run collection, Runner or Load test
  in the desktop bypasses it entirely. That includes load traffic once the host confirmation is
  accepted. Secret references that resolve on Send are sent as the literal reference string in a
  desktop run, so auth fails. Because the masking list never learns the resolved values, results
  differ between Send and Run for the same request.
- **Suggested fix:** Build the desktop run options through the same `send_safety()` path as Send:
  set `opts.guard = safety.guard()` and `opts.secret_resolver = safety.resolver`, run
  `rigel_policy::Policy::run_findings` as a preflight (as `cmd_policy::preflight` does), and pass
  the guard into `Hubs::attach_run`. Better still, see architecture-03.
- **Suggested regression test:** A desktop e2e test with an org policy denying `127.0.0.1:<port>`
  (wiremock). Start a Runs job and a Runner job on a collection targeting it, and assert that zero
  requests reach the mock and the results carry the policy denial. A second test uses a fake
  `SecretResolver` and checks that the resolved value reaches the server in a Runs job.

### architecture-02: Two policy loaders with different trust and error semantics (desktop fails open on a broken collection policy)

- **Severity:** P2
- **Status:** Verified
- **Component:** `rigel-policy`, `rigel-cli`, `apps/rigel-desktop` (safety)
- **Evidence:**
  - ADR 0014-safety-window: "`rigel_policy::load_effective`, shared with the CLI" and "A policy
    that cannot be loaded stops the send". In fact the CLI does not use `load_effective`.
    `crates/rigel-cli/src/cmd_policy.rs:80-111` has its own loader: the collection's
    `.rigel/policy.toml` applies only with `--trust-policy-files`, `RIGEL_TRUST_POLICY_FILES` or an
    org opt-in, and a broken file is an error (`load_file(..)?` at `:101`).
  - The desktop uses `load_effective` (`panels/safety/policy.rs:46-48`). There the collection file
    applies when the *workspace is trusted* (`crates/rigel-policy/src/facts.rs:163`), and a broken
    collection file is only recorded as `note: "invalid: …"` with the send going ahead
    (`facts.rs:166-173`). `send_safety` uses only `loaded.policy` and never checks `sources`
    (`panels/safety/app.rs:85-93`).
- **Impact:** The same project and policy file give different enforcement on the CLI and the
  desktop. A typo in a team's restrictive `.rigel/policy.toml` makes `rigel run` fail closed while
  desktop Send silently runs with no collection rules.
- **Suggested fix:** Make `cmd_policy::load` a thin wrapper over `load_effective` with one
  trust-decision input. Make `send_safety` refuse when any source has `applied == false` because it
  is invalid. Update ADR 0014-safety to state the single rule.
- **Suggested regression test:** A unit test in `rigel-policy` asserting that an invalid
  collection file is a hard error (or a flagged refusal) through the shared API. A desktop test
  asserting that Send is refused when `.rigel/policy.toml` does not parse.

### architecture-03: Run-session assembly is duplicated across surfaces (about 17 hand-built `RunOptions`)

- **Severity:** P2
- **Status:** Verified (duplication); the drift it causes is shown by architecture-01 and architecture-02
- **Component:** `rigel-cli`, `rigel-mcp`, `rigel-assure`, `apps/rigel-desktop`, `rigel-runner`
- **Evidence:** `RunOptions {` is built by hand at `crates/rigel-cli/src/main.rs:976` (about 100
  lines of setup from `:897`), `cmd_test.rs:238`, `cmd_load.rs:280`, `cmd_mock.rs:332`,
  `crates/rigel-mcp/src/server.rs:3903`, `crates/rigel-assure/src/protocol.rs:1192`, `local.rs:50`,
  `crates/rigel-runner/src/exec.rs:352`, `crates/rigel-mock/src/record.rs:90`, and desktop
  `panels/runs/exec.rs:77`, `panels/runner/model.rs:63`, `panels/load/mod.rs:178`,
  `assure_ui.rs:374`, `panels/env/flow.rs:284`, `panels/traffic/mock.rs:114`. Hub inputs, the
  production flag, capture, integrations, the guard and the secret resolver are wired differently
  at each site. For example `rigel_assure::local::LocalRun::run` passes `guard: None` to the hubs
  and the runner (`crates/rigel-assure/src/local.rs:37-62`), while the protocol run passes the
  policy. `rigel-app-core` (described as "Framework-independent desktop app logic") contains only
  `editor` and `state` and is not used by the CLI or MCP.
- **Impact:** Every new safety feature must be added N times, and missed sites fail open
  (architecture-01). This is the main reason the system is distributed rather than modular at
  its edges.
- **Suggested fix:** Add a `RunSession` builder (in `rigel-hubs` or a small new crate above it)
  that takes root, environment, trust, policy sources, approvals and surface kind, and returns
  `RunOptions` plus hub handles plus a close guard. CLI, MCP, assure and desktop call it and set
  only surface-specific fields.
- **Suggested regression test:** A table test that builds a session for each surface kind from the
  same fixture project with a policy and a `vault://` variable, and asserts that `guard.is_some()`
  and `secret_resolver.is_some()` hold for all of them.

### architecture-04: The lean-baseline and binary-size claims do not hold: every module is compiled in, and there is no size budget

- **Severity:** P2
- **Status:** Verified
- **Component:** workspace / `REQUIREMENTS.md` / ADR 0009 / ADR 0010
- **Evidence:** REQUIREMENTS "Desktop first, lean baseline": optional capabilities are "compiled
  in behind cargo features or loaded as plugins". REQUIREMENTS also says "Startup time, idle
  memory and binary size budgets in `ARCHITECTURE.md` are enforced". ADR 0009: wasmtime "must load
  lazily". In practice `cargo metadata` shows no optional internal dependency, and the only
  feature in `apps/rigel-desktop/Cargo.toml` and `crates/rigel-cli/Cargo.toml` is `python`.
  `Cargo.lock` carries wasmtime plus cranelift, rdkafka plus OpenSSL, mongodb, tiberius, sqlx,
  redis, lapin, rumqttc, async-nats, tonic, git2, quinn/h3 and RustPython, all linked into both
  binaries (1,323 packages). `ARCHITECTURE.md` has no binary-size row in "Performance budgets".
  A stale local `target/release/rigel-desktop` (built Dec 9) is 116.9 MB.
- **Impact:** The stated product rule cannot be checked, and it is not true for 1.0. Build time,
  attack surface and the three TLS/crypto stacks (ADR 0008) are carried by every user.
- **Suggested fix:** Either change REQUIREMENTS and ADR 0010 to describe what ships (everything
  compiled in) and add a measured binary-size budget, or put the heavy integrations (kafka, nosql,
  plugin/wasmtime, vcs) behind default-on cargo features so a lean build exists and is CI-checked.
- **Suggested regression test:** A CI job recording `rigel` and `rigel-desktop` release sizes
  against a budget, and a `cargo check --no-default-features` job if features are introduced.

### architecture-05: ADR 0001's "thin UI, behaviour in rigel-app-core" condition is not met

- **Severity:** P3
- **Status:** Verified
- **Component:** `apps/rigel-desktop`, `rigel-app-core`
- **Evidence:** ARCHITECTURE "Decision: desktop UI framework = gpui" says: "keep behaviour in
  `rigel-app-core` so the UI layer stays thin and replaceable". `rigel-app-core` is 10.7k lines
  (`editor`, `state`). The desktop holds about 144k non-test lines, including execution
  orchestration (`exec.rs` 1,265 lines, `panels/runs/exec.rs`, `panels/load/mod.rs`), policy
  loading (`panels/safety/policy.rs`), the database model (`panels/database/model.rs` 1,425 lines)
  and secret filling (`panels/env/host.rs`). 270 of 350 files import gpui.
- **Impact:** The logic cannot be tested or reused without gpui, and it duplicates CLI and MCP
  logic (architecture-03). A future toolkit change would mean a rewrite.
- **Suggested fix:** Record in ADR 0001 that the condition is relaxed, or move the non-UI
  orchestration (run session, safety, secret filling) into a shared crate as part of
  architecture-03.
- **Suggested regression test:** None directly. Track it with a crate-level test that the shared
  run-session crate does not depend on gpui.

### architecture-06: The ADR set contradicts itself and the project's top-level guidance about 1.0 scope

- **Severity:** P3
- **Status:** Verified
- **Component:** `docs/decisions/`, `REQUIREMENTS.md`, `CLAUDE.md`
- **Evidence:**
  - ADR 0010 (server and enterprise in scope) is still "accepted", and the index lists it as plain
    "accepted". ADR 0019 says it "Supersedes ADR 0010 for now … server and enterprise rows leave
    the 1.0 scope". REQUIREMENTS still says "Server and enterprise are in scope". `CLAUDE.md` says
    "Nothing is deferred: server and enterprise … (ADR 0010)". ADR 0028 is "deferred" and
    ADR 0016 moves AI to 2.0.
  - ADR 0016 is "accepted" with no supersession note, but ADR 0041 "Supersedes, in part: 0016",
    and MCP (`rigel-mcp`) is linked into both the CLI and the desktop
    (`panels/app_settings/assistants.rs:11`).
  - Three ADRs are numbered 0014 (`load-testing-on-the-send-path`, `proxy-interceptor-without-mitm`,
    `safety-window`). Six ADRs are missing from `docs/decisions/README.md`: 0012, 0014-load,
    0014-safety, 0031, 0035, 0041.
  - The `deploy/Dockerfile` builds `rigel-server` although ADR 0019 pauses the server.
- **Impact:** Contributors and the AI agents that `CLAUDE.md` targets get contradictory scope
  rules. The "release blocker" judgement depends on which file is read.
- **Suggested fix:** Mark 0010 "superseded in part by 0019" and 0016 "superseded in part by 0041".
  Renumber two of the 0014s (or suffix them 0014a/b) and complete the index. Update the
  REQUIREMENTS "Product focus" bullet and the `CLAUDE.md` "Nothing is deferred" line.
- **Suggested regression test:** A CI script asserting unique ADR numbers, that every ADR file is
  in the index, and that the index status matches the file's Status line.

### architecture-07: ADR 0030's removal of the in-app git screens was not carried out

- **Severity:** P3
- **Status:** Verified
- **Component:** `apps/rigel-desktop/src/panels/{git,github,vcs}`, `rigel-vcs`
- **Evidence:** ADR 0030 §5: "Rigel removes its in-app git screens: the Git panel (`panels/git`),
  the VCS window (`panels/vcs`), Propose change and the GitHub clone browser (`panels/github`)".
  All three directories still exist (about 5.6k lines). The VCS window is reachable from the
  palette (`palette.rs:241,246`), the sidebar context menu "Show changes" (`chrome.rs:129,1045`)
  and `RIGEL_OPEN_TOOL=vcs` (`render.rs:754`). It commits staged files through `git commit`
  (`crates/rigel-vcs/src/stage.rs:129-141`; `panels/vcs/mod.rs:454-468`). `app.rs:343-351` still
  holds `git_panel`, `gh_signin` and `gh_repos`.
- **Impact:** The ADR record says these features are gone, but they ship and need maintenance,
  QA and a security review (credentials, clone URLs, commits that rely only on a hook for the
  secret check).
- **Suggested fix:** Either remove them as decided, or amend ADR 0030 to say what stays and why.
- **Suggested regression test:** If removal is kept, a test that the palette has no VCS commands.
  Otherwise, a test that a VCS-window commit containing a plaintext secret is refused even when
  no pre-commit hook is installed.

### architecture-08: ARCHITECTURE.md and REQUIREMENTS.md describe a much earlier system

- **Severity:** P3
- **Status:** Verified
- **Component:** `ARCHITECTURE.md`, `REQUIREMENTS.md`
- **Evidence:** The ARCHITECTURE crate table lists `rigel-desktop`, `rigel-vcs`, `rigel-codegen` and
  `rigel-server` as "planned", lists `rigel-protocols` and `rigel-agent` (neither exists), and
  omits 23 real crates. "Python (future): CPython compiled to WASI, run in wasmtime" contradicts
  ADR 0012 (RustPython, shipped behind `python`). The system overview puts the server at the
  centre although it is paused (ADR 0019). REQUIREMENTS marks WebSocket, SSE, gRPC, databases,
  the WASM plugin system, the desktop app and OpenAPI import as ⬜ planned, and all of them exist.
  ADR 0009 says "accepted, not built" but `crates/rigel-plugin` is a wasmtime component host
  (`src/lib.rs:1-7`). The ed25519 signing the ADR requires is not implemented (sha256 pin only;
  `docs/plugins.md:142`).
- **Impact:** The documents `CLAUDE.md` names as "sources of truth" mislead reviewers and agents.
  The plugin trust model is weaker than the ADR states.
- **Suggested fix:** Regenerate the crate table from `cargo metadata`, drop or mark the
  speculative sections, sync the REQUIREMENTS status with `docs/features.toml`, and set ADR 0009 to
  "built; signing not done".
- **Suggested regression test:** A script check that every `crates/*` directory appears in the
  ARCHITECTURE crate table.

### architecture-09: The security-sensitive AWS SigV4 signer is written four times

- **Severity:** P3
- **Status:** Verified
- **Component:** `rigel-engine`, `rigel-queues`, `rigel-stream`, `rigel-server`
- **Evidence:** There are separate signing-key derivations (`"AWS4{secret}"` HMAC chain) in
  `crates/rigel-engine/src/auth/sigv4.rs`, `crates/rigel-queues/src/aws.rs:139-142`,
  `crates/rigel-stream/src/msk_iam.rs:77-81` and `crates/rigel-server/src/audit/sinks/mac.rs:77-90`.
  `rigel-db-nosql` and `rigel-integrations` reuse the `rigel-queues` one. On the same theme:
  `rigel-db` depends on the 33.7k-line `rigel-engine` only for `vars::interpolate`
  (`crates/rigel-db/src/config.rs:264,344`), which makes the engine a hub that almost every crate
  rebuilds against. There are also four atomic-write helpers (`rigel-model/src/fs.rs:257`,
  `rigel-workspace/src/util.rs:8`, `rigel-assure/src/protocol.rs:1296`,
  `rigel-secrets/src/vault/mod.rs:818`) and a non-fsync variant in `session_ui.rs:72-82`.
- **Impact:** A canonicalisation or credential-scoping fix must be made four times, and the copies
  are not all tested against the AWS test suite. The crate boundaries are partly nominal.
- **Suggested fix:** Move SigV4 into one small crate (or `rigel-model`-level utility) used by all
  four. Move `interpolate` below the engine.
- **Suggested regression test:** Run the AWS SigV4 test-suite vectors (already used for the engine)
  against the shared signer.

### architecture-10: Synchronous disk I/O on the UI thread in Send and Save

- **Severity:** P3
- **Status:** Suspected (code read; latency not measured)
- **Component:** `apps/rigel-desktop` (`app.rs`, `panels/safety/app.rs`)
- **Evidence:** ARCHITECTURE "UI rules": "all I/O and scripts run off the UI thread". However,
  `AppView::send` calls `send_env` → `send_safety` → `rigel_policy::load_effective`, which reads
  and parses policy files synchronously inside the gpui `Context`
  (`panels/safety/app.rs:85`, `crates/rigel-policy/src/facts.rs:138-180`). `save_tab` calls
  `rigel_model::fs::save_request` → `atomic_write` with `sync_all` on the UI thread
  (`app.rs:2119`, `fs.rs:266-269`). Autosave reaches the same path every 2 s pause
  (`autosave.rs:17`).
- **Impact:** A frame hitch on slow or network file systems (fsync can take tens to hundreds of
  ms), which works against the 16 ms tab-switch and frame budgets. This is small on a local SSD.
- **Suggested fix:** Cache the effective policy (invalidate on file mtime) and move the save into
  `background_executor`, completing `mark_saved` on return.
- **Suggested regression test:** A bench in `bench.rs` that times `send()` and `save_tab()` on the
  UI thread with an artificially slow `Fs`/policy path.

### architecture-11: Desktop Runs window has no default request timeout

- **Severity:** P4
- **Status:** Verified (path); impact limited because the run can be cancelled by hand
- **Component:** `apps/rigel-desktop/src/panels/runs/exec.rs`
- **Evidence:** `HttpClient::new(job.config.timeout_ms.map(Duration::from_millis))`
  (`runs/exec.rs:165`). With no `timeout_ms` in the saved config and none on the request, the
  engine awaits with no deadline (`crates/rigel-engine/src/http.rs:1271-1274,1524-1528`). The CLI
  defaults `DEFAULT_REQUEST_TIMEOUT_MS` (`main.rs:1069`) and MCP `cfg.request_timeout`.
- **Impact:** A server that accepts and never answers hangs a desktop run until the user presses
  Stop. Unattended desktop runs behave differently from `rigel run`.
- **Suggested fix:** Apply the same default as the CLI (or the app's request preference) when the
  config sets none.
- **Suggested regression test:** A desktop runs test against a TCP listener that never replies,
  asserting the run finishes with a timeout error.

## Per-ADR summary

| ADR | Implementation matches? | Notes |
|---|---|---|
| 0001 gpui | Yes (gpui); the thin-UI condition does not hold | architecture-05 |
| 0002 TOML per request | Yes | `rigel-model/src/fs.rs` |
| 0003 QuickJS | Yes | limits verified |
| 0004 Apache-2.0 | Not audited in depth | other reviewer |
| 0005 E2E focus | Yes | |
| 0006 | Superseded by 0010 | consistent |
| 0007 GitHub server login | Paused with server | |
| 0008 aws-lc-rs | Yes; ring and OpenSSL still linked, as stated | |
| 0009 WASM plugins | Built (status stale); signing missing | architecture-08 |
| 0010 server in scope | Effectively superseded by 0019, not marked | architecture-06 |
| 0011 | Superseded by 0039 | consistent |
| 0012 RustPython | Yes, behind `python` | ARCHITECTURE contradicts it |
| 0013 saved runs/history | Yes (`rigel-engine/src/run_store`) | |
| 0014 load | Yes; desktop has no workspace policy | architecture-01 |
| 0014 proxy | Not traced | |
| 0014 safety | Partly: single send only; loader not shared | architecture-01, architecture-02 |
| 0015 CDP browser | Not traced | |
| 0016 AI → 2.0 | Superseded in part by 0041, not marked | architecture-06 |
| 0017 testenv | Not traced | |
| 0018 auto-update | Not traced (other reviewer) | |
| 0019 git-native, server paused | Server code and Dockerfile remain | architecture-06 |
| 0020, 0021 | Not traced | |
| 0022–0027, 0032, 0036, 0038 | Supersession chain recorded | |
| 0028 | Deferred | |
| 0029, 0033, 0035, 0042 | Not traced in depth | |
| 0030 | Git-screen removal not done | architecture-07 |
| 0031, 0034 | Proposed | |
| 0037 vault | Yes (AES-256-GCM, aws-lc-rs) | |
| 0039 HTTP/3 | Yes (quinn/h3) | |
| 0040 SMTP | Yes (no lettre) | |
| 0041 validation | Yes; shared `rigel-assure` | sound |

## Not covered / blocked

- Nothing was compiled or executed (build lock owned by the baseline run). Every "Verified" means
  traced in source, not reproduced at runtime.
- The MCP tool-call path was traced only through `server.rs` run/send setup (`:2822`, `:3896-3990`),
  not the transport, elicitation or audit internals.
- Not traced: ADR 0014-proxy, 0015, 0017, 0018, 0020, 0021, 0029, 0033, 0035, 0042;
  `rigel-server` and `rigel-runner` internals; packaging and CI enforcement of the performance
  budgets.
- No measurement of UI-thread stalls (architecture-10) or binary size at this commit (the
  116.9 MB figure is from a stale Dec 9 build).
