# Rigel product audit

Audit date: **2026-12-04**. Base commit: **`bad52e1`** (`main`). Fixes that landed after the
base commit, in the same session, are marked "Fixed in `<hash>`".

This audit supersedes [`docs/PROJECT_AUDIT.md`](../PROJECT_AUDIT.md) (2026-12-02, `5fa2aa0`).
That file is now a historical snapshot: its crate count, line counts, scorecard and "missing"
list are out of date (see DOC-14). The work plan that follows from this audit is in
[`REMEDIATION_ROADMAP.md`](REMEDIATION_ROADMAP.md).

**Method.** Six independent read-only code audits (security, databases, messaging and
protocols, workflows and CLI parity, desktop UX, documentation) plus web research on database
and messaging tools. Each finding is marked **Verified** (the code path was traced end to end)
or **Suspected** (the code allows it, but the effect depends on runtime, driver or server
behaviour that was not exercised). Where two audits gave different severities for the same
problem, or a range such as "Low-Medium", this document uses the highest level given.

**Baseline gates on `bad52e1`.**

| Gate | Result |
|---|---|
| `cargo fmt --check` | pass |
| `cargo clippy --workspace --all-targets -- -D warnings` | exit 0. Non-fatal warnings: unused `workspace.package` fields `repository`/`homepage`/`authors`; unused dependencies `anyhow` and `indexmap` reported by a manifest lint in `rigel-messaging`/`rigel-model`; 2 deprecated `std::usize::MAX` uses; future-incompat notices for `block v0.1.6` / `proc-macro-error2` |
| `cargo nextest run --workspace` | 2923 passed, 6 skipped, 0 failed |
| Live-service suites (`RIGEL_TEST_SERVICES`, `RIGEL_DOCKER_TESTS`) | **not run**. Docker services were not started in this audit |

**Owner scope decisions (not defects).** Server and enterprise are paused
([ADR 0019](../decisions/0019-git-native-team-mode.md), git-native team mode). AI/MCP is
release 2.0 ([ADR 0016](../decisions/0016-ai-features-in-release-2.md)). This audit treats both
as deliberate deferrals. It does report where the documentation still contradicts them
(DOC-01, DOC-02).

---

## 1. Summary

**Verdict.** The engine and the CLI are broad and well tested. `rigel run` can already drive a
full cross-system flow: an HTTP call, a SQL check, a Kafka consume, a Redis read, a Loki query,
a trace check and one report. The test suite is large (2923 passing) and the gates are green.

The product is **not yet one coherent workbench**:

- **The desktop cannot run the database, messaging and protocol steps the CLI runs.** The
  backends for `pm.db`, `pm.messages` and `kind = "db" | "kafka" | "message"` items live inside
  the `rigel-cli` binary crate. Every desktop entry point (Send, Runner, Runs, Load) fails these
  steps with a misleading "add databases/<name>.toml" message (WF-01). Six entry points each
  build their own `RunOptions`, with different subsets of services (WF-02).
- **Connections are configured in seven formats** with three secret conventions. The same
  Redis or Kafka server is set up two or three times, and some formats save passwords in plain
  text (UX-01).
- **Safety rules differ per surface.** "Production" means three different things in the CLI,
  the desktop DB window and the integrations (DB-03). Trust gates cover collection runs but
  not the desktop DB window, `rigel db`, fixtures or several protocol TLS flags (SEC-08,
  SEC-10, SEC-11). Live message views and test waits delete or dead-letter real messages
  (MSG-01).

Five P0 findings were fixed during this session: CI false green on untrusted runs (SEC-07),
`{{vars}}` pasted into DB item SQL (DB-01), mock `body_file` path traversal (SEC-01), code-first
tests in restricted trust (SEC-03), and plain secret variables in reports (SEC-05). Five more
landed after the audit was written: DB secrets only from `RIGEL_SECRET_<NAME>` (part of
SEC-08), one-shot production confirmation (DB-02), fixtures honour `allow_writes` (part of
DB-04), the desktop AMQP view no longer consumes (part of MSG-01), and per-send network
settings (SEC-09). The table below shows what is still open.

**Top 10 open risks.**

| # | ID | Risk | Severity |
|---|---|---|---|
| 1 | WF-01 | Desktop Send/Runner/Runs/Load cannot run DB, Kafka, message or protocol steps; the flagship e2e flow works only in the CLI | Critical |
| 2 | SEC-08 | The desktop DB window, `rigel db` and fixtures have no trust gate: a cloned collection's `databases/*.toml` chooses the host and `[ssh]` bastion (the arbitrary env-var read is fixed in `7a860e4`) | High |
| 3 | MSG-01 | Desktop cloud-queue views redeliver messages until they dead-letter; `pm.messages` SQS waits delete every non-matching message (the AMQP view is fixed in `62000fb`) | High |
| 4 | DB-04 | Fixtures skip the production confirmation (DB-02 and the `allow_writes` part of DB-04 are fixed) | High |
| 5 | DB-03 | Production detection differs between CLI, desktop and fixtures; `rigel db query -e production --allow-writes` runs with no prompt | High |
| 6 | SEC-10, SEC-11 | Kafka profile `insecure_skip_verify` and realtime/gRPC `insecure` flags apply without trust (SEC-09 is fixed in `173cbb2`) | Medium |
| 7 | DB-05, DB-07 | SQL Server read-only relies on a denylist that misses `DENY`, `DBCC`, `OPENQUERY` and others; Redis `EVAL` bypasses the "never" list | High |
| 8 | COR-01 | `rigel run` has no default request timeout and no Ctrl-C handling; a stalled server hangs CI for hours and Ctrl-C loses teardown and reports | High |
| 9 | PERF-01 | Desktop Kafka/messaging views use an unbounded channel and a log capped by line count only; a large topic can exhaust memory on 8-16 GB laptops | High |
| 10 | WF-10 | Live-service suites never run in CI, and no test drives one cross-system flow from both CLI and desktop; "done" rows for DB drivers, Kafka auth and cloud queues have no live evidence | Medium |

---

## 2. Current architecture as built

### Crate map

Approximate lines of Rust per crate or app (test code included), about **370k lines** in total.

| Crate / app | Lines | Role |
|---|---|---|
| `apps/rigel-desktop` | 105.8k | gpui 0.2.2 desktop app |
| `rigel-engine` | 38.8k | Variables, templating, HTTP, auth, runner, `send_one`, GraphQL, code-first tests, protocol item dispatch |
| `rigel-server` | 33.4k | Team server (paused, ADR 0019) |
| `rigel-cli` | 27.7k | `rigel` binary; also holds `DbHub`, `MessageHub`, `e2e_protocols`, integrations wiring |
| `rigel-import` | 14.1k | Importers and exporters |
| `rigel-app-core` | 11.9k | GUI-independent editor engine and view-model |
| `rigel-spec` | 9.9k | API spec lint, diff, docs, test generation, contract |
| `rigel-vcs` | 8.6k | Git, GitHub/GitLab/Bitbucket/Azure providers, semantic diff and merge |
| `rigel-mcp` | 5.5k | MCP server (AI/MCP is release 2.0, ADR 0016) |
| `rigel-script` | 5.0k | QuickJS `pm.*` and RustPython scripting |
| `rigel-db` | 4.9k | SQL drivers (Postgres, MySQL, SQLite, SQL Server), write classifier, SSH tunnel |
| `rigel-model` | 4.6k | Data model and TOML format |
| `rigel-integrations` | 4.3k | Storage (S3), logs (Loki/Elastic), traces (Jaeger/Tempo), browser (CDP) |
| `rigel-stream` | 4.0k | Kafka (rdkafka), Schema Registry, MSK IAM |
| `rigel-messaging` | 3.9k | AMQP, NATS, MQTT |
| `rigel-update` | 3.8k | Auto-update |
| `rigel-realtime` | 3.7k | WebSocket, SSE, Socket.IO, GraphQL over WebSocket |
| `rigel-capture` | 3.6k | SMTP, webhook and SMS capture servers, proxy |
| `rigel-queues` | 3.3k | SQS, SNS, Pub/Sub, Service Bus, Redis client, AWS credentials |
| `rigel-policy` | 3.2k | Send policy |
| `rigel-codegen` | 2.9k | Code snippets |
| `rigel-plugin` | 2.8k | WASM plugins |
| `rigel-workspace` | 2.7k | Loader, index, session, trust store |
| `rigel-db-nosql` | 2.6k | MongoDB, Redis, DynamoDB adapters |
| `rigel-secrets` | 2.5k | Keychain and secret references |
| `rigel-mock` | 2.5k | Mock server |
| `rigel-testkit` | 2.3k | Test helpers |
| `rigel-grpc` | 2.0k | Dynamic gRPC client |
| `rigel-diag` | 1.5k | Diagnostics, problem reports |
| `rigel-runner` | 1.5k | Runner agent |
| `rigel-secretscan` | 0.6k | Secret scanner |

### Run entry points and what each wires

Six separate `RunOptions` constructions exist (WF-02). Source: workflow audit parity table.

| Capability | CLI `rigel run` | Desktop Send (`exec.rs`) | Desktop Runner panel | Desktop Runs panel | `rigel-runner` agent | MCP run |
|---|---|---|---|---|---|---|
| `pm.db` / `kind="db"` | Y (`main.rs:881-883`) | N | N | N | N | N |
| `pm.messages` / `kafka`, `message` items | Y (`main.rs:884-886`) | N | N | N | N | N |
| ws/grpc/sse items (`protocols`) | Y (`main.rs:887`) | own tab | N | N | N | N |
| `pm.storage/logs/traces/browser` | Y (`main.rs:876-878`) | N | N | Y (`runs/exec.rs:116-125`) | N | N |
| `pm.mail/webhook/sms` (capture) | Y `--capture` | Y if Inbox running | Y (option) | Y (`config.capture`) | N | N |
| Capture globals `rigel_http_base` etc. | Y (`main.rs:757-760`) | N | N | N | – | – |
| `pm.vault` / `vault://` refs | Y (`main.rs:891`) | Y (`exec.rs:260`) | N | N | N (job secrets) | Y |
| Keychain secret values | `RIGEL_SECRET_<KEY>` env | Y (`app.rs:662`) | N (`host.rs:729`) | N (`runs/exec.rs:71`) | job secrets | ? |
| Policy guard | Y `--policy` | Y (`exec.rs:259`) | N | N | Y | Y |
| App network prefs (proxy, CA, client cert) | n/a | Y (`app.rs:532`) | N | N | n/a | n/a |
| Cancel | none (no Ctrl-C handler) | drop | drop future, no teardown | drop future, no teardown | `cancel` flag, teardown runs | none |
| Reporters | cli/json/junit/html/markdown | – | json/junit/html | json/junit/html (markdown skipped) | – | – |

`rigel send` wires `pm.db` and `pm.messages` (`cmd_send.rs:772,775`). The desktop Load panel
builds its own options too (`panels/load/mod.rs:532`).

---

## 3. Capability matrix

Legend: Y yes, N no, P partial, – not answered by the inputs. "Shared engine" means the
desktop and the CLI run the same backend code for this system in collection runs. "Step" means
it can be a collection item. "Live" means tests against a real service.

| System | Impl | Desktop UI | CLI | Shared engine | Step | Scripting | Assertions | Secrets | Errors | Auto tests | Live tests | Known limits |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| HTTP | Y | Y request tab | Y `run`, `send` | P: same `send_one`; runners build different options (WF-02) | Y | Y `pm.*` | Y | Y keychain, refs; desktop runners skip both (WF-02) | Y | Y wiremock | n/a | No default timeout (COR-01); body buffered to 512 MiB (PERF-10) |
| GraphQL | Y | Y | Y | P | Y (HTTP item) | Y | Y | HTTP auth | Y | Y wiremock | n/a | Introspection ignores vars/auth/network (COR-08) |
| gRPC | Y tonic | Y proto tab | Y `grpc` | P: `Protocols` only in CLI | Y (CLI only) | JS + status | JS | metadata, mTLS | – | Y in-process tonic | n/a | `insecure` not trust-gated; proto path not contained (SEC-11) |
| WebSocket | Y | Y | Y `ws` | P | Y (CLI only) | JS on `messages[]` | JS | headers | – | Y in-process | n/a | Lagged frames dropped silently (MSG-11); no CA/proxy in desktop realtime (WF-08) |
| SSE | Y | Y | Y `sse` | P | Y (CLI only) | JS | JS | headers | – | Y in-process | n/a | as WebSocket |
| Socket.IO | Y v4 | Y | Y | P | Y (CLI only) | JS | JS | headers | – | Y in-process | n/a | as WebSocket |
| Kafka | Y rdkafka | Y browse, produce, consume, lag | Y `kafka` | P: `MessageHub` in CLI only | Y (CLI only) | `pm.messages` `kafka:` | JS, CLI filter | SASL, OAuth, MSK IAM (env only); literal `sasl_password` possible | – | Y unit, wiremock | opt-in, plaintext broker only | Two profile dirs (WF-07); `insecure_skip_verify` ungated (SEC-10); `--commit` can rewind (MSG-04); desktop memory (PERF-01) |
| Schema Registry | Y Avro, Protobuf, JSON Schema | P URL only | Y | P | P | `publish({schema})` | decode-error field | basic, bearer | – | wiremock | none | Cache never evicts (MSG-10) |
| AMQP | Y lapin | Y | Y `amqp` | P | Y `amqp:` (CLI only) | `pm.messages` | JS | user/pass | – | Y unit | testenv opt-in | Consuming is destructive (MSG-01) |
| NATS | Y core + JetStream | P core only | Y incl. JetStream | P | Y core only | `pm.messages` | JS | token, NKey, creds | – | Y unit | testenv opt-in | JetStream CLI only (MSG-08); reconnects invisible (MSG-07) |
| MQTT | Y 3.1.1 only | Y | Y `mqtt` | P | Y (CLI only) | `pm.messages` | JS | user/pass, mTLS | unclear on oversize | small payloads only | testenv opt-in | 10 KiB packet limit (MSG-03) |
| Redis pub/sub, streams | Y | P no streams view | Y | P | Y `redis:` | `pm.messages` | JS | URL creds | – | Y | testenv opt-in | Same server configured twice (UX-01) |
| SQS / SNS | Y | Y | Y | P | SQS wait (deletes); SNS publish only | `pm.messages` | JS | keys, env, credentials file; no SSO/IMDS | – | wiremock | none | Waits delete non-matching messages (MSG-01) |
| Pub/Sub | Y | Y | Y | P | publish only | publish only | n/a | SA JWT, token | – | wiremock | none | No wait source (MSG-09) |
| Service Bus | Y | Y | Y | P | publish only | publish only | n/a | SAS only | – | wiremock | none | Live view redelivers to DLQ (MSG-01) |
| Postgres | Y sqlx | Y | Y `db` | P: `DbHub` in CLI only | Y (CLI only) | `pm.db` | JS | `password_var` + env fallback (SEC-08) | good (`describe_sqlx`) | Y unit | `live-db` opt-in, not in CI | TLS unverified by default (DB-11); no connect timeout (DB-14); `set_config` (DB-06) |
| MySQL | Y sqlx | Y | Y | P | Y (CLI only) | `pm.db` | JS | as Postgres | good | Y unit | opt-in, not in CI | `/*! */` comments (DB-06); TLS default (DB-11) |
| SQLite | Y | Y file picker | Y | P | Y (CLI only) | `pm.db` | JS | file | good | Y real file | Y in CI | Absolute paths saved (DB-17) |
| SQL Server | Y tiberius | Y | Y | P | Y (CLI only) | `pm.db` | JS | SQL auth, ADO string | raw tiberius text | Y unit | opt-in, not in CI | Classifier-only read-only (DB-05); `execute` not cancellable (DB-13); ADO URL bypasses tunnel (DB-16) |
| MongoDB | Y | Y | Y | P | P JSON text | find, aggregate, get | JS | URI, user/pass | anyhow chain | Y | `RIGEL_DOCKER_TESTS` opt-in | Truncation lost (DB-08); no cancel; no `maxTimeMS` |
| Redis (KV) | Y | P preview broken (DB-09) | Y | P | P | `pm.db.get` = GET only | JS | ACL | anyhow | fake RESP server | e2e_stack opt-in | `EVAL` not banned (DB-07); whole values in memory (DB-12) |
| DynamoDB | Y SigV4 | P preview broken (DB-09) | Y | P | P | get, find | JS | keys, env, profile | type + message | wiremock | e2e_stack opt-in | `LastEvaluatedKey` dropped (DB-08) |
| S3 storage | Y | config only (raw TOML) | via `run` scripts | P: Runs panel only | N script-only | `pm.storage` | JS | `*_var` | – | – | e2e_stack opt-in | No browse or test UI (UX-03) |
| Loki / Elastic | Y | config only | via `run` | P | N | `pm.logs` | JS | `*_var` | – | – | e2e_stack opt-in (Loki) | No query view (UX-03) |
| Jaeger / Tempo | Y | config only | via `run` | P | N | `pm.traces` | JS | `*_var` | – | – | e2e_stack opt-in (test posts its own span) | Needs `--correlate`; desktop Runner has none |
| Capture (mail, webhook, SMS) | Y | Y Inbox | Y `capture`, `--capture` | P: globals CLI only (WF-05) | N script-only | `pm.mail/webhook/sms` | JS | – | – | Y `showcase.rs` offline in CI | n/a | Inbox per-event work (PERF-08) |
| Mock server | Y | Y Mock sheet | Y `mock` | P: `pm.mock` CLI only | N | `pm.mock` (CLI `--mock`) | `test.mock-verify` | – | – | – | n/a | No Host-header check (SEC-02) |

---

## 4. Findings

Each finding has: Severity, Status, Evidence, User impact, Recommended fix, Dependencies.
Evidence is quoted from the audit inputs.

### 4.1 Security

#### SEC-01 Mock server served any local file through `body_file`
- **Severity:** High. **Status:** Fixed in `731ce91` (Verified before the fix).
- **Evidence:** `crates/rigel-mock/src/lib.rs:338`, in `collect()`:
  `Some(f) => std::fs::read(root.join(f)).unwrap_or_default(),`. `Example::body_file`
  (`crates/rigel-model/src/lib.rs:994`) comes from the request TOML. Callers: `rigel mock`
  (`crates/rigel-cli/src/cmd_mock.rs:264`) and the desktop Mock panel
  (`apps/rigel-desktop/src/panels/traffic/mock.rs:546`). `cmd_mock` works out trust
  (`cmd_mock.rs:330`) but never passes it to `Mock::new`.
- **User impact:** A hostile repository could serve `~/.ssh` keys or cloud credentials over the
  mock's HTTP port, bypassing restricted mode.
- **Fix (landed):** paths that leave the collection, including through symlinks, now serve a
  short refusal. The Host-header part is still open (SEC-02).
- **Dependencies:** none.

#### SEC-02 Mock server has no Host-header check (DNS rebinding)
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** security audit F1: "the mock has no Host-header check, so a web page using DNS
  rebinding can read it". The capture HTTP server exposes no read API
  (`capture/src/http.rs:115-187`), so rebinding there can only inject entries.
- **User impact:** A web page can read mock responses served on loopback.
- **Fix:** Validate the Host header against loopback names in the mock and the capture HTTP
  server.
- **Dependencies:** none.

#### SEC-03 Code-first test files ran in restricted trust
- **Severity:** High. **Status:** Fixed in `0ab32c6` (Verified before the fix).
- **Evidence:** `crates/rigel-engine/src/codefirst.rs:262` hard-coded `run_scripts: true`;
  `run_test_files` / `run_file` never checked `opts.trust`. The desktop `start_tests`
  (`apps/rigel-desktop/src/panels/runner/options_ui.rs:371-425`) called
  `Runner::default().run_test_files(...)` with no refusal. The CLI already refused
  (`crates/rigel-cli/src/cmd_test.rs:171`).
- **User impact:** "Run tests" on an untrusted collection ran attacker JS or Python that could
  read secret variables and send them with `pm.sendRequest` or `rigel.send`.
- **Fix (landed):** the engine fails every file with the reason in restricted runs (fix is in
  the library, so it covers the desktop).
- **Dependencies:** none.

#### SEC-04 `rigel test` decides trust for one directory only
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** `crates/rigel-cli/src/cmd_test.rs:155-176` decides trust for `--collection` or
  `roots[0]`; test files from every root in `args.paths` are loaded and run (`:128-147`).
- **User impact:** `rigel test trusted/ untrusted/` runs the untrusted directory with full trust.
- **Fix:** Decide trust per root (or per file's collection root).
- **Dependencies:** none.

#### SEC-05 Plain secret variables leaked into reports and console
- **Severity:** High. **Status:** Fixed in `3612aa0` for CLI `run` and `send` (Verified before the
  fix). Desktop residual: SEC-06.
- **Evidence:** `crates/rigel-cli/src/main.rs:1017-1033` masked only
  `if let Some(res) = &secret_resolver`; `cmd_secrets::resolver_for`
  (`crates/rigel-cli/src/cmd_secrets.rs:67-76`) returns `None` unless a variable holds a
  reference. Only HAR (`main.rs:1028`) and `--save-results` (`run_store.rs:453`) used
  `runtime.secrets`. The engine did not scrub `result.console`, `tests[].error` or `result.url`
  (`single.rs:942`, `1067`, `1141`).
- **User impact:** Secrets in URLs, `console.log` or assertion names were written in clear text
  to JUnit, HTML, JSON and Markdown reports and stdout.
- **Fix (landed):** run and send now always mask every known secret value; regression test in
  `crates/rigel-cli/tests/secrets_cli.rs`. Masking inside `Runner::run_full` (suggested by the
  security audit) was not done.
- **Dependencies:** none.

#### SEC-06 Desktop Runner streams `results.ndjson` with an empty secret list
- **Severity:** Low. **Status:** Suspected.
- **Evidence:** `runner/mod.rs:241` `RunWriter::begin(.., Vec::new())`. Secrets added by scripts
  are masked only by the response sink (`runner.rs:461-463`) and the final summary.
- **User impact:** Streamed `results.ndjson` lines (for example `console`) may contain secrets.
- **Fix:** Pass the run's secret list through the shared run builder (WF-01).
- **Dependencies:** WF-01.

#### SEC-07 CI false green: untrusted checkout skipped every script and exited 0
- **Severity:** Critical. **Status:** Fixed in `211e73d` (Verified before the fix). Report
  labelling still open (see COR-02).
- **Evidence:** `crates/rigel-cli/src/cmd_trust.rs:39-45` `decide()` returns `Restricted` on a
  fresh runner. `main.rs:1054-1057` computed `incomplete`, but `ok = summary.success() &&
  baseline_ok` (`:1233`) ignored it. `integrations/github-action/action.yml` set no `--trust` and
  no `RIGEL_TRUST`. The Markdown header (`report_md.rs:27-30`) printed a pass mark.
- **User impact:** Every pipeline built from the official action reported success with zero
  assertions.
- **Fix (landed):** a run whose scripts were skipped by restricted trust exits 1 with a message
  naming `--trust`; the GitHub Action has a `trust` input (default **false**). Still open:
  showing "restricted / N scripts skipped" in Markdown, JUnit and HTML; the desktop "Copy CLI
  command" (`panels/runs/model.rs:15-17`) still omits trust.
- **Dependencies:** none.

#### SEC-08 Database connection files read any process env var as a password; DB window, `rigel db` and fixtures have no trust gate
- **Severity:** High. **Status:** Fixed: `7a860e4` (only `RIGEL_SECRET_<NAME>` is read), `c95da7f` (`rigel db` trust gate, ssh argv), `13bc6c0` (desktop DB window, tabs and fixtures trust gate, from the peer database lane).
- **Evidence:** `crates/rigel-db/src/config.rs:268-286` `ResolveContext::secret` falls back to
  `std::env::var(format!("RIGEL_SECRET_{name}"))` and then `std::env::var(name)`. `host`, `port`,
  `kind`, `options.endpoint` and `ssh.*` also come from the file. The desktop DB context
  (`apps/rigel-desktop/src/proto_tab.rs:98-112`, `panels/database/conn.rs`) carries no trust
  level; Test connection is `conn.rs:236-243`. `rigel db` (`crates/rigel-cli/src/cmd_db.rs:162`)
  and the fixtures runner have no trust check. `[ssh]` runs the system `ssh` with
  `StrictHostKeyChecking=accept-new` (`tunnel.rs`). Collection runs and `pm.db` are gated
  (`single.rs:829`, `single.rs:1407`). The same bare-name pattern is in
  `crates/rigel-integrations/src/config.rs:284`, which is trust-gated.
- **User impact:** One click on a hostile collection's database sends `AWS_SECRET_ACCESS_KEY` or
  `GITHUB_TOKEN` to an attacker host (Postgres cleartext auth returns it in the clear). DynamoDB
  with `options.endpoint=http://attacker` can leak the session token. The file can also make
  `ssh` connect to an attacker host with the user's agent.
- **Fix:** Drop the bare `std::env::var(name)` fallback (allow `RIGEL_SECRET_*` only). Gate the
  DB window, fixtures and `rigel db` on workspace trust as the runner does; in restricted
  collections refuse connections (or confirm with host and user shown) and refuse `[ssh]`.
- **Dependencies:** SEC-18 (ssh argument hardening); SECURITY.md update (DOC-16).

#### SEC-09 A trusted collection's `[network]` stays on the shared desktop client
- **Severity:** Medium. **Status:** Fixed in `173cbb2` (Verified before the fix).
- **Evidence:** `crates/rigel-engine/src/single.rs:623-628` and `runner.rs:509-514` call
  `http.set_network(collection_net)` for trusted collections. `HttpClient::set_network`
  (`crates/rigel-engine/src/http.rs:640`) replaces the setting inside an `Arc<Inner>` shared by
  every clone. The desktop passes `network: None` (`apps/rigel-desktop/src/exec.rs:247-264`) and
  uses one app-wide client (`proto_tab.rs:245`, `app.rs:532`). Nothing restores app preferences.
  `set_base_dir` behaves the same way.
- **User impact:** After one send from trusted collection A (`verify = false`, or a proxy with
  credentials), later sends from restricted collection B go out with TLS verification off or
  through A's proxy. Concurrent sends race on `network` and `base_dir`.
- **Fix:** Pass network settings per send (an argument to `send_filtered`); never mutate the
  shared client per collection.
- **Dependencies:** none.

#### SEC-10 Kafka profile `tls.insecure_skip_verify` bypasses the trust gate
- **Severity:** Medium. **Status:** Fixed in `74bd54d`: refused unless `--insecure`
  (`rigel kafka`); trusted run steps honour it, as trusted HTTP honours `verify_tls = false`. Reported by the security (F13) and
  messaging (F5) audits.
- **Evidence:** `crates/rigel-stream/src/config.rs:354-356` sets
  `enable.ssl.certificate.verification=false` when `insecure_skip_verify` is true. The same key
  in `[properties]` needs `ProfileTrust::allow_insecure_properties` (`config.rs:198-204`,
  `:364-367`). The desktop loads `kafka/*.kafka.toml` (`kafka/mod.rs:201-205, 322-324`) with
  `allow_insecure_properties: false` (`kafka/session.rs:21-28`); `pm.messages` (`e2e_messages.rs`
  `kafka_profile`) is the same.
- **User impact:** An untrusted profile silently turns off broker certificate checks, exposing
  SASL credentials or MSK IAM tokens to a MITM.
- **Fix:** Apply the same `ProfileTrust` flag to `insecure_skip_verify`; warn in `warnings()`.
- **Dependencies:** none.

#### SEC-11 Realtime, gRPC and messaging `insecure` flags and gRPC proto paths ignore trust
- **Severity:** Medium. **Status:** Fixed in `74bd54d` and the follow-up. Correction: `rigel run`
  already refuses every non-HTTP item when untrusted (`crates/rigel-engine/src/single.rs`, "item
  refused: workspace not trusted"), so the CLI items were never reachable untrusted. Desktop
  realtime and gRPC views now refuse an `insecure` that came from an untrusted saved item until
  the user picks it. Follow-up commit: the desktop messaging view does the same, and desktop
  gRPC resolves `.proto`/include/CA/cert/key paths against the collection and, untrusted, reads
  only files inside it. `rigel run` gRPC items are trusted-only, so their paths are not contained. Reported by the security (F10) and
  messaging (F9) audits.
- **Evidence:** `apps/rigel-desktop/src/panels/protocols/tab.rs:205-222`: only the Kafka view
  gets `ctx.trusted`. `insecure` is loaded from the request file
  (`panels/protocols/realtime/mod.rs:411`, `grpc/bound.rs:16`) and passed to
  `rigel-realtime/src/tls.rs:63` (`NoVerify`) and `rigel-grpc/src/connect.rs:118`. CLI items:
  `crates/rigel-cli/src/e2e_protocols.rs:86, 143, 192, 233, 268` pass `insecure` straight from
  the TOML. gRPC `proto` path joined without containment (`e2e_protocols.rs:278`; desktop the
  same).
- **User impact:** An untrusted request file opens connections with certificate checks off on
  Connect. Restricted mode's HTTP rule ("TLS overrides ignored") does not apply.
- **Fix:** Pass trust to every protocol view and item; when restricted, force
  `insecure = false` with the HTTP warning and refuse proto paths outside the collection.
- **Dependencies:** none.

#### SEC-12 Desktop OAuth token cache is shared across collections
- **Severity:** Medium. **Status:** Suspected (logic Verified, not exercised end to end).
- **Evidence:** One `Arc<TokenCache>` (`apps/rigel-desktop/src/app.rs:480`), passed to every
  send (`exec.rs:258`). Cache key (`crates/rigel-engine/src/auth/oauth2.rs:26-50`) hashes
  client_secret, password and refresh_token; for public clients these are empty.
- **User impact:** A hostile collection with the same public OAuth2 config gets a token from
  another collection attached to a request to its own host.
- **Fix:** Key the cache by collection root as well, or keep one cache per workspace.
- **Dependencies:** none.

#### SEC-13 Plugins verified by SHA-256 only, no publisher signature
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `crates/rigel-plugin/src/store.rs:133-161` and `:400` check `sha256` only; no
  signature code in `crates/rigel-plugin/src`. SECURITY.md open gap 11 and ADR 0009 call for
  signed packages. Plugin HTTP checks hostname only.
- **User impact:** A compromised download page that serves both the wasm and its hash is not
  detected.
- **Fix:** Ed25519 signatures with pinned publisher keys (as `rigel-update`), or document the
  gap; refuse private IPs for plugin HTTP unless granted.
- **Dependencies:** key-distribution ADR.

#### SEC-14 `rigel mcp --http` accepts any bind address; `--token` on argv
- **Severity:** Medium. **Status:** Fixed (non-loopback binds refused without `--allow-remote`, with a plain-HTTP warning; `--token` on argv remains, prefer `RIGEL_MCP_TOKEN`).
  The MCP feature area is release 2.0 (ADR 0016), but the command ships today.
- **Evidence:** `crates/rigel-cli/src/cmd_mcp.rs:16` (`http: Option<SocketAddr>`, no loopback
  check); `crates/rigel-mcp/src/lib.rs:79-84` (plain `axum::serve`).
- **User impact:** Plain HTTP on a network address; token visible in `ps`.
- **Fix:** Refuse non-loopback binds without `--allow-remote`; prefer `RIGEL_MCP_TOKEN` or a
  token file.
- **Dependencies:** none.

#### SEC-15 No SSRF guard for script sends
- **Severity:** Low. **Status:** Open (Verified; documented gap).
- **Evidence:** `crates/rigel-engine/src/net/address.rs:28` (`DenyPrivateAddresses`) is used only
  in `crates/rigel-engine/tests/net_extras.rs`. `pm.sendRequest` (`single.rs:1283-1323`) uses
  only the optional policy guard.
- **User impact:** Scripts can reach cloud metadata addresses.
- **Fix:** Block link-local and metadata addresses for script sends by default (opt-out per
  collection); offer `DenyPrivateAddresses` as a policy toggle.
- **Dependencies:** none.

#### SEC-16 Safety demo writes to the real trust store
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** `apps/rigel-desktop/src/panels/safety/demo.rs:56-63` calls `store.trust(...)` on
  `crate::trust::store()`. Runs only with `RIGEL_SAFETY_DEMO`.
- **User impact:** Demo paths under the shared `/tmp` on Linux become trusted.
- **Fix:** Use a temporary `TrustStore::at(...)`.
- **Dependencies:** none.

#### SEC-17 `Debug` derives on structs that hold credentials
- **Severity:** Low. **Status:** Open (Verified; no current leak path found). Also messaging F14.
- **Evidence:** `#[derive(Debug)]` on `rigel_model::Auth` structs (`lib.rs:299, 332, 373, 400,
  483, 545`), `KafkaSpec.sasl_password` (`kinds.rs:233`), `MessageSpec.secret` (`kinds.rs:309`),
  `TokenCache` (`auth/mod.rs:59-60`), `OAuthTokenData.token` (`rigel-stream/src/config.rs:389`),
  desktop forms (`kafka/model.rs:77`, `messaging/model.rs:162`, `realtime/model.rs:81`),
  `app-core NetworkSettings.proxy`.
- **User impact:** Latent: any future `{:?}` log leaks credentials.
- **Fix:** Hand-written redacting `Debug` or a `Secret<String>` newtype.
- **Dependencies:** none.

#### SEC-18 SSH tunnel argv: user and host can start with `-`
- **Severity:** Low. **Status:** Suspected (likely not exploitable). Reported by security F14
  and database F16.
- **Evidence:** `crates/rigel-db/src/tunnel.rs:121`:
  `a.push(format!("{}@{}", ssh.user, ssh.host));` with no `--`; `config.rs:217-224` does not
  validate either value.
- **User impact:** Defense in depth; `user = "-oProxyCommand=..."` becomes an option.
- **Fix:** Reject values starting with `-` or containing whitespace/control characters; add `--`.
- **Dependencies:** none.

#### SEC-19 Kafka and messaging item passwords saved as literal fields
- **Severity:** Low. **Status:** Suspected (no Debug print of a `Request` found). Also desktop C1.
- **Evidence:** `crates/rigel-model/src/kinds.rs:232-254` (`KafkaSpec.sasl_password`) and
  `:323-326` (`MessageSpec.secret`): "a literal value is saved as typed". Desktop warns only
  (`protocols/bind.rs:234-243`). Messaging profiles forbid literals (`e2e_messages.rs:31-43,
  288-295`); items do not.
- **User impact:** A password typed into a Kafka item ends up in git.
- **Fix:** Refuse to save literals that are not `{{var}}` or `vault://`; reuse `rigel-secretscan`.
- **Dependencies:** UX-01.

#### SEC-20 Dependency notes
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** `rdkafka` uses `ssl-vendored` (`crates/rigel-stream/Cargo.toml:21`; `openssl` in
  `Cargo.lock`), contradicting the threat-model line "rustls only (no OpenSSL)". Five
  rustls-webpki 0.102 advisories via rumqttc and RUSTSEC-2026-0620 are ignored with a
  "re-check by 2027-01-31" date. `grid 0.18.0` advisory remains (SECURITY.md open gap 8). `redis`
  is built with `tls-rustls-insecure`.
- **User impact:** Patch tracking for vendored OpenSSL; ignores expire.
- **Fix:** Update SECURITY.md (DOC-16); check that rumqttc never calls the 0.102 verifier;
  re-check ignores by the date.
- **Dependencies:** none.

#### Security: checked and found OK
- Trust store lives in the app config directory; missing store means nothing trusted
  (`crates/rigel-workspace/src/trust.rs:1-5,39-44,88-95`). Imports are not auto-trusted.
- Restricted mode in the engine: scripts off (`single.rs:656`, `runner.rs:578`), request
  `network`/`verify_tls` forced to defaults (`single.rs:758-787`), file and binary bodies refused,
  non-HTTP items refused (`single.rs:827-838`), collection `[network]` ignored, secret
  references refused (`secret_refs.rs:49`), `pm.db`/`pm.vault`/`pm.messages`/integrations
  refused (`single.rs:1407, 1453, 1490, 1525`). Preview follows the same rules. CLI `run`,
  `send`, `mock`, `load`, `test` call `cmd_trust::decide`. MCP uses explicit `--trust` roots.
- Secret blanking on save (`crates/rigel-model/src/fs.rs:444-453, 521-532`); DB files reject
  literal `password`, `url`, `connection_string` (`rigel-db/src/config.rs:507-513`).
- Redacting `Debug` exists for `ProxySettings`, `ClientCert`, `ConnectionSpec`, `MongoConfig`,
  `RedisConfig`, Kafka `SaslConfig`/`TlsConfig`/`RegistryConfig`, AMQP/MQTT configs, Vault, Azure,
  GCP, `AwsCredentials`, the desktop DB `Form`.
- No `tracing`/`log` outside `rigel-server`; no `dbg!`.
- Run store, HAR and MCP masking (`run_store.rs:273-300,453`, `cmd_har.rs:39-44`).
- TLS: rustls + aws-lc-rs, verification on by default (`rigel-engine/src/net/tls.rs:110-150`).
- QuickJS sandbox limits (`rigel-script/src/js.rs:77-90`), fixed host-call dispatcher, capped
  waits (`js.rs:432`) and `pm.sendRequest` (20 per script, 8 MiB). Python heap cap, deadline,
  recursion limit.
- Templating has no include, filesystem or env access (`template.rs:10,1167-1168`).
- Local listeners: OAuth redirect on loopback with state and PKCE; capture refuses non-loopback
  without `allow_remote`; mock defaults to `127.0.0.1`; MCP HTTP uses constant-time comparison.
- SQL guard: CTE writes, multiple statements, `SELECT ... INTO`, `COPY`, `CALL`, `DO`,
  `EXPLAIN ANALYZE`, `PRAGMA x = y`, unterminated input all treated as writes
  (`classify.rs:249-301`). SQLite opens read-only.
- NoSQL: Mongo refuses writes incl. `$out`/`$merge` before network use; Redis read-only is an
  allowlist.
- Kafka: dangerous librdkafka properties refused (`rigel-stream/src/config.rs:190-197`);
  `oauth_token_command` gated (`:322`).
- Fixtures name validation and 16 MB cap; runner bundles reject unsafe paths.
- Plugins: WASI with no inherited stdio, sockets or preopens beyond the grant.
- No `.env` auto-loading; secret scope derived from the canonical root path.

### 4.2 Data safety (databases and messaging)

#### DB-01 `{{vars}}` pasted into DB item SQL and JSON text
- **Severity:** High. **Status:** Fixed in `0546052` (Verified before the fix). Reported by the
  security (F7) and database (F2) audits.
- **Evidence:** `crates/rigel-engine/src/protocol.rs:75-88`: `resolve()` interpolated every string
  of the request, including `db.sql` (`rigel-model/src/kinds.rs:346-355`); `run_db`
  (`protocol.rs:219-236`) sent it verbatim.
- **User impact:** Values from API responses became SQL text (injection with `allow_writes`) or
  Mongo operators in NoSQL steps.
- **Fix (landed):** SQL statements with `{{variables}}` are refused with a message pointing at
  `params`; JSON statements for MongoDB, Redis and DynamoDB escape each value as JSON string
  content. Regression tests in `protocol.rs` and `preview_netlog.rs`. Not done: a lint warning
  in the desktop item editor.
- **Dependencies:** none.

#### DB-02 Desktop production-write confirmation is reused across re-runs
- **Severity:** High. **Status:** Fixed in `b158552` (Verified before the fix).
- **Evidence:** `apps/rigel-desktop/src/panels/database/mod.rs`: `run_stmts` (≈l.666-675) reads
  `confirmed`; `confirm_run` (l.956-972) sets it; the reset at l.790 is skipped for a superseded
  run because the completion closure returns early on `run_gen != gen_` (≈l.727, l.776). `launch`
  aborts and bumps `run_gen` (l.708-711). The library hook (`conn::open`) reads the same flag.
- **User impact:** After confirming one production write, pressing Run again while it runs
  executes another write (or the same one twice) with no confirmation.
- **Fix:** One-shot confirmation: compare-and-swap to false in `launch` and pass "approved" into
  `run_statements`; reset on supersede and abort.
- **Dependencies:** none.

#### DB-03 "Production" means different things on each surface
- **Severity:** High. **Status:** Open (Verified). Reported by the security (F12), database (F5)
  and desktop (C5) audits.
- **Evidence:** CLI `env_is_production` (`crates/rigel-cli/src/e2e_db.rs:39-41`) is
  `contains("prod")` (matches `preprod`, `product-demo`; ignores red). `rigel db query`
  (`crates/rigel-cli/src/cmd_db.rs:211-215`) uses `env_is_production: c.production` (flag only).
  Desktop `is_production` (`apps/rigel-desktop/src/panels/database/conn.rs:40-46`) uses red OR
  "prod" minus `preprod`/`non-prod`, and its comment claims "same rule as the send guard and the
  CLI". Desktop integrations (`coll_settings/integrations.rs:149-151`) use plain
  `contains("prod")`. Fixtures (`fixtures.rs:238`) check the connection name only. Each rule
  has unit tests (`tests_view.rs:269-274`); nothing checks they agree.
- **User impact:** `rigel db query coll main -e production --allow-writes --sql "DELETE …"` runs
  without a prompt. An environment marked red but named `live` is not production in
  `rigel run`. The CLI, which agents use, has no automatic production protection.
- **Fix:** Explicit `production = true` in the environment file, name and colour as fallback, one
  shared function used by CLI `db`, `pm.db`, desktop, fixtures, integrations, MCP and policy.
- **Dependencies:** environment model change.

#### DB-04 Fixtures runner bypasses read-only and the production guard
- **Severity:** High. **Status:** Fixed in `eba3d55` (`allow_writes` honoured) and `09804f8` (production-named or production-tagged connections refused outright, no confirmation path). The rule moves to the shared one in P1-05.
- **Evidence:** `apps/rigel-desktop/src/panels/coll_settings/fixtures.rs:236-260` `run_sql` calls
  `conn::open(&ctx, &cfg, true /*allow_writes*/, false /*production*/, AtomicBool::new(true)
  /*confirmed*/)` with no environment. Only check: `is_production(&conn, false)` on the
  connection name.
- **User impact:** Setup and cleanup SQL (DDL, DELETE) run against a connection whose file says
  `allow_writes = false` and that points at a production host.
- **Fix:** Respect `cfg.allow_writes` (or an explicit fixture opt-in); resolve with the active
  environment; apply the shared production rule (DB-03) with typed confirmation.
- **Dependencies:** DB-03; SEC-08 (trust gate).

#### DB-05 SQL Server read-only relies on a keyword denylist with gaps
- **Severity:** High. **Status:** Fixed in `77328b8` (classifier); SQL Server still has no server-side read-only mode.
- **Evidence:** `crates/rigel-db/src/mssql.rs:3-4` ("TDS has no session-level read-only switch").
  `classify.rs:55-106` (`WRITE_WORDS`) lacks `DENY`, `DBCC`, `DISABLE`, `ENABLE`, `UPDATETEXT`,
  `WRITETEXT`, `CHECKPOINT`, `RECONFIGURE`, `SEND`, `RECEIVE`, `END`. `SELECT 1 DENY SELECT ON
  dbo.t TO app` classifies as `ReadOnly`. `OPENQUERY`, `OPENROWSET`, `OPENDATASOURCE` hide
  statements in strings.
- **User impact:** On a read-only SQL Server connection, including production, these statements
  change permissions, identity seeds and triggers or consume Service Broker queues.
- **Fix:** Allowlist for MSSQL (one SELECT-family statement); reject pass-through functions;
  run reads inside `BEGIN TRAN ... ROLLBACK` with snapshot isolation; document that only a
  read-only login is a real boundary.
- **Dependencies:** none.

#### DB-06 Postgres `set_config` and MySQL executable comments escape read-only
- **Severity:** Medium. **Status:** Fixed in `77328b8` in the classifier (the bypass itself is still Suspected: not confirmed against a live database). Reported by security F6
  and database F15.
- **Evidence:** `classify.rs` lexes `set_config` as `SET_CONFIG`, not in `WRITE_WORDS`. Postgres
  read-only is the startup parameter `default_transaction_read_only=on`
  (`postgres.rs:63-64`) on one persistent connection (`sqlx_common.rs:92-100`).
  `pg_terminate_backend`, `pg_cancel_backend`, `dblink_exec`, `pg_advisory_lock` pass. MySQL:
  the lexer drops `/* */` (`classify.rs:137-155`) but MySQL runs `/*! ... */`; `SET SESSION
  TRANSACTION READ ONLY` (`mysql.rs:198-202`) does not cover `INTO OUTFILE`.
- **User impact:** A saved query can turn off the backstop for the session, then write, or kill
  other sessions.
- **Fix:** Deny `SET_CONFIG`, `PG_TERMINATE_BACKEND`, `PG_CANCEL_BACKEND`, `DBLINK%`, `LO_%`,
  `PG_ADVISORY%`, `PG_READ_*FILE`; treat `/*!` as code; wrap each read in
  `BEGIN READ ONLY ... ROLLBACK` or re-assert read-only per statement.
- **Dependencies:** live Postgres and MySQL to confirm.

#### DB-07 Redis "never" list bypassed by scripting; no empty-filter guard
- **Severity:** Medium. **Status:** Partly fixed in `085dd84` (scripts and admin commands banned in the driver and the desktop console); Mongo empty-filter update/delete needs `"all": true` (follow-up commit). **Open:** mass Redis DEL/UNLINK confirmation. Reported by security F15 and database F11.
- **Evidence:** `crates/rigel-db-nosql/src/redis_store.rs:59-76` `NEVER` lacks `EVAL`, `EVALSHA`,
  `FCALL`, `FUNCTION`, `SCRIPT`, `SAVE`, `BGSAVE`, `BGREWRITEAOF`, `CLIENT`, `SWAPDB`, `FAILOVER`,
  `CLUSTER`, `WAIT`. With `allow_writes`, `EVAL "redis.call('FLUSHALL')" 0` passes. Mongo
  `delete_many` with `{}` and Dynamo writes have no empty-filter guard. Test
  `writes_allowed_but_destructive_commands_never` checks FLUSHALL only.
- **User impact:** The "refused even when writes are allowed" promise does not hold.
- **Fix:** Add scripting and admin commands to `NEVER` (or a separate `allow_admin`); confirm
  `delete_many`/`update_many` with an empty filter and mass DEL/UNLINK.
- **Dependencies:** none.

#### MSG-01 Live views and test waits ack, delete or dead-letter real messages
- **Severity:** High. **Status:** Partly fixed in `62000fb` (desktop AMQP view peeks); cloud queues and `pm.messages` are open.
- **Evidence:**
  - Desktop docstring `apps/rigel-desktop/src/panels/protocols/messaging/session.rs:448-449`
    promises messages are read "without acknowledging or deleting them".
  - AMQP: `session.rs:347-360` calls `c.consume(&r.consume_spec())`;
    `rigel-messaging/src/model.rs:375-383` leaves `no_ack = false`;
    `rigel-messaging/src/amqp.rs:519-525` acks every delivery. Prefetch 0, buffer 1000
    drop-oldest.
  - SQS (`session.rs:386-387`), Pub/Sub, Service Bus: the loop re-receives every visibility or
    lock period until `maxReceiveCount` / `MaxDeliveryCount` moves messages to the DLQ.
  - `pm.messages`: `crates/rigel-cli/src/e2e_messages.rs:534-562` consumes AMQP with
    `no_ack: true` (line 551); `e2e_messages.rs:683-689` uses `client.consumer(queue_url)`,
    `rigel-queues/src/sqs.rs:195-200` sets `delete: true`, `sqs.rs:214-224` deletes every
    received message before filtering.
  - CLI: `cmd_queues.rs:371/424` (SQS deletes unless `--keep`), `:532/610` (Pub/Sub acks),
    `:657/716` (Service Bus completes); `nats sub --durable` acks by default
    (`nats.rs:166, 438-460`).
- **User impact:** Watching a staging or production queue steals messages. Tests against shared
  queues delete other teams' messages. Contradicts "safe by default".
- **Fix:** AMQP: non-destructive tap (exclusive auto-delete queue bound to the exchange);
  consuming a named queue needs an explicit toggle with bounded prefetch. SQS:
  `VisibilityTimeout=0` in the view; in waits delete only the matched message and release
  others. Service Bus: abandon the lock. Pub/Sub: `modifyAckDeadline(0)`. Fix the docstring;
  add a "this view consumes messages" banner.
- **Dependencies:** none.

#### MSG-02 Messaging and Kafka publish has no production safeguard
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `crates/rigel-cli/src/e2e_publish.rs:152` refuses only when `allow_publish =
  false`. DB writes need `--allow-prod-writes` (`e2e_db.rs:24-30`). No production confirmation
  in `apps/rigel-desktop/src/panels/protocols`.
- **User impact:** Tests can publish to production topics and queues without confirmation.
- **Fix:** `--allow-prod-publish` (CLI) and typed confirmation (desktop), using the shared
  production rule.
- **Dependencies:** DB-03.

#### Data safety: correctness and limits

#### DB-08 NoSQL adapter loses truncation and pagination
- **Severity:** High. **Status:** Open (Verified).
- **Evidence:** `crates/rigel-db-nosql/src/conn.rs`: `limits(spec)` (l.268) fixes the engine cap
  at connect time; `to_stream(rs, opts.max_rows)` (l.120) discards `rs.truncated` and
  `rs.next_page`; `GuardedStream` (`session.rs:253-262`) reports truncation only by row count.
- **User impact:** Results cut by the 16 MB cap look complete; desktop "Load more" shows one new
  row then claims the end; DynamoDB continuation is unusable.
- **Fix:** Pass `opts.max_rows` per query; carry `truncated`/`next_page` through `RowStream`;
  show them in the grid and CLI JSON.
- **Dependencies:** `rigel-db` core trait change (owner decision).

#### DB-09 Redis and DynamoDB preview issue an op those drivers lack
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `apps/rigel-desktop/src/panels/database/model.rs:417-433` `preview_sql` for
  `Dialect::Generic` emits `SELECT {"op":"find",...}`. Redis rejects it as a write; DynamoDB
  `bail!("unknown DynamoDB operation `find`")` (`dynamo.rs:440`). `starter_query`
  (model.rs ≈1555) uses it. Test covers Mongo only (`model/tests.rs:532`).
- **User impact:** Clicking a Redis key or Dynamo table shows an error.
- **Fix:** Per-kind preview (Redis by TYPE with ranges and TTL; Dynamo `scan` with limit); tests
  per kind.
- **Dependencies:** none.

#### DB-10 "Load more" re-runs the query from row 0
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `mod.rs:712` `max_rows = Some(grid.rows.len() + PAGE)`;
  `Grid::begin_extend/push_batch` (`model.rs:487-498`) drop the first N rows.
- **User impact:** O(n²) transfer; unstable order without ORDER BY duplicates or skips rows.
- **Fix:** Keep the stream alive while paused, or keyset/OFFSET with a warning; hard ceiling.
- **Dependencies:** none.

#### DB-11 Postgres/MySQL TLS defaults to opportunistic, unverified; form has no TLS or SSH
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `postgres.rs:69` and `mysql.rs:60` set `ssl_mode` only `if let Some(t) =
  &spec.tls`; otherwise sqlx `Prefer`/`Preferred`. `TlsVerify` `#[default] Full` (`config.rs:46`)
  applies only inside `[tls]`. No TLS, CA or SSH fields in the desktop form (`model.rs
  build_config`, `fields_for`).
- **User impact:** Connections created in the UI to remote databases are MITM-able with no
  indication.
- **Fix:** Default to `verify-full` (or at least `require`) for non-loopback hosts; TLS, CA and SSH
  in the form; "not encrypted" badge.
- **Dependencies:** UX-02.

#### DB-12 Redis reads load whole values into memory before the cap
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `redis_store.rs:252` `let v = self.cmd(&argv(q)?).await?;` materialises the reply;
  `Collector` caps rows afterwards. HGETALL, SMEMBERS, `LRANGE k 0 -1`, `XRANGE - +` allowed in
  read-only mode.
- **User impact:** One click on a large set or stream can use GBs of RAM.
- **Fix:** Rewrite unbounded reads to cursor or ranged forms; GETRANGE for large strings.
- **Dependencies:** none.

#### DB-13 SQL Server `execute` is not cancellable; timeout leaves TDS in an undefined state
- **Severity:** Medium. **Status:** Suspected.
- **Evidence:** `mssql.rs:330-338` `execute` does not register `running`, so `cancel()` (l.350)
  finds nothing; `Database::execute` (`session.rs:173-181`) drops the future mid-protocol.
- **User impact:** After a timed-out write, the session can return garbage until reconnect; the
  statement keeps running on the server.
- **Fix:** Route `execute` through the spawned task and Notify path; poison and reconnect after
  a timeout.
- **Dependencies:** none.

#### DB-14 No connect timeout for SQL drivers
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `session.rs:63-70` `Database::open` awaits `registry.connect(spec)` with no
  timeout; `PgConnection::connect_with`, `MySqlConnection::connect_with`, `TcpStream::connect`
  (`mssql.rs` ≈l.303) have none; `Database::ping` has none.
- **User impact:** A firewalled host leaves the UI at "Connecting…" for 75 s to over 2 min; CLI
  and `pm.db` hang as long.
- **Fix:** `tokio::time::timeout` around connect and ping.
- **Dependencies:** none.

#### DB-15 No reconnect or transaction-state handling in desktop sessions
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `mod.rs` keeps `Session.db: Option<Arc<Database>>`, cleared only by
  `reset_connection`, env change or close. No reconnect on `DbError::Connect`. Cancel mid-`BEGIN`
  leaves an open transaction with no indicator.
- **User impact:** After sleep or a server restart every query fails until the user toggles a
  setting; open transactions keep locks.
- **Fix:** Reconnect once on connection-class errors; track transaction state; offer
  Commit/Rollback; ROLLBACK on cancel.
- **Dependencies:** DB-13.

#### DB-16 SSH tunnel silently bypassed for SQL Server ADO strings; other tunnel gaps
- **Severity:** Medium. **Status:** Open (bypass Verified).
- **Evidence:** `registry.rs` rewrites `spec.url` only if `url::Url::parse` succeeds; an ADO string
  does not parse, so the tunnel opens while the driver connects directly.
  `StrictHostKeyChecking=accept-new`. Redis and Mongo need an explicit port; `mongodb+srv` cannot
  be tunnelled.
- **User impact:** A user who configured a bastion connects directly to the real host.
- **Fix:** Fail closed when a URL cannot be rewritten; default ports for redis (6379) and
  mongodb (27017).
- **Dependencies:** SEC-18.

#### DB-17 Absolute SQLite paths written into shared collection files
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** `model.rs:1516-1524` `sqlite_path` stores absolute paths; the driver resolves
  relative paths against the process cwd.
- **User impact:** Committed files break on other machines and leak the local user name.
- **Fix:** Store relative to the collection root; resolve against the root.
- **Dependencies:** none.

#### DB-18 Shallow Redis/Mongo/Dynamo schema browsing; `pm.db.get` on Redis is GET only
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** Redis `schema()` (redis_store.rs ≈l.270) one `SCAN 0 COUNT 200` page; Mongo lists
  collection names only; Dynamo table names only; `pm.db` `get` on Redis is GET only
  (`e2e_db.rs:250`).
- **User impact:** Hard to inspect state for a failed test; `pm.db.get` fails on a hash.
- **Fix:** Paginated SCAN with MATCH; Mongo `listIndexes` and sampled fields; Dynamo
  `DescribeTable`; type-aware `pm.db.get`.
- **Dependencies:** none.

#### DB-19 Smaller database notes
- **Severity:** Low. **Status:** Open (Verified unless marked).
- **Evidence (database audit "Smaller notes"):** unbounded `Msg::Rows` mpsc if the UI stalls
  (`conn.rs`); per-byte `format!` in `DbValue::display`; Postgres cancel can race and cancel the
  next statement (`mod.rs:822`, Suspected); named prepared statements break PgBouncer
  transaction pooling; clipboard CSV has no formula-injection escaping and export is
  clipboard-only; WASM DB drivers are registered only in `rigel db` (`cmd_db.rs`
  `registry_with_plugins`); Mongo `aggregate` has no `maxTimeMS`; schema introspection not
  row-capped.
- **Fix:** As listed in the database audit.
- **Dependencies:** none.

#### MSG-03 MQTT payloads over 10 KiB fail and kill the connection
- **Severity:** High. **Status:** Open (Verified).
- **Evidence:** `crates/rigel-messaging/src/mqtt.rs:122-155` (`build_options`) never calls
  `set_max_packet_size`; rumqttc 0.25.1 defaults are 10 KiB in and out. `pump`
  (`mqtt.rs:349-392`) closes on error. Tests use small payloads.
- **User impact:** Any realistic JSON event over 10 KiB fails on publish and receive, in desktop,
  CLI and steps, with an unclear error.
- **Fix:** `set_max_packet_size` with an 8-16 MiB default, configurable; test with ≥64 KiB.
- **Dependencies:** none.

#### MSG-04 Kafka `--group --commit` can rewind or skip a real group's offsets
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `crates/rigel-cli/src/cmd_kafka.rs:127-129`: no "committed" start position;
  `rigel-stream/src/kafka.rs:766-795` uses `assign()`; `kafka.rs:871-878` commits `last + 1` with
  `CommitMode::Sync`.
- **User impact:** One mistaken flag reprocesses a whole topic or skips lag for a production
  group.
- **Fix:** `StartPosition::Committed` as default with `--group`; refuse `--commit` with explicit
  `--from` unless `--force-reset`; never commit lower than the current offset unless asked.
- **Dependencies:** none.

#### MSG-05 `pm.messages` TLS is a stub; the item's "Insecure" toggle is ignored
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `crates/rigel-cli/src/e2e_messages.rs:425-430` (`fn tls`) sets only `enabled`;
  `rigel-engine/src/protocol.rs:372-389` sends `"insecure": true` but `apply_inline`
  (`e2e_messages.rs:330-402`) never reads it; Kafka inline (`e2e_messages.rs:712-713`) the same.
- **User impact:** Brokers behind a private CA (typical staging) cannot be used from steps.
- **Fix:** Map `ca_file`, `client_cert`, `client_key` and `insecure` (trust-gated); report ignored
  settings as errors.
- **Dependencies:** SEC-10, SEC-11 (same trust gate).

#### MSG-06 Kafka cloud auth is thin; desktop form lacks MSK IAM, mTLS and registry auth
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `crates/rigel-stream/src/msk_iam.rs:25-34` (`from_env`) reads only env
  credentials, no refresh. Desktop form `kafka/model.rs:77-96` has no MSK IAM, client cert or
  registry credentials. `rigel-queues/src/aws.rs` does read the shared credentials file.
- **User impact:** MSK with SSO or assumed roles needs hand-exported credentials; desktop users
  cannot reach MSK without editing TOML.
- **Fix:** Reuse `rigel_queues::aws` credential loading with refresh; add fields to the form.
- **Dependencies:** UX-01.

#### MSG-07 Desktop live subscriptions never expire; NATS reconnects invisible
- **Severity:** Low. **Status:** Suspected.
- **Evidence:** `messaging/session.rs:450-461` (`start_subscribe`) has no duration limit;
  `NatsClient::connect` (`nats.rs:260-283`) adds no event callback.
- **User impact:** The view shows "Connected" while disconnected.
- **Fix:** Forward async-nats connection events as `Ev::State`.
- **Dependencies:** none.

#### MSG-08 NATS picker promises JetStream; Redis streams have no desktop view
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** `apps/rigel-desktop/src/panels/protocols/picker.rs:106` "Subjects, requests and
  JetStream"; no other JetStream code in the desktop. `pm.messages` `nats:` is core only
  (`e2e_messages.rs:589-601`).
- **User impact:** Persisted JetStream events cannot be waited for or viewed in the desktop.
- **Fix:** Fix the label, or add a JetStream pull source (`AckPolicy::None`) to desktop and
  `pm.messages`.
- **Dependencies:** none.

#### MSG-09 `pm.messages` cannot wait on Pub/Sub or Service Bus
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** `crates/rigel-cli/src/e2e_messages.rs:434-452` (`open_source`) accepts kafka, sqs,
  redis, mqtt, amqp, nats. Consumers already exist.
- **User impact:** `proto.cloud-queues` is "done" but two queues are publish-only in tests.
- **Fix:** Add `pubsub:` and `servicebus:` sources, non-destructive per MSG-01.
- **Dependencies:** MSG-01.

#### MSG-10 Smaller messaging items
- **Severity:** Low. **Status:** Open (Verified unless marked).
- **Evidence (messaging audit F15):** silent offset clamp (`kafka.rs:789`); no warning for
  OAUTHBEARER over plaintext (`config.rs:253-283`); Ctrl-C loses commits in
  `kafka consume --commit` (Suspected); SQS deletes lost on cancel (`sqs.rs:214-224`); MQTT ack
  counter not matched to packet IDs (`mqtt.rs:226-237, 368-375`); Schema Registry caches never
  evict (`registry.rs:118-120`); blocking cert load on an async thread
  (`rigel-messaging/src/tls.rs:167`, Suspected); fixed `client_id` takeover in MQTT.
- **Fix:** As listed in the messaging audit.
- **Dependencies:** none.

#### MSG-11 WebSocket collection steps silently drop messages under lag
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `crates/rigel-realtime/src/ws.rs:298` `broadcast::channel(128)`;
  `crates/rigel-cli/src/e2e_protocols.rs:118` ignores `RecvError::Lagged(_)`.
- **User impact:** "Received 500 ticks" style assertions pass or fail at random under load.
- **Fix:** Collect from `MessageLog::since(seq)` as the desktop does
  (`realtime/session.rs:131-135`); at minimum report `dropped` and fail `expect_messages`.
- **Dependencies:** none.

#### Data safety: checked and found OK
- Secrets in DB files only by reference; `ConnectionSpec` `Debug` redacts; per-environment
  secrets in the keychain under (scope, env, name); failed saves roll back keychain writes.
- SQL streaming bounded: row cap, deadline over the stream, server-side cancel.
- Postgres parameter binding uses prepared-statement types.
- Classifier is conservative (single statement, unterminated input is a write). KEYS is banned;
  key listing uses SCAN. No DB I/O on the gpui thread.
- Kafka: blocking calls on `spawn_blocking` (`kafka.rs:244-256, 518-542, 559-562`); peek uses a
  throwaway group and never commits; desktop and `pm.messages` hard-code `commit: false`;
  cancellation via `CancelOnDrop`; produce memory bounded with `QueueFull` backpressure.
- Messaging configs redact in `Debug`; dangerous librdkafka properties denied.
- Realtime: frame caps, 32 MiB log byte cap, SSE caps, bounded command channels with send
  timeout. gRPC retains 10,000 messages, has a deadline and is cancellable.
- Desktop log uses virtualized `uniform_list` and 30 ms batching.

### 4.3 Integration and parity

#### WF-01 Desktop cannot run DB, Kafka, message or protocol steps; backends live in the CLI binary
- **Severity:** Critical. **Status:** Open (Verified). Reported by the workflow (F1, F21) and
  desktop (I1) audits.
- **Evidence:** `crates/rigel-cli/src/e2e_db.rs:49` `pub struct DbHub` / `:208 impl DbService for
  DbHub`; `crates/rigel-cli/src/e2e_messages.rs:210 impl MessageService for MessageHub`; no other
  impls outside tests. Desktop Runs panel `apps/rigel-desktop/src/panels/runs/exec.rs:79-125` sets
  `integrations` only; Runner panel `panels/runner/model.rs:79-95` sets neither; Send
  `apps/rigel-desktop/src/exec.rs:244-262` `send_options` sets none of
  `db/messages/integrations/protocols`; Load `panels/load/mod.rs:532`. CLI sets all
  (`rigel-cli/src/main.rs:875-888`). Engine errors: `rigel-engine/src/protocol.rs:170-175`,
  `:221-223` ("no database connections are available in this runner (add
  databases/<name>.toml)"), `:271`; `single.rs:1417` "pm.db is not available". MCP
  (`rigel-mcp/src/server.rs:1733-1745`) and the runner agent (`rigel-runner/src/exec.rs:357-378`)
  also wire none. `docs/tasks/ui-parity.md:51,57` claims the opposite.
- **User impact:** `testenv/collection` (01-sql, 02-nosql, 03-messaging) and
  `examples/e2e-orders` fail in every desktop entry point with a wrong hint. The product's core
  promise (one engine for visual and code-first tests) breaks in its primary surface.
- **Fix:** Move `DbHub`, `MessageHub`, `e2e_protocols::Protocols`, `build_hubs` and
  `build_integrations` into a library crate; add one run-environment builder used by CLI,
  desktop Send/Runner/Runs/Load, MCP and the runner agent; fix the engine error text.
- **Dependencies:** ADR for the shared builder; trust and policy gating must be preserved.

#### WF-02 Desktop runners skip keychain secrets, `vault://` refs, policy, app network prefs and globals
- **Severity:** High. **Status:** Open (Verified).
- **Evidence:** Runner panel `panels/host.rs:729` loads with `rigel_model::fs::load_collection`
  and never calls `env::host::fill_workspace_secrets` (only `app.rs:662` does); Runs panel
  `runs/exec.rs:71` the same. No `secret_resolver` in either runner, so `runner.rs:614-617` skips
  resolution and `vault://…` is sent literally. No `guard` (Send uses `exec.rs:259`).
  `runner/mod.rs:237` `Runner::default()` and `runs/exec.rs:155` `HttpClient::new(..)` ignore
  `app.rs:532 set_network`; `prefs::apply_to_request` is called only from `exec.rs:212`.
  `RunOptions.globals` never set (`runner/model.rs:79-95`).
- **User impact:** A request that passes on Send fails in Runner (empty token, `vault://` string
  sent to the server, TLS failure behind a corporate CA). Policy that blocks production hosts on
  Send is bypassed by Runner.
- **Fix:** Use the WF-01 builder with the app's client, resolver, guard, filled environments and
  globals; desktop test "Send and Runner produce identical wire requests".
- **Dependencies:** WF-01.

#### WF-03 `rigel run --config` drops seed, hooks, capture, correlate and export
- **Severity:** High. **Status:** Open (Verified).
- **Evidence:** `crates/rigel-cli/src/main.rs:535-598` `apply_run_config` never reads `cfg.seed`,
  `before_all`, `after_all`, `capture`, `correlate`, `export_environment`
  (`crates/rigel-model/src/run_config.rs:77-93`). The desktop honours them
  (`run_store.rs:968-988`, `runs/exec.rs:95-107`).
- **User impact:** A config saved in the desktop runs differently in CI: no cleanup, `pm.mail`
  fails, trace checks fail, seeded data differs.
- **Fix:** Call `run_store::apply_config` and add capture, correlate and export there; round-trip
  test over every `RunConfig` field.
- **Dependencies:** WF-01.

#### WF-04 Desktop Stop drops the run future: no teardown, record deleted, scripts keep running
- **Severity:** High. **Status:** Open (Verified; continued side effects Suspected).
- **Evidence:** `runner/mod.rs:333-340` and `runs/exec.rs:158-167` use `tokio::select!` and
  `w.discard()`; neither sets `RunOptions.cancel` (`runner.rs:94`). Only
  `rigel-runner/src/exec.rs:372` sets it. Teardown and `after_all` run under `cleanup_scope`
  (`runner.rs:566-570`). Scripts run in `spawn_blocking` (`single.rs:1228-1232`) and waits extend
  up to `MAX_EXPLICIT_WAIT = 300s` (`js.rs:432`). `docs/testing.md:66-67` says cancelling ends the
  wait.
- **User impact:** Stop leaves fixture rows, consumers and browser sessions; a `pm.db.exec` can
  still fire after Stop; the run vanishes from history.
- **Fix:** Set the engine cancel flag on Stop, keep awaiting so teardown runs, record
  `cancelled: true`, second click hard-aborts.
- **Dependencies:** none.

#### WF-05 Capture variables exist only in the CLI
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** CLI `main.rs:757-760` inserts `rigel_http_base`, `rigel_smtp_host/port`,
  `rigel_run_id`; desktop `runner/options.rs:146-163` sets only `opts.capture` and `opts.run_id`.
  `examples/showcase/08-end-to-end/01-signup.req.toml:18-20` uses them.
- **User impact:** Showcase folder 08 and tutorial 05 fail in the desktop.
- **Fix:** Move into the shared capture starter (WF-01 builder).
- **Dependencies:** WF-01.

#### WF-06 Two desktop runners and three CSV parsers behave differently
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** Runner panel (`runner/mod.rs:199-345`) re-implements matrix, stats and record
  writing; Runs panel uses `run_store::run_matrix`. CSV parsers: `rigel-cli/src/main.rs:448-486`,
  `run_store.rs:871-930`, `runner/model.rs:180`. CLI bails on an empty data file
  (`main.rs:437-445`); desktop runs once. Desktop `REPORTERS` (`options.rs:12`) lacks Markdown;
  `write_reports` skips unknown names (`options.rs:218`).
- **User impact:** Same data file or config behaves differently per button or binary.
- **Fix:** Runner panel as a thin UI over `run_store::run_matrix` and the shared builder; one
  `parse_data` in the engine.
- **Dependencies:** WF-01.

#### WF-07 Kafka profiles live in two directories
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** Kafka tab reads `kafka/*.kafka.toml` (`protocols/kafka/model.rs:190-200`,
  `rigel-stream/src/config.rs:225`); item doc and run path read `messaging/<profile>.toml`
  (`rigel-model/src/kinds.rs:234`, `rigel-cli/src/e2e_messages.rs:30,698`).
- **User impact:** A profile picked in the Kafka tab is not what `rigel run` uses.
- **Fix:** One directory (fold into UX-01); meanwhile search both and show the resolved path.
- **Dependencies:** UX-01.

#### WF-08 App network settings apply to HTTP only
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `prefs::current()` is used only in `exec.rs:212` and `updater.rs:121`; realtime
  has no CA path; only gRPC reads `plan.ca` (`protocols/grpc/session.rs:42`).
- **User impact:** Behind a TLS-inspecting proxy, WSS, Kafka and messaging fail with certificate
  errors and no UI fix.
- **Fix:** Pass app CA bundles and proxy (where supported) into realtime (`ws::open_with_ca`),
  gRPC, Kafka and messaging TLS.
- **Dependencies:** UX-01.

#### WF-09 Smaller parity items
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** DB hub snapshots variables at run start (`e2e_db.rs` `DbHub::new(… vars …)`);
  desktop JSON report (`options.rs:206-209`) lacks the CLI's `trust`/`incomplete` fields
  (`main.rs:1071-1083`); desktop Runner uses a fresh cookie jar, not the app jar; script timeout
  cannot be set in `RunConfig` or the desktop (only `--timeout-script`).
- **Fix:** Shared builder; add fields to the desktop report; configurable script timeout.
- **Dependencies:** WF-01.

#### WF-10 Live-service suites never run in CI; no cross-system golden flow
- **Severity:** Medium. **Status:** Open (Verified). Reported by the database (F19), workflow
  (F19) and messaging (test notes) audits.
- **Evidence:** Gates: `live-db` + `RIGEL_TEST_{PG,MYSQL,MSSQL}_URL` (`rigel-db/src/live_tests.rs`),
  `RIGEL_DOCKER_TESTS=1` (`mongo.rs:502`), `RIGEL_TEST_SERVICES=1`
  (`rigel-cli/tests/e2e_stack.rs:19-25`). No workflow in `.github/workflows/{ci,bench,release}.yml`
  references them (`ci.yml:57,77` run plain `cargo test`). `testenv/collection` checks each
  service alone; the Jaeger test posts its own span; `examples/e2e-orders` has no test. testenv
  has PLAINTEXT Kafka only, no Schema Registry, no LocalStack/ElasticMQ/Pub/Sub emulator.
  Desktop runner e2e tests cover HTTP only (`apps/rigel-desktop/src/e2e_tests/runner.rs:69-159`).
  `docs/tutorials/FINDINGS.md:22`: Kafka `listen` does not wait for partition assignment.
- **User impact:** Driver, cancellation and TLS regressions are caught only by manual runs.
  "Done" catalog rows for DB drivers, Kafka auth and cloud queues have no live evidence.
- **Fix:** Nightly or `workflow_dispatch` job running `scripts/test-services.sh test`; a golden
  flow collection plus a small demo app (PG, Kafka, Redis, Loki, OTLP) run through CLI and
  desktop with summaries diffed; add free emulators (schema registry, SASL_SSL listener,
  ElasticMQ, Pub/Sub emulator).
- **Dependencies:** WF-01 (for the desktop half).

#### Integration: checked and found OK
- The engine `Runner` can run the full target flow when the CLI wires it (workflow audit §0).
- Script surface and item kinds are documented in code (`prelude.js:713-761`,
  `kinds.rs:14-36`).
- Variables and flow: scopes precedence, `skipRequest`/`setNextRequest` capped at 10,000 steps,
  data files, matrix, retries with flaky marking, bail, delay, hooks with teardown always run,
  `--correlate` with `traceparent`, run history with masked responses, `--seed` determinism
  (workflow F20).
- Report content for non-HTTP steps identifies the failing item; step data is excluded by
  design (workflow F13).
- `showcase.rs` verifies mail, webhook, SMS and DNS side effects offline in plain `cargo test`.

### 4.4 Correctness

#### COR-01 `rigel run` has no default request timeout and no Ctrl-C handling
- **Severity:** High. **Status:** Fixed in `3a5c2b5` for the CLI; desktop Stop is tracked in WF/P1. Reported by workflow F6 and docs H4.
- **Evidence:** `tokio::signal::ctrl_c` only in `cmd_load.rs:342` and `cmd_capture.rs:191`.
  `http.rs:1062-1066`: `None => fut.await`. `--timeout-request` unset by default
  (`main.rs:221-223`); `RequestSettings::default().timeout_ms = None`
  (`crates/rigel-model/src/lib.rs:705`); CLI `HttpClient::new(timeout)` (`main.rs:964-968`);
  desktop `HttpClient::with_cookie_store(None, ...)` (`app.rs:476-479`). Only the 30 s connect
  timeout (`http.rs:1083`). Runner cancel is checked between requests
  (`runner.rs:597-695`).
- **User impact:** A server that accepts and stalls hangs CI until the platform timeout (6 h on
  GitHub). Ctrl-C loses teardown, `after_all`, reports and the run record.
- **Fix:** Default request timeout (for example 30 s, documented, overridable); Ctrl-C sets
  `opts.cancel`, reports finish, second Ctrl-C aborts, exit 130; race the in-flight send against
  cancel.
- **Dependencies:** WF-04 (same cancel path).

#### COR-02 JUnit and Markdown omit hook failures and steps
- **Severity:** High. **Status:** Open (Verified).
- **Evidence:** `crates/rigel-engine/src/report_junit.rs:31-77` iterates `s.results` only; skipped
  requests yield an empty `<testsuite>`. `crates/rigel-cli/src/report_md.rs:56-70` lists failures
  from `s.results` only. `success()` (`runner.rs:322-326`) counts `hooks_failed`. HTML
  (`report_html.rs:125-175`) and the CLI printer include hooks.
- **User impact:** A failed `before_all` or secret resolution shows as N suites with 0 tests,
  green in most JUnit dashboards; the PR comment cannot say what failed.
- **Fix:** `<testsuite name="hooks">` with one case per hook; skipped cases; hooks and steps in
  Markdown; show "restricted / N scripts skipped" (SEC-07 residual).
- **Dependencies:** none.

#### COR-03 Retries replay non-idempotent steps
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `runner.rs:435-452` retries any failed, non-skipped result; no check on
  `item.request.kind`; `--retries` applies run-wide (`runner.rs:429`).
- **User impact:** `--retries 2` publishes a Kafka event three times or inserts three rows.
- **Fix:** No retries for `kafka`/`message`/`db` write items unless the item opts in; document
  that retries re-run scripts.
- **Dependencies:** none.

#### COR-04 No-code `[[extract]]` misses keep the stale value
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `single.rs:992-1006`: `Err(why) => result.console.push(… "warn" …)`; `extract.rs`
  doc "A rule that finds nothing leaves the variable alone".
- **User impact:** Later steps use the previous id and can pass falsely.
- **Fix:** `required = true` (default for new rules) fails the request, or unset on a miss.
- **Dependencies:** none.

#### COR-05 Non-HTTP items report a synthetic HTTP 200 and a fixed 10 s DB timeout
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** `single.rs:884-893` builds `HttpResponse { status: 200, … }`;
  `protocol.rs:230-238` uses `DEFAULT_WAIT` (10 s), ignoring `timeout_ms` and
  `--timeout-request`.
- **User impact:** `pm.response.to.have.status(200)` passes on any DB item; long queries fail at
  10 s with no knob.
- **Fix:** `status: None` or a kind-specific code; honour `timeout_ms`.
- **Dependencies:** none.

#### COR-06 Python script that catches the timeout can outlive the run
- **Severity:** Medium. **Status:** Suspected.
- **Evidence:** `python/mod.rs:113-129` abandons the worker; the watcher (`:150-185`) raises a
  catchable `RuntimeError` until `hard_stop = timeout + 30s`. Tests recorded before the timeout
  are dropped (`ScriptOutput::unchanged`).
- **User impact:** A catch-all loop keeps a CPU thread spinning for the process lifetime.
- **Fix:** Uncatchable interrupt or a killable subprocess; test with a catch-all loop.
- **Dependencies:** none.

#### COR-07 Exit codes are coarse
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** `json_out.rs:13-24`, `docs/cli.md:3-13`; `classify()` (`json_out.rs:135-188`)
  falls back to Usage (2); infrastructure failures exit 1 like assertion failures; policy denials
  exit 1. (Restricted runs now exit 1 after `211e73d`.)
- **User impact:** CI cannot tell "tests failed" from "environment broken".
- **Fix:** Codes for "incomplete" and "aborted before tests"; default to an internal code.
- **Dependencies:** none.

#### COR-08 GraphQL schema fetch ignores variables, inherited auth and network settings
- **Severity:** High. **Status:** Open (Verified).
- **Evidence:** `crates/rigel-engine/src/graphql.rs:1906` `VariableScopes::default()`; `:1909`
  fresh `TokenCache`; `:1915` `auth::resolve(&r.auth, &vars)` with no folder chain. Desktop
  (`panels/request/body/graphql.rs:202,218`) uses a private `HttpClient::new(None)` (`:36-39`).
  `SchemaCache` keyed by raw URL (`graphql.rs:1972`).
- **User impact:** Introspection fails for `{{base_url}}`, `{{token}}`, folder-level auth, and
  behind a proxy or mTLS; send policy is bypassed.
- **Fix:** Build on `send_one`/the app client with active variables, the auth chain and the app
  token cache; key the cache by interpolated URL and environment.
- **Dependencies:** none.

#### COR-09 Desktop "Get new access token" uses raw config and discards the token
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `apps/rigel-desktop/src/panels/request/auth.rs:294-310` passes uninterpolated
  auth; `:333-336` new `HttpClient::new(None)` and `TokenCache::default()`; no `auth::resolve`.
  App cache (`app.rs:480`) never updated.
- **User impact:** `{{token_url}}` sent literally; the token is not used by the next Send and not
  shown in the token manager.
- **Fix:** Resolve with active variables; use `app.client` and `app.tokens_handle()`.
- **Dependencies:** none.

#### COR-10 OAuth2 has no single-flight around token fetch and refresh
- **Severity:** Medium. **Status:** Suspected.
- **Evidence:** `auth/oauth2.rs:343-357` `apply`: cache miss → `fetch_token` with no lock;
  `fetch_token` invalidates the refresh key on failure (`:281-283`).
- **User impact:** With `--parallel` or load VUs and refresh-token rotation, all but one refresh
  fail and the refresh token is invalidated mid-run.
- **Fix:** Per-key mutex or `OnceCell` in `TokenCache`.
- **Dependencies:** none.

#### COR-11 Desktop cookie jar is process-global and not persisted
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** `apps/rigel-desktop/src/panels/cookies/store.rs:5` (`OnceLock` global
  `shared()`), used for every collection and environment (`app.rs:476-479`).
- **User impact:** Cross-environment cookie contamination; cookies lost on restart.
- **Fix:** Per-workspace (optionally per-environment) jar; optional persistence in `.rigel/`.
- **Dependencies:** none.

#### COR-12 Postman `pm.*` compatibility gaps
- **Severity:** Medium. **Status:** Open (Verified by absence).
- **Evidence:** `prelude.js:713-761`, `extras.js:620`: no `pm.execution.location` or
  `pm.execution.runRequest`; `pm.require("@team/package")` throws; `pm.info.requestId` is a file
  path; `setNextRequest(name)` matches names only and silently ends the iteration on no match
  (`runner.rs:854-859`); `pm.visualizer.set` options ignored; collection variables cannot be
  exported (`main.rs:1208-1231`).
- **User impact:** Some imported Postman collections behave differently.
- **Fix:** Add `pm.execution.location` and `runRequest(path)`; warn on unresolved
  `setNextRequest` targets.
- **Dependencies:** none.

#### Correctness: checked and found OK
- HTTP engine (docs audit Part 2): custom methods; streamed multipart and binary bodies with
  path-traversal tests (`http.rs:1345,1402`); manual redirects with cross-origin credential
  stripping and https→http refusal; proxy modes incl. PAC in QuickJS and SOCKS; TLS/mTLS with PEM
  and PKCS#12; HTTP/2 via ALPN; gzip/brotli/deflate/zstd; decoded-size response cap; shared
  cookie store; OAuth2 refresh with expiry skew and 401 refetch; in-memory token storage.
- JS script limits are sound (workflow F18): 5 s, 64 MiB, uncatchable QuickJS interrupt,
  unhandled rejection tracking, tests kept on timeout.
- Present Postman APIs: `collectionVariables`, `iterationData`, `skipRequest`, `setNextRequest`,
  `setNextRequest(null)`, `pm.vault`, `pm.cookies.jar()`, `pm.visualizer.set`, `pm.require`, async
  `pm.test`.

### 4.5 UX

#### UX-01 No unified connections model: seven formats, three secret conventions
- **Severity:** High. **Status:** Open (Verified).
- **Evidence:** desktop audit section 2: DB `databases/<name>.toml` (`rigel-db/src/config.rs:20,392`,
  TLS `tls.verify/ca/cert/key` `:54-66`); Kafka window `kafka/<name>.kafka.toml`
  (`rigel-stream/src/config.rs:225`, TLS `:87-105`, `password_env` and literal `password`
  `:59-82`); Kafka/message run profiles `messaging/<profile>.toml` (`e2e_messages.rs:30`);
  inline `[kafka]` and `[message]` (`kinds.rs:233-271, 309-342`, bare `tls: bool`
  `kinds.rs:257,332`); realtime `*.ws.toml` (`realtime/model.rs:498-510`); storage/observability/
  browser (`rigel-integrations/src/config.rs:17-21`); app `network.toml`; capture `capture.toml`.
  Messaging TLS is `TlsOptions{enabled, ca_file, client_cert, client_key, insecure}`
  (`rigel-messaging/src/tls.rs:18-33`).
- **User impact:** The same broker or Redis is configured two or three times; secrets reach git
  through literal fields; nothing answers "what does this collection connect to".
- **Fix:** One `connections/<name>.toml` schema (common fields: kind, host, port, user,
  `secret_var`, `tls{}`, `ssh{}`; protocol-specific `options`), loaded by db, stream, messaging and
  integrations crates; one Connections screen (list, edit, delete, test, per-environment,
  status); items reference a connection by name; migration for old files.
- **Dependencies:** ADR; rigel-model, rigel-db, rigel-stream, rigel-messaging, rigel-integrations,
  CLI.

#### UX-02 Database connection form: create only, no edit, delete, TLS or SSH
- **Severity:** Medium. **Status:** Open (Verified). Desktop C3 and database F9.
- **Evidence:** `database/mod.rs:977 open_form` builds an empty form; no edit/delete handlers in
  `panels/database/*.rs`; `model.rs:935-963 struct Form` lacks TLS/SSH/`allow_writes`/timeout/
  `max_rows`; `model.rs:1081 build_config` starts from `ConnectionConfig::new(kind)`.
  (`3c9e550` added "New connection" inside a DB tab; it does not add edit or delete.)
- **User impact:** Fixing a host typo means editing TOML; TLS with a private CA or a bastion
  cannot be set up from the UI.
- **Fix:** Edit and Delete per connection (merge into the loaded config to keep unknown fields);
  TLS and SSH sections.
- **Dependencies:** UX-01 if the schema changes.

#### UX-03 Storage, logs and traces have only a raw TOML box; no test, no browse
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `coll_settings/integrations.rs:1-6`, plain `InputState` (`:174-180`), Add/Save/
  Delete only. No desktop code queries Loki/Elastic/Jaeger/S3 outside a run.
- **User impact:** Users cannot look at the logs or traces of the request they just sent.
- **Fix:** Form editor with Test connection; Logs/Traces drawer by run id or trace id; minimal
  object browser.
- **Dependencies:** rigel-integrations query API outside a run.

#### UX-04 25 tools behind modal sheets, one at a time; no activity bar
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `panels/host.rs:43-93 enum Tool`, `:150 open: Option<Tool>`, `:126 is_sheet`;
  titlebar has env, theme, layout, palette only (`chrome.rs:265-305`).
- **User impact:** E2E work needs side-by-side views (request, inbox, DB, Kafka); discovery
  depends on the palette or ~20 shortcuts.
- **Fix:** Activity bar; Inbox, Mock, Proxy, Runs, NetLog as dockable tabs or a bottom panel.
- **Dependencies:** design system (`docs/design/system.md`).

#### UX-05 Windows: menu bar likely invisible; Ctrl+Alt shortcuts collide with AltGr
- **Severity:** Medium. **Status:** Suspected.
- **Evidence:** `cx.set_menus(menus())` (`main.rs:210`); no in-window menu for non-macOS
  (`chrome.rs:316-345`); tool toggles use `secondary-alt-*` (`actions.rs:119-137`).
- **User impact:** On Windows (most beta testers) the View menu may be missing; AltGr+Q ("@" on
  German layouts) may open a Messaging tab.
- **Fix:** Verify on a Windows laptop; in-window menu on Windows/Linux; avoid Ctrl+Alt+letter
  outside macOS or skip when AltGr is held.
- **Dependencies:** Windows CI and real-laptop checklist.

#### UX-06 Protocol "toggle" actions create a new scratch tab each press
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** `render.rs:416-427` maps `ToggleRealtime/Grpc/Kafka/Messaging` to
  `new_scratch_kind(...)`; legacy sheets remain (`host.rs:76-80`, `render.rs:675-678`,
  `session_ui.rs:42`).
- **User impact:** Two presses give two empty tabs.
- **Fix:** Rename to "New … tab" or focus an existing empty tab; delete the legacy sheet paths.
- **Dependencies:** none.

#### UX-07 Palette searches commands only
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `palette.rs:30 COMMANDS` is the only data source (`:557`).
- **User impact:** No "go to request" at 10k-50k requests; switching environment or connection
  needs the mouse.
- **Fix:** Providers for requests (from `sidebar_index`), environments, connections, saved runs,
  recent tabs; prefix modes.
- **Dependencies:** none.

#### UX-08 Three button implementations; protocol buttons not keyboard reachable
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `ui.rs:220 button` (focus ring, `tab_index`); `panels/protocols/form.rs:151
  button` (no `tab_index`, no focus style) used for Connect/Send/Produce/Publish/Stop
  (`kafka/mod.rs:708,1001,1077`, `messaging/mod.rs:639,679,740`, `realtime/mod.rs:798-801`,
  `grpc/mod.rs:554`); `panels/database/mod.rs:1597 btn`.
- **User impact:** Tab cannot reach Connect or Publish; sizes and hover states differ.
- **Fix:** Replace both with `ui::button`.
- **Dependencies:** none.

#### UX-09 Inconsistent error, empty and busy states; different cancel verbs
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** protocols use 0 `empty_state` calls; Database has its own `set_status(Level)`
  (`database/mod.rs:581, 2946`); toasts decide error styling by keyword (`ui.rs:543
  is_error_msg`, used at `app.rs:590`, `render.rs:525`, `traffic/proxy.rs:534`,
  `traffic/mock.rs:978`). Verbs: "Cancel" (`database/tab.rs:70`, `grpc/tab.rs:21-22`), "Stop"
  (`protocols/model.rs:566`), "Disconnect".
- **User impact:** "0 errors" can render as a failure; each protocol has its own state language.
- **Fix:** Typed `Notice{level, text}`; shared empty state; one verb set.
- **Dependencies:** UX-08.

#### UX-10 History in memory only; app-core keymap unused
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** `host.rs:38-39 HISTORY_CAP = 1000` "in-memory history";
  `rigel-app-core/src/state/{commands,keymap,palette,settings,tabs}.rs` (1,876 lines) not
  referenced by the desktop.
- **User impact:** History lost on restart; shortcuts cannot be rebound.
- **Fix:** Persist history per collection; wire `rigel_app_core::state::keymap` with a
  `keybindings.toml`, or delete it.
- **Dependencies:** none.

#### UX-11 No screen-reader support
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** No a11y code in the desktop; gpui 0.2.2 has no accessibility tree. Positives:
  WCAG contrast test (`theme.rs:329-382`), focus rings, 53 `tab_index` uses, UI scale.
- **User impact:** Blind users cannot use the app.
- **Fix:** Track gpui upstream; complete keyboard reachability; high-contrast palette.
- **Dependencies:** gpui upgrade.

#### UX-12 Settings that exist only in config files
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** Config only: Kafka and messaging profiles, DB `tls`/`ssh`/`allow_writes`/
  `timeout_ms`/`max_rows`/`options` (`rigel-db/src/config.rs:104-148`), storage/observability/
  browser, realtime `*.ws.toml`, keybindings, history retention, script limits.
- **Fix:** Fold into the Connections screen (UX-01); "Advanced" rows for DB limits.
- **Dependencies:** UX-01.

#### UX: checked and found OK
- Streaming views share one virtualized `LogPane` with 30 ms batching.
- Network, DB, scripts and OAuth run off the UI thread; no `block_on` on the UI thread.
- Response viewer and tree are virtualized and built off-thread; proxy, mock and inbox lists are
  capped at 300 rows.
- Shortcut spelling adapts per OS (`ui.rs:655-680`).

### 4.6 Performance

#### PERF-01 Desktop Kafka/messaging: unbounded channel and a log capped by count only
- **Severity:** High. **Status:** Open (Verified). Messaging F2 and desktop P3.
- **Evidence:** `apps/rigel-desktop/src/panels/protocols/kafka/mod.rs:512` and
  `messaging/mod.rs:337` use `unbounded_channel()`; `kafka/session.rs:93-112` sends full record
  JSON (`kafka/model.rs:473-489`); `pump.rs:10-12, 22-36` drains ≤1000 lines per 30 ms;
  `messaging/session.rs:256-308` drains bounded broker buffers into the unbounded channel.
  `panels/protocols/model.rs:8` `LOG_CAP = 10_000`, `:12` `KEEP_CAP = 16 << 20` per line;
  `LineLog::push` (`model.rs:177-203`) has no byte budget (realtime has 32 MiB,
  `rigel-realtime/src/log.rs:75`). `mask()` (`model.rs:130`) runs over the full body.
- **User impact:** Consuming a topic of 1 MB messages keeps 10-13 GB in the log; 8-16 GB Windows
  laptops run out of memory.
- **Fix:** Bounded channel with backpressure or drop-oldest counter; clip bodies (~256 KiB) before
  the channel; `LineLog` byte budget (for example 64 MiB).
- **Dependencies:** none.

#### PERF-02 Pause buffer uses `Vec::remove(0)` on the UI thread
- **Severity:** Medium. **Status:** Open (Verified). Messaging F6 and desktop P3.
- **Evidence:** `apps/rigel-desktop/src/panels/protocols/model.rs:186-191`
  `self.held.remove(0)` with `cap = 10_000`.
- **User impact:** Pausing a busy stream stutters or freezes the window.
- **Fix:** `VecDeque` with `pop_front()`.
- **Dependencies:** none.

#### PERF-03 Every streaming batch re-renders the whole window and rebuilds the Request
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `proto_tab.rs:134-136` `observe_all(... proto_refresh ...)`;
  `panels/protocols/tab.rs:437` `cx.observe_in`; `realtime/mod.rs:272-274` notifies per batch;
  `proto_refresh` (`proto_tab.rs:164-195`) calls `view.to_request(...)`, runs
  `proto_poll_scripts` and notifies `AppView`.
- **User impact:** ~33 Hz full-window re-renders plus serialization on busy streams.
- **Fix:** Recompute dirty state on input events only; notify the tab badge only on status change.
- **Dependencies:** none.

#### PERF-04 Log pane detail re-parses and copies the selected message every frame
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `protocols/logpane.rs:296-305 detail()`: `pretty(&line.body)` and
  `line.body.to_string()` per render.
- **User impact:** Selecting a large message while streaming stalls the UI.
- **Fix:** Cache pretty text by `(line.seq, raw)`; copy via `Arc<str>`.
- **Dependencies:** none.

#### PERF-05 Streaming search rescans all bodies on every batch; masking on the UI thread
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `logpane.rs:113-114 refresh` → `filter.shown(&self.log)` (`model.rs:324-331`) runs
  `contains_ci` over every line (`model.rs:318-320`); `mask` (`model.rs:178`) on the UI thread.
- **User impact:** With a filter typed, a fast topic makes the UI sluggish.
- **Fix:** Incremental filtering; mask in the session task.
- **Dependencies:** PERF-01.

#### PERF-06 D-REQ-01 still open: body tab stats files on the UI thread
- **Severity:** Low. **Status:** Open (Verified; partly mitigated).
- **Evidence:** `widgets/file_pick.rs:113-122 file_size_label` → `std::fs::metadata(full)`, from
  `panels/request/body.rs:883` and `:1200`; summary path improved (`body.rs:350`) but still stats
  on the UI thread (`body.rs:1521`, `body/plan.rs:174`).
- **User impact:** Multipart with files on SMB/OneDrive stutters while typing.
- **Fix:** Cache sizes, refresh off-thread.
- **Dependencies:** none.

#### PERF-07 D-RSP-01 still open: "Copy all" clones the response on the UI thread
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** `panels/response/viewer.rs:89-93`, `panels/response/mod.rs:230-236`,
  `json.rs:152-171`.
- **User impact:** Visible freeze on Copy for 50-200 MB responses.
- **Fix:** Build the clipboard string off-thread; cache per-line char counts.
- **Dependencies:** none.

#### PERF-08 Capture inbox re-lists and re-filters per event and per frame
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `inbox/mod.rs:281-283` refreshes per event (`store.list(...)`, `:225-230`);
  `model::select` (`inbox/mod.rs:695`) runs `html_to_text` and `to_lowercase` per mail per frame
  (`inbox/model.rs:63-78`); `detail()` re-derives per frame (`:563,584`); same in
  `traffic/proxy.rs:267`.
- **User impact:** Webhook floods or large HTML mail make search typing laggy.
- **Fix:** Reuse `protocols::pump` batching; cache lowercased text at insert.
- **Dependencies:** none.

#### PERF-09 Runner, Runs and Load update the UI once per message
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** `runner/mod.rs:346-353`, `runs/mod.rs:799-806`, `load/mod.rs:610-617`.
- **User impact:** A 10k-request run triggers ~10k re-renders.
- **Fix:** `protocols::pump` batching.
- **Dependencies:** none.

#### PERF-10 HTTP responses are fully buffered up to 512 MiB; no streaming view
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** `http.rs:1093-1110` collects into `BytesMut`; cap `http.rs:1081`.
- **User impact:** NDJSON or chunked streaming endpoints show nothing until done; large bodies sit
  in RAM.
- **Fix:** Document the cap; optional streaming mode for `text/event-stream`/NDJSON.
- **Dependencies:** none.

### 4.7 Documentation

#### DOC-01 Server and enterprise scope: sources disagree
- **Severity:** High. **Status:** Open (Verified).
- **Evidence:** ADR 0019 (`docs/decisions/0019-git-native-team-mode.md:3-6, 72-75`) pauses the
  server. `CLAUDE.md:12-13` says "Nothing is deferred … (ADR 0010)". `REQUIREMENTS.md` Product
  focus: "Server and enterprise are in scope (decided 2026-12-02)". ADR 0016 Decision keeps the
  server in 1.0 (ADR 0010). `docs/decisions/README.md` lists 0010 as "accepted". `SECURITY.md:50,75`
  and `docs/PROJECT_AUDIT.md:16,26,146,236` cite ADR 0006. `scripts/feature_report.py` header
  "Release 1.0 scope (Postman parity + e2e + server + enterprise)"; `srv.*`/`ent.*` rows have no
  `release` tag. `README.md:3-5, 30, 168`, `CHANGELOG.md`, `docs/server.md` advertise the server
  without a paused notice. `ARCHITECTURE.md` draws the server.
- **User impact:** Agents follow CLAUDE.md and may build paused server lanes; the 1.0 scorecard
  is computed over the wrong scope; users are told a team server is a feature.
- **Fix:** Mark 0010 superseded by 0019; amend 0016; rewrite the CLAUDE.md and REQUIREMENTS
  bullets (**CLAUDE.md changes need the owner's approval**); tag paused rows and change the
  report label; paused banners in `docs/server.md`, README, CHANGELOG; point SECURITY.md to 0019.
- **Dependencies:** owner approval for CLAUDE.md.

#### DOC-02 README sells AI/MCP and the server as headline features
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `README.md:3-5`, `:29-30` ("AI-native", "Self-hostable"), `:154`; ARCHITECTURE
  "AI-native layer (planned)". README never mentions `pm.db`, message assertions, capture, mocks,
  load testing, contract tests or Python.
- **User impact:** Positioning contradicts ADR 0005 and the release plan.
- **Fix:** Rewrite intro and features around e2e testing; MCP under "Preview (2.0)"; drop or mark
  the server row.
- **Dependencies:** DOC-01.

#### DOC-03 ARCHITECTURE.md crate table is from the first week
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `rigel-codegen`, `rigel-vcs`, `rigel-desktop`, `rigel-server` "planned";
  `rigel-protocols` and `rigel-agent` never created; `rigel-cli` described as
  "`rigel run / import / new`" (43 subcommands, `main.rs:76-176`); Python "WASI in wasmtime"
  contradicts ADR 0012.
- **User impact:** The primary design doc misleads contributors and agents.
- **Fix:** Replace the table with the real crates; RustPython; drop "(planned)" on built parts;
  redraw without the server.
- **Dependencies:** none.

#### DOC-04 16 crates documented nowhere in README or CLAUDE.md layout
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `ls crates/` = 30; README layout lists 14 paths; CLAUDE.md lists 5. Missing:
  `rigel-capture`, `rigel-db`, `rigel-db-nosql`, `rigel-diag`, `rigel-integrations`,
  `rigel-messaging`, `rigel-mock`, `rigel-plugin`, `rigel-policy`, `rigel-queues`, `rigel-runner`,
  `rigel-secrets`, `rigel-secretscan`, `rigel-spec`, `rigel-testkit`, `rigel-update`.
- **User impact:** "Stay in your lane" depends on knowing which crate owns what.
- **Fix:** One line per crate in both tables (CLAUDE.md change needs owner approval).
- **Dependencies:** owner approval for CLAUDE.md.

#### DOC-05 REQUIREMENTS.md shows ~40 built items as not started
- **Severity:** Medium. **Status:** Open (Verified; flagged in PROJECT_AUDIT on 2026-12-02).
- **Evidence:** ⬜ for OAuth2 PKCE/device, NTLM, Hawk, mTLS, proxy/PAC, all protocols, keychain,
  Python, all e2e and database bullets, plugins, importers, codegen, mocks, VCS providers,
  desktop app (docs audit item 5).
- **User impact:** The "source of truth" shows Rigel as ~15% built.
- **Fix:** Drop markers and point to `features.toml`, or generate them.
- **Dependencies:** none.

#### DOC-06 `features.toml` has duplicate ids
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `docs/features.toml:196` and `:202` `api.mock-openapi`; `:198` and `:203`
  `api.mock-record`. `feature_report.py` does not dedupe.
- **User impact:** Two phantom "left to build" rows.
- **Fix:** Delete lines 202-203; duplicate-id check in `feature_report.py`.
- **Dependencies:** none.

#### DOC-07 `features.toml` rows marked done that overclaim
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `gui.response-tabs` (`:272`, no PDF, visualizer never rendered); `gui.scripts-editor`
  (`:270`, no lint); `gui.history` (`:220`, in memory); `proto.graphql-introspection` (COR-08);
  `gui.oauth-tokens` (COR-09). Messaging audit: `proto.cloud-queues` and `proto.kafka-auth` have
  only mocked tests; MQTT is 3.1.1 only; JetStream is CLI only. Database audit: `db.postgres`,
  `db.mysql`, `db.mssql`, `db.mongodb` claim `verify=["unit","live"], tested=true` while live
  suites never run in CI.
- **User impact:** Scorecard overstates readiness.
- **Fix:** Set to `partial` with a note, or build the missing piece.
- **Dependencies:** WF-10 for live evidence.

#### DOC-08 ADR 0019 contradicts shipped org repository browsing
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** ADR 0019:26-27 "No org-wide repository browsing"; code: `rigel repos --org`
  (`crates/rigel-cli/src/vcs.rs:64-67`), `crates/rigel-vcs/src/github.rs:100-120`, desktop
  (`panels/github/view.rs:315`). ADR 0019 backlog items have no catalog rows; `gui.pr-review`
  conflicts.
- **Fix:** Amend 0019 or remove `--org`; add catalog rows; re-scope `gui.pr-review`.
- **Dependencies:** owner decision.

#### DOC-09 ADR index incomplete; three ADRs share number 0014
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** `0014-load-testing-on-the-send-path.md`, `0014-proxy-interceptor-without-mitm.md`,
  `0014-safety-window.md`; `docs/decisions/README.md` lacks 0012 and two of the 0014s.
- **Fix:** Renumber two (for example 0022, 0023); index all ADRs.
- **Dependencies:** none.

#### DOC-10 `docs/desktop.md` describes an older app
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** `docs/desktop.md:46` `panels/placeholder.rs` does not exist; `:47-48` read-only body;
  layout lists ~10 files of ~40 modules and 30 panel dirs.
- **Fix:** Regenerate the layout section with a table of all panels.
- **Dependencies:** none.

#### DOC-11 Stale numbers
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** `README.md:17` "600+ tests" (2923 pass today); `docs/TESTING_STRATEGY.md:39` and
  `PROJECT_AUDIT.md:240` ~1,024; `PROJECT_AUDIT.md:57-66` scorecard 240/116 vs 307/241;
  `CONTRIBUTING.md:16` Rust 1.93 vs `rust-version = "1.97"`; `README.md:84` `--version
  0.9.0-beta.1` vs workspace `0.1.0`; `CONTRIBUTING.md:36` names only `RIGEL_DOCKER_TESTS`.
- **Fix:** Generated lines or remove numbers.
- **Dependencies:** none.

#### DOC-12 README and CHANGELOG understate or misstate features
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** Export list omits `openapi`, `openapi-yaml`, `insomnia`, `bruno`, `curl`
  (`cmd_export.rs`); Scripting omits Python; HTTP/2 and timing presented as complete while the
  catalog marks them partial.
- **Fix:** Align with catalog wording.
- **Dependencies:** none.

#### DOC-13 `docs/defects.md` names the wrong binary
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** `docs/defects.md:23` `rigel audit verify --anchor`; the command is
  `rigel-server audit …` (`crates/rigel-server/src/main.rs:32-35`).
- **Fix:** Correct the command.
- **Dependencies:** none.

#### DOC-14 `docs/PROJECT_AUDIT.md` reads as current but is a 2026-12-02 snapshot
- **Severity:** Low. **Status:** Open (Verified). This audit supersedes it.
- **Evidence:** `docs/PROJECT_AUDIT.md:4` "Audited at 5fa2aa0 on 2026-12-02"; CLAUDE.md lists it
  under "Read first".
- **Fix:** Add a "superseded by docs/audits/PRODUCT_AUDIT.md" banner; point CLAUDE.md here (owner
  approval).
- **Dependencies:** owner approval for CLAUDE.md.

#### DOC-15 Undocumented user-visible behaviour
- **Severity:** Low. **Status:** Open (Verified).
- **Evidence:** No default request timeout is not in `docs/cli.md`; the 512 MiB response cap
  (`http.rs:1081`) is undocumented.
- **Fix:** Document both (or fix COR-01 and document the new default).
- **Dependencies:** COR-01.

#### DOC-16 SECURITY.md has stale gaps and statements
- **Severity:** Low. **Status:** Open (Verified). Security and database (F20) audits.
- **Evidence:** Open gap 1 (auth file paths) is mostly stale; open gap 11 says DB and plugins are
  not built; `SECURITY.md:67` and `:171-175` say database connections are "Rules only, not built
  yet"; "rustls only (no OpenSSL)" is false for Kafka (SEC-20).
- **Fix:** Rewrite with actual mitigations and gaps (SEC-08, DB-02 to DB-04, DB-11, SEC-20).
- **Dependencies:** none.

#### DOC-17 Examples and docs that do not match the CLI; one CI example only
- **Severity:** Medium. **Status:** Open (Verified).
- **Evidence:** `examples/showcase/README.md:37,43,46,47,50` use `--env local` (only
  `-e/--environment` exists, `main.rs:194-198`); `:58-61` says `pm.db` is not available; README
  commands omit `--trust`; `docs/testing.md:66-67` cancellation claim; `docs/tasks/ui-parity.md:51,57`.
  Only the GitHub Action exists; its `args` are word-split (`extra=($EXTRA_ARGS)`); no artifact
  upload.
- **User impact:** Copy-pasted commands fail with usage errors.
- **Fix:** Fix flags and stale text; doc test that parses every `rigel run …` line with
  `Cli::try_parse_from`; GitLab and Jenkins snippets.
- **Dependencies:** none.

#### Documentation: checked and found OK
- Every `rigel <subcommand>` and `--flag` in `docs/cli.md`, tutorials, testing guide and README
  resolves, except DOC-13 (docs audit item 13).
- Spot-checked catalog rows that are accurate: `db.core`, `db.postgres`, `db.mssql`,
  `db.mongodb`, `db.dynamodb`, `db.gui` (export thin), `db.scripts`, `proto.mqtt`, `proto.nats`,
  `proto.cloud-queues` (code exists), `proto.kafka-auth`, `proto.soap`, `test.eventually`,
  `test.otp`, `test.auth-security`, `test.mock-verify`, `test.hooks`, `test.fixtures`,
  `test.parallel`, `test.storage` (partial), `gui.import-dialog`, `gui.messaging`, `http.proxy`.

### 4.8 Competitive gaps

Only gaps that help a test author write, debug or trust a test are listed. Source:
`competitive-db-messaging` research (2026-12-04).

| ID | Gap | Seen in | Severity | Status | Notes |
|---|---|---|---|---|---|
| COMP-01 | Consumer-group lag and "wait for message" as assertions (lag 0 within N s; key X on partition N) | Kafbat, Offset Explorer | Medium | Open | Lag is visible in the desktop and CLI today, not assertable |
| COMP-02 | Schema Registry in the desktop (auth, decode, schema-encoded produce) | Kafbat, Offset Explorer, Restura | Medium | Open | Engine supports it; desktop has URL only |
| COMP-03 | MSK IAM via AWS profiles/SSO, as a form option | Kafbat | Medium | Open | See MSG-06 |
| COMP-04 | Message filters on consume in the same expression language as assertions | Kafbat (CEL) | Low | Open | |
| COMP-05 | MQTT topic tree, retained-message setup/teardown, last-vs-previous diff | MQTT Explorer | Low | Open | |
| COMP-06 | Redis MONITOR/profiler capture during a step | Redis Insight | Low | Open | Fits "capture what the app sends out" |
| COMP-07 | Binary value decoders (MessagePack, Protobuf, HEX) before asserting | Redis Insight | Low | Open | |
| COMP-08 | DB before/after snapshot and diff assertions | DbGate, DBeaver data compare | Medium | Open | |
| COMP-09 | Import connection definitions from other tools | DBeaver, DbGate, Kafbat | Low | Open | Depends on UX-01 |
| COMP-10 | CI templates for GitLab, Jenkins, Azure | – (old audit `run.ci` partial; workflow F16) | Medium | Open | Only the GitHub Action exists |
| COMP-11 | `pm.execution.location` / `runRequest` | Postman v11 | Low | Open | See COR-12 |
| COMP-12 | Keybinding overrides | most desktop tools | Low | Open | `rigel-app-core` keymap exists unused (UX-10) |
| COMP-13 | MCP server for collections | Kafbat, Restura | Low | Deferred (ADR 0016, 2.0) | Owner decision |

---

## 5. Competitive position

Detailed API-client and test-tool comparison: [`docs/COMPETITIVE_ANALYSIS.md`](../COMPETITIVE_ANALYSIS.md)
(researched 2026-12-02). In short: Postman is proprietary and account-based; Bruno, Insomnia and
Hoppscotch are open core with paid team or git-UI features; Rigel is native (gpui), fully open
source, sandboxed `pm.*`, and covers capture, mocks, databases and messaging in one tool.

| Tool | Domain | Stack | License | Testing / CI | Relevant to Rigel |
|---|---|---|---|---|---|
| Restura | HTTP, GraphQL, gRPC, WS, Socket.IO, SSE, Kafka, MQTT, MCP | React; web, Electron, Docker | MIT | `restura-cli` with JUnit/HTML/JSON; QuickJS `pm` alias | Closest in positioning; no DB, Redis, capture or cross-system assertions; ~5 stars, single maintainer |
| DbGate | SQL, Mongo, Redis | Electron + web | GPL-3.0 + paid Premium | none | Data compare and editing behind Premium |
| DBeaver | 150+ SQL; NoSQL paid | Java/Eclipse | Apache-2.0 + paid editions | none (dbvr scope unverified) | Mock data generation; driver breadth |
| Beekeeper Studio | SQL + Redis | Electron | GPL-3.0 + commercial | none | Clean UI; thin free tier |
| Redis Insight | Redis | Electron | SSPL | none | Profiler, streams, formatters |
| Redis Commander | Redis | Node web | MIT | none | Read-only mode; slow maintenance |
| Offset Explorer | Kafka | Java desktop | Proprietary (free personal use) | admin CLI | Schema decoding, offsets |
| Kafka UI (provectus) | Kafka | Java web | Apache-2.0 | none | Dormant since 2024-04 |
| Kafbat UI | Kafka | Java web | Apache-2.0 | none | Lag, CEL filters, MSK IAM, MCP server |
| MQTT Explorer | MQTT | Electron | Creative Commons variant | none | Topic tree, retained handling |
| Postman | HTTP + protocols | desktop + web | proprietary | Postman CLI, Newman | `pm.*` reference API |
| Bruno | HTTP, GraphQL, gRPC, WS | Electron | MIT open core | `bru run` | Git-native files |
| Insomnia | HTTP, GraphQL, gRPC, WS, SSE | Electron | Apache-2.0 | `inso` | Most features need an account |
| Hoppscotch | HTTP, GraphQL, WS, SSE, Socket.IO, MQTT | Vue web + Tauri | MIT | `hoppscotch-cli` | Web-first |

**Where Rigel leads.**
- One versioned test can span HTTP, SQL, Kafka, Redis, mail/webhook capture, logs and traces.
  None of the tools reviewed can express that; Tracetest comes closest but needs a server and
  OpenTelemetry instrumentation.
- The same test runs headless in CI with JUnit reports. None of the data tools has assertions or
  pass/fail.
- Captures outbound traffic (mail, webhooks, SMS) in the test timeline.
- Native single binary with a Postman-compatible engine; all others are Electron, Java or Node.
- Fully open source with no feature gates; git-native text files.

**Genuine gaps worth addressing** (testing-relevant only): COMP-01, COMP-02, COMP-03, COMP-08,
COMP-10 first; then COMP-04 to COMP-07, COMP-09, COMP-11, COMP-12.

**What not to copy.**
- DBA and admin features: backups, schema deploy and sync, ER diagrams, query designers, DBA
  dashboards, RBAC.
- A web or self-hosted target (every competitor has one; Rigel is desktop first, and the server
  is paused).
- Paid feature gates, cloud sync of connections, account requirements.
- AI chat inside data tools (AI/MCP is release 2.0).
- Full schema compare; an e2e-sized before/after snapshot (COMP-08) covers the testing need.

---

## 6. What this audit could not verify

- **Live services were not run.** `RIGEL_TEST_SERVICES` and `RIGEL_DOCKER_TESTS` suites were not
  executed, and Docker services were not started. Driver behaviour (TLS defaults, cancel,
  read-only escapes in DB-05/DB-06, MSSQL timeout state in DB-13) and broker behaviour (MSG-01
  redelivery counts, NATS reconnects in MSG-07) are from code reading only.
- **The desktop was not launched or screenshotted.** All UX and performance findings come from
  code reading. Memory figures in PERF-01 are estimates from the caps in code.
- **Windows was not built.** UX-05 (menu bar, AltGr) is Suspected and needs a real Windows
  laptop.
- **Suspected findings** need a test or a live run to confirm: SEC-06, SEC-12, SEC-18, SEC-19,
  DB-06, DB-13, the PG cancel race in DB-19, MSG-07, parts of MSG-10, WF-04 (continued side
  effects), COR-06, COR-10, UX-05.
- **The five fixes in this session** were checked by reading their commits and tests. The gate
  numbers above were measured on `bad52e1`, before the fixes; this document does not record a
  gate run on the fixed head (`3612aa0`).
- **Not re-audited:** the MCP redactor (per SECURITY.md), the paused `rigel-server`, release
  packaging and signing, binary sizes, and whether gpui reaches the vulnerable `grid` function.
