# CLI-to-UI parity plan

Direction: the desktop app is the product; the CLI exists for MCP servers, AI agents and
automation. Everything the CLI or engine can do needs a place in the app. This file lists
every gap, then splits the work into parallel builder lanes.

Method: `crates/rigel-cli/src/main.rs` and `cmd_*.rs` against `apps/rigel-desktop/src/**`
(as of the merge of `main` at `21bf6b3`). Status: **present**, **partial**, **missing**,
**in progress** (a desktop lane is already open: saving all request kinds + runner for them +
choice variables; response views, find/replace, scripts language selector, settings window,
session restore; design-system lane). Effort: S under 2 days, M under a week, L more.

The desktop already depends on `rigel-model/engine/script/import/workspace/vcs/secrets/
app-core/codegen/capture/db/db-nosql/realtime/grpc/stream/queues/messaging`. It does NOT yet
depend on `rigel-mock`, `rigel-spec`, `rigel-policy`, `rigel-plugin`, `rigel-secretscan`,
`rigel-runner`, `rigel-server` (client), `rigel-mcp`. Lane 0 adds them.

## 1. Running and reporting (`rigel run`, `rigel test`, `rigel send`)

| Capability | CLI | Desktop status | Where in the UI | Effort |
|---|---|---|---|---|
| Run collection / folder / request | `run [--folder]` | present: `panels/runner` | Runner sheet | - |
| Environment, iterations, delay, bail | `-e -n --delay-request --bail` | present: `panels/runner/model.rs` `RunConfig` | Runner | - |
| Iteration data file (CSV/JSON), data-driven preview | `-d` | missing (runner has CSV export only) | Runner > Data tab: pick file, preview rows, map columns | M |
| `--env-var`, `--global-var` overrides | `run` | missing | Runner > Variables overrides table | S |
| Request/script timeouts | `--timeout-request --timeout-script` | partial (per-request settings only) | Runner > Options | S |
| Retries, retry delay, quarantine toggle | `--retries --retry-delay --no-quarantine` | partial (quarantine appears in `runner/model.rs`; no controls) | Runner > Options; flaky badge in results | S |
| Seed for faker/random (reproduce a run) | `--seed` | missing | Runner > Options; result header shows the seed with "Rerun with this seed" | S |
| Parallel runs, scope | `--parallel N --parallel-scope` | missing | Runner > Options | M |
| Sharding | `--shard I/N` | missing (CI concern) | Runner > Options > "Copy CI command" | S |
| Before-all / after-all scripts | `--before-all --after-all` | missing | Runner > Options (file pick); collection Setup/teardown tab already exists in `coll_settings` | S |
| Slow/flaky history (`.rigel/history`) | `--history` | missing | Runner results: trend column, "Flaky requests" list | M |
| Reporters: JSON, JUnit, Markdown, HTML | `-r --report-*` | partial (JUnit/CSV export in `runner/mod.rs`) | Runner > Export menu with all four; open the HTML report in the report viewer | S |
| Report viewer (open any saved `rigel-report.json`/`.html`; mail/webhook/DB steps in one timeline) | n/a | missing | New "Reports" window: recent runs, drill into request > assertions > captured mail/webhooks/DB steps, diff two runs | L |
| Export final environment | `--export-environment` | missing | Runner > "Save resulting variables as environment" | S |
| Capture servers during a run | `--capture` + `ServerArgs` | partial (inbox runs servers; runner does not start them) | Runner > Options: "Capture mail/webhooks" toggle, ports; link to Inbox | M |
| E2E DB/message options | `e2e_db::E2eArgs`, `e2e_messages` | missing | Runner > "End-to-end" section: fixtures, DB/queue connections | M |
| Allow files outside collection | `--allow-files-outside-collection` | partial (`Settings::allow_outside_files`) | Settings window (in progress) | - |
| Interactive auth (OAuth browser / device) | `--interactive` | present (`exec.rs`, `request/auth`) | Auth panel | - |
| Policy on a run, approvals | `--policy --collection-policy --approve` | missing | Runner pre-flight dialog listing every blocked or needs-approval send; see section 5 | M |
| Run on a private runner | `--remote --labels --org --workspace --token --secret --timeout` | missing | Runner > "Run on: This machine / Team runner" + job status view; see section 7 | L |
| Send one request with assertions | `send --expect --auth` | partial (send + tests; no `--expect` style editor) | Request > Tests: no-code assertion builder (status, time, JSON path, header, body) that writes the test script | M |
| Code-first tests (`*.test.js`, `*_test.py`) | `test <path>` | missing | New "Tests" window: tree of test files, run one/all, regex filter, results, jump to failure | L |
| Generated auth tests (no token, expired, wrong scope, IDOR) | `test auth --env --env-b` | missing | Folder/collection context menu "Generate auth tests"; pick user A/B environments; results in Tests window | M |
| Python scripts | `python` feature on | in progress (scripts language selector) | Scripts panel | - |
| Script console output | `--verbose` | present (`panels/console`) | Console | - |

## 2. Scripting APIs (`pm.*`)

All run through `rigel_engine::send_one`, so they work in the app. UI gaps are
discoverability and result display.

| Capability | CLI | Desktop status | Where | Effort |
|---|---|---|---|---|
| `pm.test`, `pm.expect`, `pm.visualizer` | script | partial: tests present (`response/tests.rs`); visualizer view is in the response-views lane | Response > Visualize (in progress) | - |
| `pm.eventually` | script | partial (autocomplete list in `request/scripts/api.rs` should include it) | Scripts autocomplete + snippets | S |
| `pm.mail` / `pm.webhook` / `pm.sms` | `run --capture` | partial: inbox window exists, but scripts only work when capture is running | Auto-start capture when a script uses them; banner "Capture running on :2525/:8025" | M |
| `pm.db.*` | script | present (db window); assertions not surfaced in runner results | Runner results show DB steps | M |
| `pm.faker`, `random.*`, TOTP/HOTP | script | missing helpers | Scripts snippet drawer: faker catalog with live preview, TOTP generator with secret from keychain | M |
| Fixtures (SQL/JSON/CSV load + clean up) | collection config | missing | Collection settings > "Fixtures" tab | M |
| Step debugger | catalog `test.debugger` todo | missing | Request/Runner "Debug": breakpoints, step, inspect | L |

## 3. Testing infrastructure: mock, capture, proxy, network

| Capability | CLI | Desktop status | Where | Effort |
|---|---|---|---|---|
| Mock server from saved examples | `mock <dir> --port --bind` | missing | New "Mock servers" window: start/stop per collection, port, bind (loopback default, warn on 0.0.0.0), live request log, route table, "Use as base URL" (sets `{{base_url}}` in the active environment), per-route latency/fault injection | L |
| Capture inbox (mail, webhooks, SMS) | `capture` | present: `panels/inbox` | Inbox | - |
| Capture server options: persistence dir, max items, max body, fail-rcpt, 451 first N, delay, webhook response rules, non-loopback bind | `capture` flags | partial (ports only) | Inbox > "Server settings" and "Fault simulation" | M |
| Capture settings for the app under test (`rigel_smtp_host`, port, `rigel_http_base`) | `run --capture` | missing | Inbox header: "Copy settings for your app" (SMTP host/port, webhook base URL, env snippet) | S |
| Proxy capture / interceptor (what the app sends out over HTTP(S)) | n/a (`gui.interceptor` todo) | missing | New "Proxy" window: local forward proxy, per-host rules, traffic table, "Save as request", "Add to mock" | L |
| DNS check | `check dns` | missing | "Network checks" window, DNS tab | S |
| TCP port check | `check tcp` | missing | Network checks > TCP | S |
| TLS certificate inspector | `check tls` | missing | Network checks > TLS: chain tree, expiry countdown, protocol, OCSP stapling; also from the response Timeline | M |
| HTTP health check | `check http` | missing | Network checks > Health; "Save as monitor" (section 7) | S |
| Cookies | n/a | present: `panels/cookies` | Cookies | - |
| Proxy, client cert, CA, insecure TLS per request | request settings | present: `request/settings/form.rs`, `coll_settings` Network tab | global proxy/CA in the settings window (in progress) | - |
| OAuth flows | auth config | present: `request/auth/form.rs`, `exec.rs`; no token manager | Auth panel > token list, refresh, clear | M |

## 4. Protocols and data

| Capability | CLI | Desktop status | Where | Effort |
|---|---|---|---|---|
| WebSocket / Socket.IO / SSE / GraphQL subscription | `ws`, `sse` | present: `panels/protocols/realtime` | Realtime | - |
| gRPC | `grpc list/describe/call` | present: `panels/protocols/grpc` | gRPC | - |
| Kafka incl. Schema Registry | `kafka` | present: `panels/protocols/kafka` | Kafka | - |
| MQTT, AMQP, NATS, Redis, SQS, SNS, Pub/Sub, Service Bus | same | present: `panels/protocols/messaging` | Messaging | - |
| Databases (SQL, Mongo, Redis, DynamoDB) | `db list/query/schema` | present: `panels/database` | Database | - |
| Saving and running these request kinds in collections | n/a | in progress | Sidebar, Runner | - |
| Choice variables | n/a | in progress (`vars.choices`) | Variable popover | - |

## 5. Governance, trust, secrets, plugins

| Capability | CLI | Desktop status | Where | Effort |
|---|---|---|---|---|
| Workspace trust (trust, untrust, list) | `trust` | partial: banner + trust button (`trust.rs`); no list/revoke | Settings > Security > "Trusted folders" with revoke | S |
| Policy validate / explain | `policy validate`, `policy explain --runner` | missing | New "Policy" window: loaded policy files, validation errors with line, collection policy trust toggle, "Explain this run" listing every blocked or approval-needed send, target (local / runner label) | M |
| Policy enforcement on send | `run --policy` | missing (only prod-env confirm exists) | Confirmation sheet on Send and Runner pre-flight; badge on blocked requests | M |
| Secret references (`vault://`, `aws-sm://`, `azure-kv://`, `gcp-sm://`, `keychain://`, `env://`) | `secrets resolve/verify` | partial (keychain only: `panels/env/secrets.rs`) | Environment editor: value kind "reference", "Test resolve" (masked, reveal button), "Verify all", provider setup in Settings | M |
| Secret scanning | `scan secrets <dir>` | missing | Collection menu "Scan for secrets": findings list with severity, jump to file, "Move to keychain"; pre-commit check in Git panel | M |
| WASM plugins | `plugin install/list/show/remove/grant/revoke` | missing | New "Plugins" window: installed list, manifest, requested vs granted capabilities (net hosts, env, secrets, fs, time, random), install from file/URL with SHA-256 field | M |
| MCP server for AI agents | `mcp [--http --token --trust]` | missing | Settings > "AI agents": start/stop, stdio command to copy or HTTP + generated token, exposed collections, trusted toggle, agent policy, recent calls log | M |
| Team server login, workspaces, SSO | `--remote` flags, `rigel-server` | missing | Account menu in the title bar: server URL, sign in, org/workspace picker | L |

## 6. Version control and review

| Capability | CLI | Desktop status | Where | Effort |
|---|---|---|---|---|
| Clone, pull with request-level summary, commit, push, branch | `clone/pull/status/push` | present: `panels/git`, `panels/github` | Git panel | - |
| Repo list (GitHub) | `repos` | present: `panels/github/browser.rs` | Welcome > Clone | - |
| Request-level diff between revisions | `git diff --from --to` | partial (`diff_lines` for pull only) | Git panel > Compare: two refs, per-request and per-field diff; reuse `panels/compare` | M |
| Merge with per-field conflict resolution | `git merge/conflicts/resolve/--continue/--abort` | missing (`app.rs` only notes conflicts) | Git panel > Merge: conflict list, ours/theirs/custom per field, continue/abort | L |
| Pull request list / review / open | `git pr list/review/open` | partial (`publish_flow` in `git/model.rs` opens a PR; no list or review) | Git panel > "Pull requests" tab: list, review (changed requests as field diffs, comments per file, checks), open PR (draft, base branch); GitHub, GitLab, Azure DevOps, Bitbucket via provider + API base URL | L |

## 7. API lifecycle: spec, contract, docs, schedules

| Capability | CLI | Desktop status | Where | Effort |
|---|---|---|---|---|
| OpenAPI editor (diagnostics, outline, form editing) | `rigel-spec` `editor.rs`, `validate.rs` | missing | New "API spec" tab kind (`.yaml/.json`): source editor with live diagnostics, outline tree, schema form editor, "Create requests from this spec" | L |
| Lint (rules, config, SARIF/JSON, fail-on) | `lint` | missing | Spec editor > Problems panel; rule config UI writes `.rigel-lint.toml`; export SARIF | M |
| Spec diff / breaking changes | catalog `api.breaking` | missing | Spec editor > "Compare with..." (git ref or file), breaking changes highlighted | M |
| Documentation site generation | `docs <spec|collection> --out --title` | missing | Collection/spec menu "Generate docs site": title, output dir, preview, open | M |
| Contract tests: validate responses against OpenAPI | catalog `test.contract` todo | missing | Request > Tests: "Validate against spec" with spec picker; Runner: contract summary; violations with schema path | L |
| OpenAPI-driven test generation | catalog `test.generate` | missing | Spec editor > "Generate tests": pick operations and variants, preview, save as a collection folder | M |
| Import (OpenAPI/Postman/cURL/Bruno/HAR) | `import` | present: `panels/import` | Import | - |
| Export Postman / HAR / OpenAPI / Postman env | `export` | present: `panels/export` (verify OpenAPI and `postman-env` options) | Export | S |
| Code generation | `codegen` | present: `panels/codegen` | Codegen | - |
| Schedules and monitors | `srv.jobs` | missing | New "Schedules" window (needs server login): create from collection + environment + runner label + cron, run now, status, history, logs, artifacts | L |
| OpenTelemetry trace injection | catalog `gui.trace` todo | missing | Request settings toggle + trace link in response | M |
| Load/perf tests | not in the CLI | missing in both | Out of scope; keep as a catalog item only | L |

## 8. App-level

| Capability | Desktop status | Where | Effort |
|---|---|---|---|
| Environments, secrets masking, env diff, usages | present: `panels/env` | - | - |
| Globals editor distinct from environments | partial (check `env/scope.rs`) | Environment editor "Globals" tab | S |
| Settings window, session restore, response views, find/replace | in progress | - | - |
| Auto-update, MDM-managed config (`ent.mdm`) | missing | Settings > Updates; honor a managed policy file | M |
| Palette entry and shortcut for every new window | per lane | `palette.rs`, `actions.rs` | S |

## Top gaps for an enterprise full-stack test team

1. Mock server UI
2. Proxy capture / interceptor
3. Contract tests from OpenAPI
4. Spec editor with lint (plus breaking-change diff and test generation)
5. Environment secret references (Vault/AWS/Azure/GCP) with test-resolve
6. Git merge conflict resolver and PR review
7. Policy and trust management UI (plus enforcement prompts)
8. Report viewer
9. Scheduled and remote runs (server login, jobs)
10. Plugin manager
11. Code-first tests window and generated auth tests
12. Runner options: data files, seed, parallel, retries, flaky history, capture, E2E
13. Network checks (DNS, TCP, TLS, health)
14. MCP server controls and agent log
15. Secret scanner and docs-site generation

## Builder lanes

Rules for every lane: new code only in the directories it owns; no edits to files owned by
another lane; the shared registration points below are touched by **Lane 0 alone**. Gates from
`CLAUDE.md` apply. Each window follows `docs/desktop.md` ("Adding a request panel" and the
tool-window table). Logic goes in `model.rs`/`logic.rs` with unit tests, as the existing
panels do; the view stays thin. Use `theme::pal(cx)` and `ui::` widgets (the design-system
lane may rename tokens; follow it, do not fork it).

Start only after the in-flight lanes (save-all-request-kinds, response views/settings/session,
design system) have merged: they edit `app.rs`, `render.rs` and `host.rs`.

### Lane 0: scaffolding (first, about half a day, one agent)

Owns the shared files so lanes A to D never touch them:

- `apps/rigel-desktop/Cargo.toml`: add `rigel-mock`, `rigel-spec`, `rigel-policy`,
  `rigel-plugin`, `rigel-secretscan`, `rigel-runner`, `rigel-mcp` as `workspace = true`
  (root `Cargo.toml` `[workspace.dependencies]` if missing).
- `src/panels/mod.rs`: `pub mod mock; proxy; netcheck; reports; tests_window; remote; policy;
  secrets; plugins; agents; spec; contract; docsgen; review;`
- `src/panels/host.rs`: one `Tool` variant per window (`Mock, Proxy, NetCheck, Reports, Tests,
  Remote, Policy, Secrets, Plugins, Agents, Spec, Docs, Review`) with title, size and a build
  arm calling each module's `pub fn build(...)`.
- `src/palette.rs`, `src/actions.rs`: one palette command and one action per window.
- `src/tabbar.rs`, `src/app.rs`: an empty `TabKind::Spec` hook for Lane D.
- `src/panels/request/mod.rs`: `PANELS` entries for `contract` and `assertions` (Lane D files).
- Every new module is created as a stub `mod.rs` with a placeholder view; lanes replace it.

### Lane A: test infrastructure (mock, proxy, capture, network)

Owns:
- `src/panels/mock/**` (`mod.rs`, `model.rs`, `routes.rs`, `log.rs`): start/stop `rigel-mock`,
  route table, live log, fault injection, "use as base URL".
- `src/panels/proxy/**`: interceptor (`server.rs` forward proxy, traffic table, save as
  request, add to mock). Moves to a crate in a later task.
- `src/panels/netcheck/**`: DNS, TCP, TLS, health. The CLI logic is in
  `crates/rigel-cli/src/cmd_check.rs`; to share it, Lane A may add a new crate
  `crates/rigel-netcheck/` (the CLI switches to it in a follow-up; do not edit `rigel-cli`).
- `src/panels/inbox/settings.rs`, `faults.rs` (new). Existing `inbox/mod.rs` gets
  `mod settings; mod faults;` and one view hook (the only existing file touched).
- Catalog: `gui.mock`, `gui.proxy`, `gui.netcheck`, `gui.capture-settings`.

### Lane B: run, report, remote

Owns:
- `src/panels/reports/**`: report viewer (reads `rigel-report.json`, run history, compare two
  runs, flaky list from `.rigel/history`).
- `src/panels/tests_window/**`: code-first tests window and generated auth tests.
- `src/panels/remote/**`: server login, runner/job picker, schedules, job status, artifacts
  (uses the `rigel-server` HTTP API; no server code).
- `src/panels/runner/options.rs`, `data.rs`, `preflight.rs` (new): data file, overrides, seed,
  parallel, retries, hooks, capture, E2E, reporters, export environment. Existing
  `runner/mod.rs` and `runner/model.rs` get minimal edits (new `RunConfig` fields, mount the
  options view); this lane owns them. The "runner for all request kinds" lane must merge first.
- Catalog: `gui.reports`, `gui.tests-window`, `gui.remote-runs`, `gui.schedules`,
  `gui.runner-options`, `gui.flaky-history`.

### Lane C: governance, secrets, plugins, agents, git review

Owns:
- `src/panels/policy/**` (policy files, validate, explain, approval sheet, `trusted.rs` list
  and revoke). `src/trust.rs` is edited only to expose list/revoke functions.
- `src/panels/secrets/**`: provider setup, resolve/verify, secret scan results.
  `panels/env/secrets.rs` gets one small edit for a "reference" kind (keychain path unchanged).
- `src/panels/plugins/**`: plugin manager and capability grants.
- `src/panels/agents/**`: MCP server start/stop, token, exposed collections, call log.
- `src/panels/review/**`: merge conflict resolver, revision diff, PR list/review/open;
  new git calls in `review/ops.rs`; reuses `panels/compare` and `panels/git/model.rs`
  read-only. `panels/git/view.rs` gets one tab entry ("Pull requests", "Merge").
- Catalog: `gui.policy`, `gui.trust-list`, `gui.secret-refs`, `gui.secret-scan`, `gui.plugins`,
  `gui.agents`, `gui.merge`, `gui.git-diff`, `gui.pr-review`.

### Lane D: API lifecycle (spec, lint, contract, docs, generated tests)

Owns:
- `src/panels/spec/**`: spec editor tab (source, outline, diagnostics, form editor, lint rule
  config, spec diff), `spec/testgen.rs` test generation sheet.
- `src/panels/contract/**`: response-vs-spec validation and violations view; runner summary
  opens from its own window until Lane B exposes a hook.
- `src/panels/docsgen/**`: docs-site generation dialog and preview.
- `src/panels/request/contract.rs`, `src/panels/request/assertions.rs` (new; registered by
  Lane 0): spec validation toggle and the no-code assertion builder.
- Catalog: `gui.spec-editor`, `gui.spec-lint`, `gui.spec-diff`, `gui.contract`,
  `gui.docs-site`, `gui.testgen`, `gui.assertion-builder`.

### Conflict map

```
Lane 0 (shared registration)  ->  Lane A | Lane B | Lane C | Lane D   (parallel)
```

Shared files touched by exactly one lane: `Cargo.toml`, `panels/mod.rs`, `host.rs`,
`palette.rs`, `actions.rs`, `tabbar.rs`, `app.rs`, `request/mod.rs` (Lane 0);
`runner/mod.rs`, `runner/model.rs` (Lane B); `inbox/mod.rs` (Lane A); `env/secrets.rs`,
`git/view.rs`, `trust.rs` (Lane C). Smaller items (fixtures tab, script helpers, OAuth token
manager, updates, OpenTelemetry) are a fifth wave after A to D, since they touch
`coll_settings`, `request/scripts` and `request/auth`, which the in-flight lanes also edit.

### Definition of done per window

Unit tests for the model; a `--demo` fixture so the window shows data offline; palette entry;
keyboard shortcut; a row in the `docs/desktop.md` tool-window table; the `docs/features.toml`
row moved to `done` with `tested = true`; a `ui-audit` pass in light and dark.
