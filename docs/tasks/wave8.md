# Wave 8: every remaining non-server, non-enterprise feature

Decided 2026-12-02: nothing is deferred. Server and enterprise features are planned in
`wave9-server.md` and run alongside this wave. Everything else in `docs/features.toml` that is
not done after wave 7 is covered by a lane below.

Same rules as `wave6.md` ("Rules for every lane") and `wave7.md` (gates scoped with `-p`; the
lead runs full gates after merge; start with `git merge main`). Lanes are launched as wave-7
lanes finish, at most ~10 builders at once. Lanes marked **after L5/L6** touch desktop files
that wave-7 lanes 5 and 6 own and start only after those merge.

Allowed new dependencies are listed per lane; anything else: stop and report. Protocol clients
must be pure Rust or already in the tree; TLS through rustls with `builder_with_provider`
(aws-lc-rs). Tests use local servers (testcontainers are not available; use in-process fakes,
wiremock, or the library's own test server) — no network.

| # | Lane | Features | Owns | Allowed deps |
|---|---|---|---|---|
| A | MQTT + AMQP + NATS | proto.mqtt, proto.amqp, proto.nats | new `crates/rigel-messaging/{mqtt,amqp,nats}`, CLI `rigel mqtt/amqp/nats` | `rumqttc`, `lapin`, `async-nats` |
| B | Redis + cloud queues + Kafka auth gaps | proto.redis-pubsub, proto.cloud-queues, proto.kafka-auth | `crates/rigel-messaging/{redis,cloud}`, `crates/rigel-stream` auth | `redis` (tokio-comp, rustls); cloud queues over HTTP with the engine's SigV4 / OAuth2 (no cloud SDKs) |
| C | SOAP + spec imports | proto.soap, import.wsdl (WSDL, RAML, GraphQL SDL) | `crates/rigel-import/src/{wsdl,raml,graphql_sdl}.rs`, `crates/rigel-engine/src/soap.rs` | none (`quick-xml`, `serde-saphyr` exist) |
| D | API design | api.spec-editor, api.lint, api.docs | new `crates/rigel-spec` (OpenAPI model, lint rules, docs site generator), `panels/spec/**`, CLI `rigel lint`, `rigel docs` | none |
| E | Visual flows | api.flows | new `crates/rigel-flow` (graph model + executor over `send_one`), `panels/flows/**`, CLI `rigel flow run` | none |
| F | Runner extras | run.perf, run.monitors, run.ci (GitLab/Jenkins/Azure templates) | `crates/rigel-engine/src/perf.rs`, `crates/rigel-cli/src/{perf,monitor}.rs`, `integrations/**` | `hdrhistogram` |
| G | Engine partials | http.http2, http.http3, http.proxy (PAC), http.timing, auth.oauth1 | `crates/rigel-engine/src/{http.rs,net/**,auth/oauth1.rs}` **after wave-7 L2** | `quinn`/`h3` only via reqwest's `http3` feature if stable on our MSRV; otherwise report |
| H | Scripting | script.expect (full Chai BDD), script.visualizer, script.vault, script.library, script.python | `crates/rigel-script/**` | Python: `rustpython-vm` behind cargo feature `python` (on in release builds) only if binary-size delta < 15 MB; otherwise report |
| I | Desktop polish **after L5/L6** | gui.search, gui.zoom, gui.response-meta, gui.json-folding, gui.var-highlight, gui.env-quicklook, gui.tab-mgmt, gui.response-download, gui.session-restore | the matching desktop files | none |
| J | Interceptor + tracing | gui.interceptor, gui.trace | new `crates/rigel-proxy` (local MITM proxy with a generated, user-trusted CA; capture to history), `panels/capture/**`, traceparent injection setting | `rcgen` (if not already present via a dep) |
| K | VCS | vcs.merge, vcs.providers, vcs.pr | `crates/rigel-vcs/**`, `panels/git/**` | none (GitLab / Bitbucket / Azure DevOps REST over reqwest) |
| L | AI | ai.assistant, ai.author, ai.observe | new `crates/rigel-ai` (provider trait: Anthropic, OpenAI-compatible, Ollama; BYO key in keychain; opt-in, off by default; nothing sent without consent), `panels/assistant/**`, CLI `rigel ai`, MCP observe log + GUI replay | none (HTTP over reqwest) |
| M | Distribution | dist.*, gui.installers, dist.update | `packaging/**`, `.github/workflows/release.yml`, new `crates/rigel-update` (signed manifest, ed25519 verify, enterprise disable/pin via policy file) | `ed25519-dalek` |

Notes:
- **Signing** (Apple Developer ID + notarization, Windows code signing) needs the owner's
  certificates; lane M wires the secrets and documents them, but never commits any.
- **AI assistant** defaults to the latest Claude models (`claude-sonnet-5-5` for chat,
  `claude-haiku-5-5` for quick actions) when the Anthropic provider is chosen; the model is
  configurable.
- **Interceptor** never installs its CA into the system trust store by itself; it shows the
  user the steps and the CA file.

## Added 2026-12-02: databases and the plugin system

Goal: one tool for end-to-end testing of full-stack apps. Call the API, then check the database,
in the same collection, run and CI report. Decided: build the WASM plugin system from
`REQUIREMENTS.md`. Built-in drivers cover Postgres, MySQL, SQLite, SQL Server, MongoDB, Redis
and DynamoDB. Everything else comes as a plugin.

| # | Lane | Features | Owns | Allowed deps |
|---|---|---|---|---|
| N1 | Database core + SQL drivers | db.core, db.postgres, db.mysql, db.sqlite, db.mssql | new `crates/rigel-db` (`DbDriver` trait, designed so plugins can implement it; connection model; streaming results; schema introspection), CLI `rigel db query/schema` | `sqlx` (already in the tree: postgres, mysql, sqlite, tls-rustls), `tiberius` (rustls) |
| N2 | Non-SQL drivers | db.mongodb, db.redis, db.dynamodb | `crates/rigel-db/src/{mongo,redis,dynamo}.rs` | `mongodb` (rustls), `redis` (shared with lane B); DynamoDB over HTTP with the engine's SigV4 (no AWS SDK) |
| N3 | Database UI + scripting, **after L5/L6 and wave-7 L3** | db.gui, db.scripts | `panels/db/**` (connection tree, schema browser, query editor with completion, virtualized results grid, export CSV/JSON); `pm.db.query(name, sql, params)` / `pm.db.find(...)` in scripts via a host callback; runner support so collection runs can assert on DB state | none |
| O | Plugin system | ext.plugins | new `crates/rigel-plugin` (WASM host, manifest, permissions, install/update/remove, registry index file), extension points: database driver, protocol, auth scheme, importer/exporter, codegen target, script library; `rigel plugin` CLI; desktop plugin manager panel (after L5/L6) | `wasmtime` (component model) **or** `wasmi`: pick by release-binary-size delta and report |

Database rules:
- Connections live in the collection (`databases/*.toml`) with `{{var}}` support. Passwords and
  connection strings only ever go in the OS keychain or environment secrets, never in files.
- Read-only by default per connection. Writes need an explicit `allow_writes = true`, and a
  confirm prompt when the active environment is marked production (wave-6 env color).
- Every query has a timeout, a row cap, and cancellation. Results stream to a virtualized grid;
  no full materialization of large result sets in the UI.
- SSH tunnel and TLS (custom CA, mTLS) for every network driver.
- Tests: SQLite runs in-process. Others use in-process fakes or protocol-level tests where a
  pure-Rust fake is practical. No network, no Docker requirement in the default test run. An
  opt-in `--features live-db` suite may use local containers.

Plugin rules:
- Plugins run sandboxed (WASM). They have no file or network access except through host calls
  the manifest declares and the user approves at install (e.g. `net: ["db.example.com:5432"]`).
- Signed plugin packages (ed25519, same key handling as lane M's updater). Unsigned plugins
  need an explicit "allow unsigned" setting. Enterprise can disable or allow-list plugins through
  the governance policy (wave-9 lane S8).
- A plugin database driver implements the same `DbDriver` contract as built-in drivers, so the
  UI, scripts and runner treat them the same.
- Ship one example plugin in `examples/plugins/` (e.g. a ClickHouse HTTP driver or a custom
  auth scheme) plus `docs/plugins.md` (author guide).

## Added 2026-12-02: end-to-end testing lanes

Rigel's product focus is now end-to-end testing (see `REQUIREMENTS.md`). Three more lanes:

| # | Lane | Features | Owns | Allowed deps |
|---|---|---|---|---|
| P | Test core, **after wave-7 L3** | test.hooks, test.eventually, test.fixtures, test.datagen, test.isolation, test.flaky, test.otp | `crates/rigel-engine/src/{runner.rs,hooks.rs,fixtures.rs}`, `crates/rigel-script` (`pm.eventually`, `pm.otp`), model fields for hooks/retries (add-only) | none (TOTP over the existing HMAC/sha code) |
| Q | Capture servers | capture.mail, capture.webhook, capture.sms | new `crates/rigel-capture` (SMTP receiver, HTTP catcher, fake Twilio/SNS/FCM endpoints; shared store with per-run inboxes; loopback by default), `pm.mail/webhook/sms.waitFor`, CLI `rigel capture serve`, desktop Inbox window (after L5/L6) | `mail-parser` (MIME) |
| R | E2E assertions + report | test.contract, test.mock-verify, test.messages, test.storage, test.observability, test.browser, test.report | `crates/rigel-engine/src/contract.rs`, `crates/rigel-mock` additions (verification, fault injection) after wave-7 L7, message waits over lanes A/B clients, storage via SigV4/OAuth HTTP, Loki/Elastic/OTLP queries over HTTP, Playwright step via a subprocess (`npx playwright test --reporter=json`), `crates/rigel-cli/src/report_html.rs` extensions after wave-7 L10 | none |

### Launch order (priority)

1. Wave 7 (running).
2. **P test core** and **Q capture**: the heart of end-to-end testing.
3. **N1 database core + SQL**, **N2 non-SQL**, **A/B messaging** (A running).
4. **R e2e assertions + report**, **N3 database UI + `pm.db`**.
5. **O plugin system**.
6. **I desktop polish**, **G engine partials**, **H scripting**, **M distribution**, **C SOAP/imports**, **F perf/monitors**, **K VCS**.
7. Then: **D API design**, **E visual flows**, **J interceptor**, **L AI assistant**, Python scripting.

## Added 2026-12-02: gaps found in the master requirements

The user's master requirements (full-stack testing platform) were compared with the catalog.
Already covered or planned items are not repeated here. New lanes:

| # | Lane | Features | Owns | Allowed deps |
|---|---|---|---|---|
| S | Test generation + spec diff | test.generate, api.breaking, ai.mcp-tests | `crates/rigel-spec` (shared with lane D: coordinate; S owns `generate/` and `diff/`), CLI `rigel generate`, `rigel spec diff`, MCP tools | none |
| T | Runner scale + CLI | test.parallel, test.send, test.code-first | `crates/rigel-engine/src/runner.rs` (after lane P), `crates/rigel-cli` (`send`, `test`), code-first loader in `rigel-script` | none (TypeScript via a strip-types transform written in Rust, or esbuild if installed; report) |
| U | Infra + auth testing | test.network, test.auth-security | `crates/rigel-engine/src/checks/**`, `pm.dns`, `pm.tcp`, `pm.tls` script APIs, CLI `rigel check` | `hickory-resolver` (DNS lookups) |
| V | External secrets | vars.external-secrets | `crates/rigel-secrets` providers: Vault (HTTP), AWS SM (SigV4), Azure KV (OAuth2), GCP SM (JWT) | none |
| W | Benchmarks + supply chain | run.bench, dist.sbom | `benches/**`, `scripts/bench/**`, release workflow SBOM (cargo-cyclonedx in CI only), signing with sigstore/cosign in CI | none in the product |
| X | Project docs (Opus) | — | `docs/PROJECT_AUDIT.md`, `docs/COMPETITIVE_ANALYSIS.md` (Postman, Bruno, Insomnia, Hoppscotch, Yaak, HTTPie, Hurl, Schemathesis, k6, Playwright, Mailpit), threat model in `SECURITY.md`, `docs/decisions/` ADRs for past decisions (gpui over Tauri/iced, TOML format, QuickJS, Apache-2.0, e2e focus), `docs/TESTING_STRATEGY.md` | none |

Launch order: X can run any time (docs only). S and U after the current wave; T after lane P
merges; V and W with the later batch.

## Added 2026-12-02: desktop-first, lean-baseline direction

| # | Lane | Features | Owns | Allowed deps |
|---|---|---|---|---|
| Y | Capability modules + budgets | ext.capabilities | cargo features per capability in `rigel-cli` and `rigel-desktop` (`db`, `messaging`, `queues`, `capture`, `browser`, `perf`, `server-client`); a lean default desktop build plus an "all" build; `rigel capabilities` listing; on-demand provisioning helper (download + checksum verify + cache, e.g. Playwright browsers); budgets in `ARCHITECTURE.md` (binary size, startup, idle memory) enforced by a CI job | none |
| E+ | Workflow engine (extends lane E) | run.dag, test.debugger | `crates/rigel-flow`: DAG scheduler with bounded concurrency, per-step deadlines/retries/resource limits, checkpoint + resume, cancellation, step events; debugger protocol (breakpoints, pause/step/resume, inspect) used by the desktop flow designer and the CLI (`rigel run --debug`) | none |

Server-side additions are in `wave9-server.md` (S5: artifacts, heartbeats; S4: desktop team client).

Measured so far: release `rigel` grew from 31.4 MB to 34.9 MB with MQTT/AMQP/NATS. Lane Y
moves such modules behind features so the default build stays lean.

## Added 2026-12-02: workspace trust (from the project audit)

The audit (`docs/PROJECT_AUDIT.md`, `SECURITY.md` threat model) found two gaps. A request file
can set its own proxy and `verify_tls = false`, so a hostile collection can route traffic and
credentials through an attacker's proxy. And scripts from untrusted collections run without any
prompt.

| # | Lane | Features | Owns | Allowed deps |
|---|---|---|---|---|
| TR | Workspace trust | sec.workspace-trust (closes the http.proxy and script.sandbox defects) | trust store in `rigel-workspace` (trusted roots, by path + git remote); restricted mode enforced in the engine (`RunOptions`/`SendOptions`: no scripts, ignore request-level network/TLS overrides, no file parts); desktop trust banner and prompt; CLI `--trust`/`RIGEL_TRUST` for CI; MCP inherits restricted mode unless configured | none |

TR runs early: right after the current lanes, before more script-facing features land.

## Desktop polish backlog for lane I (from wave-7 lane 6 screenshots)

- Runner sheet: the "ENVIRONMENT" label wraps ("ENVIRONMEN / T"); widen the label column or
  let it size to content.
- Console drawer: the search placeholder is clipped ("Search cor"); give the field a minimum
  width.
- History is in-memory only; persist it per collection in app data.
- Key bindings and Escape-to-close are untested in the running app (only compiled); verify them
  with real key events.

## Variables UX (requested 2026-12-02; goes to the next desktop lane after the integration lane)

- `gui.var-inline-edit`: like Postman, clicking or hovering a `{{var}}` anywhere (URL, params, headers,
  body, auth fields) opens a popover: current resolved value, which scope it comes from, the value in
  every scope (global, collection, environment, data, local), edit in place with a scope picker,
  "create variable" for unresolved names, secrets masked with a reveal toggle. Saves through
  rigel-model without blanking secrets or references.
- `vars.choices`: a variable may declare `choices = ["https://dev…", "https://staging…"]` (and an
  optional `multi = true`) in collection/environment TOML. The UI shows a dropdown in the env editor,
  the variable popover and the request bar; single choice sets the value; multiple choices run the
  request or collection once per selected value (a matrix), reported per value. CLI:
  `rigel run --var base_url=dev,staging` runs the matrix. Engine: choices are validated (a value not in
  the list is a warning) and exposed to scripts as `pm.variables.choices("name")`.

## Bugs found by the showcase (2026-12-02)

- `script.pm-request`: `pm.request.body.update(...)` in a pre-request script does not change the
  body that is sent (showcase works around it with a `{{person}}` variable).
- `db.core`: `rigel db query --file` with several statements fails ("no such table"): later
  statements are prepared before the first runs. Execute statements one by one.
- `rigel send` does not resolve `vault://`-style secret references yet (TODO in `cmd_send.rs`).
- `send_limit_and_deadline_apply` (engine `tests/script_host.rs`) is flaky on loaded machines.

All four fixed: `pm.request.body.update/raw` now change the sent body (also when the request has no body);
`rigel db query --file` splits statements (dialect-aware) and runs them one by one (`--all-results`);
`rigel send` resolves and masks secret references; `send_limit_applies` / `send_deadline_applies` replace the
flaky combined test (the 500 ms script deadline had denied extra sends under load).

## Bugs found by the E2E suite (2026-12-02)

All five are fixed (2026-12-02); their tests are no longer ignored.

1. FIXED `net.collection-settings`: `[network]` in `rigel.toml` (proxy, TLS, CA bundles) is never applied by
   `rigel run`: `RunOptions.network` stays `None` (`crates/rigel-cli/src/main.rs` ~624).
   Repro: `cargo test -p rigel-cli --test e2e_settings -- --ignored collection_level_network`.
2. FIXED `runner.folder-select`: `rigel run --folder no-such-folder` runs nothing and exits 0 (green). Should be an error.
   Repro: `cargo test -p rigel-cli --test e2e_negative_space -- --ignored selecting_a_folder`.
3. FIXED `runner.data`: `rigel run -d empty.csv` (header only) runs nothing and exits 0. Should be an error.
4. FIXED `script.unhandled-rejection`: `Promise.reject(...)` outside `pm.test` is swallowed; the run is green.
5. FIXED `desktop.runner-data`: the runner panel ignores the data file's row count. `RunConfig::to_options`
   passes `iterations.max(1)`, so a 2-row CSV runs once (the CLI passes 0 = one per row).
   Repro: `cargo test -p rigel-desktop -- --ignored runner_data_file_rows_drive`.

Observations: config errors (missing collection, bad TOML, policy refusal) exit 4, usage errors exit 2, test
failures and transport errors exit 1 (CLI docs: 0 ok, 1 tests, 2 usage, 3 network/IO, 4 config), which differs from
the "2 on errors" in the brief. `--parallel 1` is still concurrent for folders with `parallel = true`.
