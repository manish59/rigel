# Rigel: session handoff

Read this first when starting a new session. Then read `CLAUDE.md`, `ARCHITECTURE.md`,
`docs/desktop.md` and `docs/tasks/README.md`. Print the scorecard with
`python3 -I scripts/feature_report.py`.

Last updated: 2026-12-02.

## 0. First thing in the new session: launch wave 6 (12 agents in parallel)

The user wants **more parallelism** ("you are not running enough agents"). Right after
reading this file:
1. Merge the release-packaging branch if it reported (section 1, "In flight").
2. Write `docs/tasks/wave6.md` with one lane per agent below. Each lane lists its owned
   files and its contract, and asks for tests.
3. Launch all 12 Sonnet worktree agents **in one message**.
4. While they run, launch the Opus reviews (section 4, item 2) in parallel as well.

| # | Lane | Owns |
|---|---|---|
| 1 | Integration fixes + single-request engine API (section 4, item 3) | `rigel-engine` runner/http, `rigel-cli` import, desktop `exec.rs` |
| 2 | Auth panel (forms for every auth type, inherit preview) | `apps/rigel-desktop/src/panels/request/auth.rs` (+ submodules) |
| 3 | Headers + Settings + Docs panels | `panels/request/{headers,settings,docs}.rs` |
| 4 | Body panel (all modes, file picker, Beautify, find/replace, zoom) on the app-core editor | `panels/request/body.rs`, `src/widgets/editor*.rs` |
| 5 | Scripts panel + Tests results view | `panels/request/scripts.rs`, `panels/response/tests.rs` |
| 6 | Environments & variables editor (+ env colors, diff, usages, bulk edit, var hover) | `src/panels/env/**` |
| 7 | OS keychain secrets (`vars.keychain`) | new `crates/rigel-secrets` |
| 8 | Git panel (A) + **Publish flow (APPROVED)**: branch+PR or direct push per `[git] publish`, section 4 item 6 | `src/panels/git/**`, `rigel-vcs` additions |
| 9 | GitHub sign-in (device flow) + repo browser + collection-location choice (B) | `rigel-vcs/src/github_auth.rs`, `src/panels/github/**` |
| 10 | GitHub Action (C) + markdown reporter | `integrations/github-action/**`, `rigel-cli` reporter module |
| 11 | Runner UI + History + Console | `src/panels/{runner,history,console}/**` |
| 12 | Import/Export dialogs + Codegen panel + response Preview (HTML/image) | `src/panels/{import,export,codegen}/**`, `panels/response/preview.rs` |

| 13 | **Jinja-style templating (APPROVED)**: `minijinja` expressions in `{{ }}`, helpers, preview, seed (section 4, item 6) | `rigel-engine/src/vars/template*.rs` + `vars` interpolation hook, app-core variable spans, `docs/templating.md` |

Lanes 2–6 and 11–12 also register in `panels/*/mod.rs` (add-only lines). Merge conflicts
there are expected and trivial.

**Contract note for lane 13:** plain `{{name}}` and dotted `{{a.b}}` stay variable lookups
(Postman/Insomnia compatibility; resolve a variable first, then fall back to an expression).
Anything else is a minijinja expression. Rendering is sandboxed (no file/env/network access,
bounded loops and output size). Values generated per send are recorded in history and exposed
to scripts as `pm.variables`. Lane 13 changes `rigel-engine` interpolation, which lane 1 also
touches; give lane 13 its own module and a single hook call, so the merge stays small.
Lane 8's Publish button depends on lane 9's GitHub token for opening PRs. Until lane 9 merges,
use the `gh`/git credential fallback that `rigel-vcs` already has.

## 1. Where things stand

- **Repo:** public at https://github.com/manish59/rigel (Apache-2.0).
  - `main` is protected against force-push and deletion; PRs are not required yet.
  - Secret scanning and push protection are on, as is private vulnerability reporting.
  - Discussions are on, and Dependabot handles cargo and GitHub Actions updates.
  - Commits use the GitHub noreply email (`git config user.email` is set in this repo). Never commit the user's personal email.
- **Tests:** 602 pass, 0 fail, 4 ignored (`cargo test --workspace`). fmt and clippy `-D warnings` are clean.
- **CI is DISABLED on purpose.** The user wants no CI runs and **no pushes** until every
  package builds. Re-enable with `gh workflow enable ci.yml -R manish59/rigel` and push then.
  Until then, commit locally only.
- **CI** (`.github/workflows/ci.yml`, currently disabled):
  - fmt, plus clippy + test on ubuntu and macOS.
  - An experimental Windows build (continue-on-error).
  - An MSRV check.
  - cargo-deny (`deny.toml`).
  - `cargo deny check advisories bans licenses sources` passes locally (cargo-deny 0.21.0; 0.22 needs rustc 1.95). Two ignores in `deny.toml` are documented.
- **Scorecard at handoff:** 201 features: 99 done, 29 partial, 73 left. 112 tested, 54 verified (tested plus an independent Opus review). About 4.83M metered agent tokens so far.
  - "Verified" stays low until the batch-5 reviews (section 4) run.

### Crates (all merged into `main`)
| Crate / app | State |
|---|---|
| rigel-model, -engine, -script, -import, -cli | Engine, all auth types, runner, `pm.*` scripting with `sendRequest`/`cookies`/`require` (10 libraries), importers (Postman, OpenAPI, HAR, Insomnia, Bruno, cURL), export (Postman, HAR), networking (proxy, CA, mTLS, HTTP/2, timing) |
| rigel-codegen | 22 targets |
| rigel-grpc / -realtime / -stream | gRPC; WebSocket, SSE, Socket.IO, GraphQL subscriptions; Kafka with Schema Registry |
| rigel-mcp | `rigel mcp`: 8 tools, policy, secret masking, audit log; benchmark in `docs/ai.md` |
| rigel-workspace / -vcs | Fast index, session, response cache; git and GitHub (clone, pull with request diff, push, repos) |
| rigel-app-core | Editor engine (rope, find/replace, beautify, highlight, fold, JSONPath) and view-model (tabs, drafts, URL↔params, auto headers, vars, 60 commands, zoom, settings, history). **Not yet wired into the desktop app.** |
| rigel-server | axum + Postgres: orgs, RBAC, tokens, OIDC SSO, hash-chained audit log; `deploy/` docker-compose; `docs/server.md` |
| apps/rigel-desktop | gpui 0.2.2 on stable Rust. **Real:** shell, sidebar, tabs, request bar, Params, response viewer (Pretty/Raw/Headers/Cookies), themes, palette, zoom, session restore, welcome screen. **Placeholder:** the Auth, Headers, Body (read-only summary), Scripts, Settings and Docs panels, and the Tests view. |

Launch: `cargo run -p rigel-desktop --release -- <collection dir>` (or `-- --demo`).

### In flight at handoff
- **Release packaging agent** (worktree branch `worktree-agent-a914784e3701d93a4`).
  - It produces `.github/workflows/release.yml` and `packaging/`: CLI and desktop as `.deb`, `.rpm`, `.tar.gz`, AppImage, macOS `.dmg`, Windows `.msi`/`.zip`, SHA256SUMS, provenance, plus Homebrew and winget files. Signing is optional, driven by secrets.
  - If its branch still exists, merge it: `git merge worktree-agent-a914784e3701d93a4`. Then run the gates, push, and test it with `gh workflow run release.yml` (dry run).

## 2. How we work (keep doing this)

- **Lead (Opus):** writes contracts and specs in `docs/tasks/*.md`, merges, verifies, reviews.
- **Builders:** parallel **Sonnet** agents in worktrees (`isolation: worktree`), one lane each with a clear list of owned files. Run 8–12 in parallel when lanes are independent.
- **Reviews:** independent **Opus** reviews per area. Fixes go back to the original agent via SendMessage. The lead checks that each high-severity regression test fails on the old code.
- **Gates:** `cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`.
- **Catalog:** after each merge, update `docs/features.toml` (status, `verify`, `task`) and add a `[tasks.<name>]` token record.
- **Merge pitfalls seen:**
  - Cargo.lock conflicts: take theirs, then let cargo refresh.
  - Add-only conflicts in `Cargo.toml` and `main.rs`: keep both sides.
  - **Never** auto "keep both" in Rust source files. It broke `http.rs` once; resolve those by hand.
  - New struct fields break other crates' test literals: add `..Default::default()`.
  - The workspace links both the ring and aws-lc-rs rustls providers. Always build rustls configs with `builder_with_provider(...)`, never `ServerConfig::builder()`.
  - zsh: never name a shell variable `path` (it clobbers `PATH`). Run `cd ~/Projects/rigel` before launching agents; a drifted cwd breaks worktree creation.
  - Remove merged worktrees afterwards; each holds a multi-GB `target/`.
- **Screenshots:** capture the **app window only** (`screencapture -l <windowid>`, or crop). Never commit full-screen captures; one leaked the user's desktop and had to be scrubbed from history.

## 3. User preferences and decisions (locked)

- **Every status update ends with the scorecard:** implemented / left / verified / tokens.
- **Design:** "don't look like Postman, be better than Postman". Full capability parity with Rigel's own design: deep-navy dark theme, near-white light theme, one aqua accent, star motif.
- **Quality bar:** ultra-fast, not bloated, industry best practice, enterprise-ready, fully open source, following OSS best practices.
- **GUI framework:** gpui (chosen by benchmark). Claude decides technical choices by measurement and shows results.
- **GitHub integration, approved: A + B + C.**
  - A: Git panel in the app (branch, commit, pull, push, PR; request-level diffs).
  - B: Sign in with GitHub (OAuth device flow, token in the OS keychain) and a repo browser.
  - C: a GitHub Action that runs collections on PRs and posts a summary.
- **Collection storage with GitHub: "let each team choose".** Support both "in the API's own repo" (e.g. a `/rigel` folder) and "a dedicated collections repo". Ask when the workspace is created.
- **Packaging:** Windows, macOS, Ubuntu/Debian (`.deb`), Red Hat (`.rpm`), generic Linux (`.tar.gz`, AppImage).

## 4. What's next (in priority order)

1. **Merge the release agent's work.** Build every package locally or with a `workflow_dispatch` dry run *once the user OKs pushing*. Then enable CI and get it green on all OSes; Windows is experimental.
2. **Reviews for batch 5.** Independent Opus reviews:
   - net, realtime and gRPC (TLS, proxy credentials, cert handling);
   - MCP (policy bypass, secret masking);
   - importers, codegen and scripting (sandbox, `require`, `sendRequest` limits);
   - Kafka; server (auth, RBAC, OIDC, audit);
   - desktop.
   Fix and verify. This is what moves "verified" up.
3. **Integration fixes.** One agent:
   - Add a single-request engine API returning the full response plus script and test results, and use it from desktop `exec.rs`. Today scripts don't run on Send in the GUI.
   - Call `HttpClient::set_network` from the collection settings in `runner.rs`.
   - Make `rigel import` call `OpenApiImporter::import_file` (relative `$ref`s) and accept Bruno directories.
   - Surface `visualizer` in results.
   - Load saved `*.ws.toml` in `rigel ws --file`.
4. **GUI panel wave.** Parallel lanes, one module each under `apps/rigel-desktop/src/panels/`; follow `docs/desktop.md`. Wire `rigel-app-core` in as the view-model.
   - Auth forms for every type, with an inherit preview.
   - Headers, with an auto-headers preview from app-core.
   - Body: all modes, file picker via `widgets/file_pick.rs`, Beautify, find/replace/replace-all, editor zoom; uses the app-core editor.
   - Scripts editor with `pm.*` autocomplete, plus the Tests results view.
   - Environments and variables editor, including:
     - hover `{{var}}` to show value and scope;
     - unresolved variables in red;
     - color-coded environments (prod = red bar, confirm before send);
     - environment diff;
     - "where is this variable used";
     - secrets in the OS keychain;
     - bulk edit.
   - Git panel (A above).
   - Runner UI, History and Console.
   - Import dialog (drag-drop, paste cURL, from GitHub), Export, Codegen panel.
   - Settings and Docs panels.
5. **GitHub B and C.** Sign-in (device flow, keychain), the repo browser, and the collection-location choice. Then a GitHub Action in `integrations/github-action/` that runs collections, writes a JUnit and markdown job summary, and posts a PR comment.
6. **Both proposals APPROVED by the user (2026-12-02); they are lanes 8 and 13 of wave 6:**
   - **Save → GitHub publish flow.** Cmd+S always saves locally and instantly. A separate **Publish** action has a per-collection policy in `rigel.toml` (`[git] publish = "pr" | "direct" | "ask"`):
     - `direct` commits and pushes to the base branch;
     - `pr` creates the branch `rigel/<user>/<summary>`, commits, pushes and opens a PR. The body holds a request-level diff and, if the Action is set up, test results.
     - If the base branch is protected, it falls back to `pr` automatically.
     - Commit messages are generated from the request-level diff (e.g. "Add POST Create user; update GET List users URL").
     - Unsaved drafts autosave to app data and are never committed. Secrets are never committed.
   - **Jinja-style templating** for generated values, using `minijinja`:
     - `{{name}}` stays a plain variable lookup, for Postman compatibility. Anything else inside `{{ }}` is an expression. Example: `{{ "PLE" ~ random.int(1,9) ~ random.digits(6) }}` → `PLE7482913`.
     - `{% for %}` loops work in bodies.
     - Helpers: `random.int/digits/choice/uuid/string`, `faker.*` (name, email, address…), `now()|format`, `seq()`, `base64`, `sha256`.
     - Preview before send. An optional seed makes runs reproducible.
     - Generated values are recorded in history and exposed to scripts.
     - It needs a contract change in rigel-engine's `vars` interpolation, plus an app-core variable-span update.
7. **Later:** a web UI for the server; server sync/comments/runner agents; SAML and SCIM; MQTT, AMQP, NATS and SOAP; mock servers; an OpenAPI editor; Python scripting; a live-model MCP benchmark; publishing Homebrew/winget.

## 5. Known gaps reported by agents (fix opportunistically)

- **Net:**
  - No PAC files.
  - An HTTPS proxy URL is untested; so is HTTP/2 with prior knowledge.
  - Encrypted PEM client keys are unsupported (PKCS#12 works).
- **Realtime:**
  - No Socket.IO binary events.
  - Reconnect works only for plain WebSocket.
  - SSE is GET-only.
  - No custom CA, mTLS or proxy for WebSocket.
- **OpenAPI:** array `style`/`explode` ignored; responses not imported.
- **Import/export:** Bruno collection and folder headers dropped (folders have no headers); Insomnia v5 support is basic.
- **Codegen:** engine-applied auth (digest/OAuth/SigV4) is not reflected in snippets; Go, Kotlin, PHP, .NET and pwsh snippets are not executed in tests.
- **MCP:**
  - `run_request` does not run scripts.
  - JSONPath is a subset.
  - Secrets shorter than 4 characters are not masked.
  - `serverInfo.name` reports `rmcp`.
- **Scripting:**
  - Cookie attributes are limited by reqwest's jar.
  - `sendRequest` is sequential.
  - No `moment-timezone`.
  - The cheerio library is 159 KB; drop it if binary size matters.
- **Kafka:**
  - No Avro schema references.
  - Keys are not registry-encoded.
  - No GSSAPI.
  - MSK IAM uses environment credentials only.
  - No Ctrl-C handling.
  - rdkafka adds about 11 MB to the CLI; consider making it a cargo feature.
- **Server:**
  - `chrono` is unmaintained (RUSTSEC-2026-0543): migrate to `time` (sqlx 0.8 supports it), then drop the ignore in `deny.toml`.
  - No break-glass login under enforced SSO.
  - No SAML, SCIM, MFA or invites.
  - The rate limiter is in memory.
  - OIDC discovery is not cached.
- **Desktop:**
  - Idle CPU is 1.2% (target ≈0; suspect caret-blink re-render).
  - RSS is +22% and 50 MB load is +32% versus the spike.
  - The first cold start was 263 ms.
