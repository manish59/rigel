# Rigel remediation roadmap

Plan for the findings in [`PRODUCT_AUDIT.md`](PRODUCT_AUDIT.md) (audit date 2026-12-04, base
commit `bad52e1`). Each task lists the finding IDs it closes. A task is marked done only with a
commit hash.

Priorities:
- **P0** security, data loss, severe correctness.
- **P1** broken core workflows and major integration gaps.
- **P2** UX, performance, incomplete workflows, documentation drift.
- **P3** valuable enhancements from competitive gaps.
- **P4** future or deferred by the owner.

Complexity: S (under a day), M (a few days), L (one to two weeks), XL (more than two weeks or
several lanes).

Every task must pass the quality gates in `CLAUDE.md` (`cargo fmt --all`,
`cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`). New
decisions (shared run builder, connections schema, production flag, CI trust default) need an
ADR in `docs/decisions/`.

## Progress log

| Task | Finding | Commit | Notes |
|---|---|---|---|
| P0-01 CI false green on untrusted runs | SEC-07 | `211e73d` | Restricted run with skipped scripts exits 1 naming `--trust`; GitHub Action `trust` input (default false). Report labels remain in P1-04 |
| P0-02 `{{vars}}` in DB item SQL | DB-01 | `0546052` | SQL with `{{vars}}` refused (use `params`); JSON statements escape values |
| P0-03 Mock `body_file` path traversal | SEC-01 | `731ce91` | Paths leaving the collection (incl. symlinks) refused. Host-header check remains (P2-10) |
| P0-04 Code-first tests in restricted trust | SEC-03 | `0ab32c6` | Engine `run_test_files` refuses; covers desktop "Run tests" |
| P0-05 Report and console secret masking | SEC-05 | `3612aa0` | CLI `run` and `send` always mask known secrets. Desktop stream residual is SEC-06 (P1-01) |
| P0-06 (part) DB secret env fallback | SEC-08 | `7a860e4` | `RIGEL_SECRET_<NAME>` only, in `rigel-db` and `rigel-integrations`. `c95da7f`: `rigel db query/schema` refuse untrusted collections; ssh argv rejects option-like user/host and ends options with `--` (SEC-18). Desktop DB window, DB tabs and fixtures trust gate landed in the peer database lane (`13bc6c0`, merged in `ee28a22`): `DbContext.trusted`, Full only, `conn::open` refuses untrusted. P0-06 is done. Breaking: bare `PG_PASSWORD` is no longer read |
| P0-07 One-shot production confirmation | DB-02 | `b158552` | Confirmation is stored per run; gpui test `db_production_confirmation_is_one_shot` fails without the fix |
| P0-08 (part) Fixtures honour `allow_writes` | DB-04 | `eba3d55` | **Open:** production rule from the active environment with typed confirmation |
| P0-09 (part) AMQP live view does not consume | MSG-01 | `62000fb` | `AmqpConsume::peek`: manual-ack mode, never acked, broker requeues on channel close (messages are marked redelivered; quorum queues count it as a delivery). **Open:** SQS / Service Bus / Pub/Sub views and `pm.messages` SQS deletes; needs an owner decision (see below) |
| P0-11 Trust-gate insecure TLS | SEC-10, SEC-11 | `74bd54d` | Kafka `tls.insecure_skip_verify` needs `--insecure`; desktop realtime/gRPC refuse file-set `insecure` when untrusted. CLI protocol items were already refused untrusted (audit corrected). Follow-up: desktop messaging `insecure`; desktop gRPC file paths resolve against the collection and stay inside it when untrusted |
| P0-12 SQL read-only classifier bypasses | DB-05, DB-06 | `77328b8` | SQL Server `DENY`/`DBCC`/`OPENQUERY`/`OPENROWSET`/`xp_`/`sp_`, Postgres `set_config` and side-effect functions (also quoted), MySQL `/*! */`. Verified by unit tests on the classifier; live-server confirmation not run. **Open:** a server-side read-only mode for SQL Server (none exists) |
| P0-13 Redis scripting and admin ban | DB-07 | `085dd84` | Store driver and desktop Redis console share the never list (scripts, FLUSHALL/FLUSHDB, CONFIG, KEYS, SWAPDB...). Follow-up: Mongo empty-filter update/delete needs `"all": true`. **Open:** mass Redis DEL/UNLINK |
| P0-14 Default request timeout and Ctrl-C in `rigel run` | COR-01 | `3a5c2b5` | 5 min default (`--timeout-request 0` off); first Ctrl-C cancels via the engine flag (teardown and reports run, exit 1), second exits 130. Tests in `crates/rigel-cli/tests/run_hang.rs`. **Open:** desktop Stop through the same cancel path (P1) |
| P0-10 Per-send network settings | SEC-09 | `173cbb2` | Collection `[network]` travels in `ExecParams`; the shared client keeps the app settings. Test `a_trusted_collections_network_does_not_stick_to_the_shared_client` fails without the fix. `set_base_dir` is still a shared mutation (low risk: path base only) |

Also landed in this session, not from audit findings: `3c9e550` (add a DB connection from a
database tab) and `d98dfbf` (DB form scrolls in a tab; form errors are not query failures).

**Next exact task:** P1-01 (one shared run-options builder in a library crate, so the desktop
runs DB and messaging steps). P1-01 waits for the peer messaging/storage/observability
connection lane to merge (it owns `rigel-messaging` config, Kafka profile location,
`rigel-integrations` config and the desktop messaging/Kafka panels). P0-09 waits for the owner's
decision on cloud queues. P0-08 is done: fixtures refuse untrusted workspaces, read-only
connections, production-named connections and connections tagged with a production
environment (stricter than a typed confirmation; P1-05 moves this to the shared rule).

**Decision needed from the owner (P0-09, cloud queues):** SQS, Service Bus and Pub/Sub have no
true peek: every receive hides the message from the app's real consumers for the visibility
period and raises its delivery count, so a continuously polling "watch" view eventually sends
messages to the dead-letter queue. Options: (a) replace continuous watching with an explicit
"Receive N messages" action that warns about receive counts and releases the messages at once
(`ChangeMessageVisibility 0`, abandon, `modifyAckDeadline 0`); (b) keep watching but hold each
message invisible while the view is open and release everything on stop (still hides them from
the app while open); (c) watch only a test-owned subscription or queue (fan-out copy), never the
app's queue. Recommendation: (a) for queues, (c) for topics.

## Priority adjustments

The owner's prioritisation is kept. These placements are additions for findings the owner's list
did not name, with the reason:
- SEC-04 (`rigel test` trust per root) goes in P1-17: same trust-bypass class as SEC-03, small.
- SEC-12 and COR-10 (token cache scope, single-flight) join the OAuth task P1-12: same code.
- SEC-18 (ssh argv) joins P0-06: the security audit lists it as a dependency of SEC-08.
- MSG-04 (Kafka `--commit` rewind) and MSG-05 (`pm.messages` TLS stub) go in P1: data-loss risk
  for production consumer groups, and private-CA brokers are unusable from steps.
- DB-11 and DB-14 (TLS default, connect timeout) go in P1-16: engine defaults, small, and they
  affect every surface.
- SEC-14 (MCP bind address) goes in P2-10, not P4: the command ships today even though AI/MCP is
  release 2.0.
- No owner-listed item was moved to a different priority.

---

## P0: security, data loss, severe correctness

### P0-01 to P0-05: done
See the progress log.

### P0-06 DB connection env-var fallback and trust gate
- **Description:** Remove the bare `std::env::var(name)` fallback in
  `ResolveContext::secret` (allow `RIGEL_SECRET_*` only). Gate the desktop DB window, DB tabs,
  fixtures and `rigel db` on workspace trust, as the runner does. In restricted collections,
  refuse connections (or require a confirmation that shows host and user) and refuse `[ssh]`.
  Harden the ssh argv: reject `user`/`host` starting with `-` or containing whitespace or
  control characters, and add `--` before the destination.
- **Acceptance criteria:** A `databases/x.toml` with `password_var = "GITHUB_TOKEN"` resolves
  nothing unless the value comes from variables, keychain or `RIGEL_SECRET_GITHUB_TOKEN`. In a
  restricted collection, Test connection, query, fixtures and `rigel db query` refuse with a
  message naming trust. `[ssh]` is refused when restricted. `user = "-oProxyCommand=x"` is
  rejected.
- **Files/crates:** `crates/rigel-db/src/config.rs`, `crates/rigel-db/src/tunnel.rs`,
  `crates/rigel-cli/src/cmd_db.rs`, `apps/rigel-desktop/src/panels/database/{conn.rs,mod.rs}`,
  `apps/rigel-desktop/src/proto_tab.rs`, `apps/rigel-desktop/src/panels/coll_settings/fixtures.rs`,
  `SECURITY.md`.
- **Tests:** unit tests for the resolver (bare name refused, prefixed name allowed); `rigel db`
  CLI test in a restricted collection; desktop model test for the trust refusal; tunnel argv
  tests for leading `-`.
- **Dependencies:** none.
- **Complexity:** M.
- **Closes:** SEC-08, SEC-18.

### P0-07 One-shot production-write confirmation in the desktop DB view
- **Description:** Replace the long-lived `confirmed` flag with a per-run approval: compare-and-swap
  to false in `launch` before spawning; pass "approved" into `run_statements`; reset on supersede
  and abort.
- **Acceptance criteria:** After one confirmed production write, a second Run (or Cmd+Enter while
  running) shows the typed confirmation again.
- **Files/crates:** `apps/rigel-desktop/src/panels/database/mod.rs`,
  `apps/rigel-desktop/src/panels/database/conn.rs`.
- **Tests:** desktop model test: confirm, launch, launch again → guard asks again; superseded run
  does not leave approval set.
- **Dependencies:** none.
- **Complexity:** S.
- **Closes:** DB-02.

### P0-08 Fixtures respect read-only and production
- **Description:** `run_sql` honours `cfg.allow_writes` (or an explicit fixture opt-in), resolves
  with the active environment and applies the production rule with typed confirmation. Until
  P1-05 lands, use the desktop `is_production` with the environment, not the connection name.
- **Acceptance criteria:** A connection with `allow_writes = false` refuses fixture SQL. A
  production environment requires typed confirmation.
- **Files/crates:** `apps/rigel-desktop/src/panels/coll_settings/fixtures.rs`,
  `apps/rigel-desktop/src/panels/database/conn.rs`.
- **Tests:** fixtures model tests for read-only refusal and production confirmation.
- **Dependencies:** P0-06 (trust gate in the same file); switches to the shared rule in P1-05.
- **Complexity:** S.
- **Closes:** DB-04.

### P0-09 Non-destructive message viewing and waits
- **Description:** AMQP live view: a server-named exclusive auto-delete queue bound to the named
  exchange/routing key; consuming a named queue only behind an explicit "Consume (removes
  messages)" toggle with bounded prefetch. SQS view: `VisibilityTimeout=0` or release after
  receive. Service Bus: abandon the lock after display. Pub/Sub: `modifyAckDeadline(0)`.
  `pm.messages` SQS: delete only the matched message, release the rest; AMQP waits stop
  consuming the named queue by default. Fix the `session.rs:448` docstring; add a "this view
  consumes messages" banner where consumption remains. Review the CLI defaults (`sqs receive`,
  `pubsub`, `servicebus`, `nats sub --durable`) so non-matching messages are not deleted when a
  filter is used.
- **Acceptance criteria:** Opening the AMQP, SQS, Service Bus or Pub/Sub view on a queue leaves
  its message count and delivery counts unchanged (for SQS/Service Bus: receive counts no longer
  climb every visibility period). A `pm.messages` SQS wait for one order leaves other messages on
  the queue.
- **Files/crates:** `apps/rigel-desktop/src/panels/protocols/messaging/{session.rs,model.rs}`,
  `crates/rigel-messaging/src/{model.rs,amqp.rs}`,
  `crates/rigel-queues/src/{sqs.rs,servicebus.rs,pubsub.rs}`, `crates/rigel-cli/src/e2e_messages.rs`,
  `crates/rigel-cli/src/cmd_queues.rs`, `crates/rigel-messaging/src/nats.rs`.
- **Tests:** wiremock tests asserting SQS `DeleteMessage` only for the match and
  `ChangeMessageVisibility(0)` for others; Service Bus abandon call; Pub/Sub `modifyAckDeadline`;
  AMQP live test (opt-in, testenv RabbitMQ) that the queue depth is unchanged after viewing.
- **Dependencies:** none.
- **Complexity:** L.
- **Closes:** MSG-01.

### P0-10 Per-send network settings; never mutate the shared desktop client
- **Description:** Pass collection network settings (and base dir) with each send, for example
  as an argument to `send_filtered`, instead of `HttpClient::set_network` on a shared `Arc<Inner>`.
  Restricted collections and collections without `[network]` use the app preferences.
- **Acceptance criteria:** After a send from a trusted collection with `verify = false`, a send
  from a restricted collection verifies TLS. Two concurrent sends from different collections use
  their own settings.
- **Files/crates:** `crates/rigel-engine/src/{http.rs,single.rs,runner.rs}`,
  `apps/rigel-desktop/src/{exec.rs,app.rs,proto_tab.rs}`.
- **Tests:** engine test with two collections sharing one client (TLS-off then restricted);
  concurrency test for `network`/`base_dir`.
- **Dependencies:** none.
- **Complexity:** M.
- **Closes:** SEC-09.

### P0-11 Trust-gate insecure TLS on Kafka profiles and protocol items
- **Description:** Apply `ProfileTrust::allow_insecure_properties` to `tls.insecure_skip_verify`
  with a warning. Pass trust to every desktop protocol view (realtime, gRPC, messaging). When
  restricted, force `insecure = false` with the HTTP warning, in the desktop and in CLI items
  (`e2e_protocols.rs`). Refuse gRPC `proto` paths outside the collection.
- **Acceptance criteria:** An untrusted Kafka profile with `insecure_skip_verify = true` verifies
  certificates and shows a warning. An untrusted WS/gRPC item with `insecure = true` verifies
  certificates. A `proto = "../../x.proto"` is refused.
- **Files/crates:** `crates/rigel-stream/src/config.rs`,
  `apps/rigel-desktop/src/panels/protocols/{tab.rs,realtime/mod.rs,grpc/bound.rs,kafka/session.rs}`,
  `crates/rigel-cli/src/{e2e_protocols.rs,e2e_messages.rs}`.
- **Tests:** `config.rs` unit test for the field (mirrors the properties-gate tests at
  `config.rs:562-600`); CLI tests for restricted `insecure`; proto path containment test.
- **Dependencies:** none.
- **Complexity:** M.
- **Closes:** SEC-10, SEC-11.

### P0-12 SQL read-only hardening for SQL Server, Postgres and MySQL (verify, then fix)
- **Description:** First confirm DB-06 against live Postgres and MySQL (testenv). SQL Server: an
  allowlist (one SELECT-family statement), reject `OPENQUERY`, `OPENROWSET`, `OPENDATASOURCE`,
  and run reads inside `BEGIN TRAN ... ROLLBACK` with snapshot isolation. Postgres: deny
  `SET_CONFIG`, `PG_TERMINATE_BACKEND`, `PG_CANCEL_BACKEND`, `DBLINK%`, `LO_%`, `PG_ADVISORY%`,
  `PG_READ_*FILE`, and wrap reads in `BEGIN READ ONLY` (or re-assert per statement). MySQL: treat
  `/*!` as code. Document that only a read-only login is a real boundary.
- **Acceptance criteria:** Each statement listed in DB-05 and DB-06 is classified as a write (or
  refused) on a read-only connection. Live tests confirm Postgres read-only survives
  `set_config`.
- **Files/crates:** `crates/rigel-db/src/{classify.rs,mssql.rs,postgres.rs,mysql.rs}`,
  `docs/` DB safety page, `SECURITY.md`.
- **Tests:** classifier unit tests for every keyword and function named in DB-05/DB-06;
  `live-db` tests (opt-in) for Postgres `set_config` and MySQL `/*! */`.
- **Dependencies:** testenv running for the verification step.
- **Complexity:** M.
- **Closes:** DB-05, DB-06.

### P0-13 Redis scripting/admin ban; empty-filter guard for NoSQL writes
- **Description:** Add `EVAL`, `EVALSHA`, `FCALL`, `FUNCTION`, `SCRIPT`, `SAVE`, `BGSAVE`,
  `BGREWRITEAOF`, `CLIENT`, `SWAPDB`, `FAILOVER`, `CLUSTER`, `WAIT` to `NEVER` (or behind a
  separate `allow_admin`). Require confirmation for Mongo `delete_many`/`update_many` with an
  empty filter and for mass DEL/UNLINK.
- **Acceptance criteria:** `EVAL "redis.call('FLUSHALL')" 0` is refused with writes allowed.
  `delete_many({})` asks for confirmation.
- **Files/crates:** `crates/rigel-db-nosql/src/{redis_store.rs,mongo.rs,dynamo.rs}`.
- **Tests:** extend `writes_allowed_but_destructive_commands_never` to every new command; Mongo
  plan test for empty filters.
- **Dependencies:** none.
- **Complexity:** S.
- **Closes:** DB-07.

### P0-14 Default request timeout and Ctrl-C handling in `rigel run`
- **Description:** Default `--timeout-request` (for example 30 s, documented, overridable; `0`
  disables). Install a `ctrl_c` handler in `run` that sets `opts.cancel`, lets teardown,
  `after_all` and reports finish, and aborts on a second Ctrl-C; exit 130.
- **Acceptance criteria:** A wiremock server that accepts and never responds fails the request
  after the default timeout. Ctrl-C during a run writes reports and the run record and runs
  `after_all`.
- **Files/crates:** `crates/rigel-cli/src/main.rs`, `crates/rigel-engine/src/http.rs`,
  `docs/cli.md`.
- **Tests:** CLI test with a stalled wiremock response; CLI test sending SIGINT to a child
  process (Unix) and checking the report file and exit code.
- **Dependencies:** none. P1-02 extends the same cancel path to the in-flight send and the desktop.
- **Complexity:** M.
- **Closes:** COR-01 (timeout and Ctrl-C parts), DOC-15 (timeout part).

---

## P1: broken core and major integration

### P1-01 Shared run-environment library and one run-options builder
- **Description:** Move `DbHub`, `MessageHub`, `e2e_protocols::Protocols`, `build_hubs` and
  `build_integrations` out of the `rigel-cli` binary into a library crate (`rigel-app-core` or a
  new crate; record in an ADR). Add one builder (for example
  `RunEnvironment::build(root, collection, env, overrides, trust) -> RunOptions`) used by CLI
  `run`/`send`, desktop Send, Runner, Runs, Load, the runner agent and MCP. It wires DB, messages,
  protocols, integrations, capture globals, keychain secrets, `secret_resolver`, policy guard,
  app network, globals and the secret list for streamed results. Fix the engine error text to
  "this runner has no database backend".
- **Acceptance criteria:** `testenv/collection` (01-sql, 02-nosql, 03-messaging) and
  `examples/e2e-orders` run from desktop Runner/Runs and pass where the CLI passes (with services
  up). Send and Runner produce identical wire requests for the same item. Restricted mode still
  refuses `pm.db` and non-HTTP items.
- **Files/crates:** `crates/rigel-cli/src/{e2e_db.rs,e2e_messages.rs,e2e_protocols.rs,main.rs,cmd_send.rs}`,
  new or existing library crate, `apps/rigel-desktop/src/{exec.rs,panels/runner,panels/runs/exec.rs,panels/load/mod.rs,panels/host.rs}`,
  `crates/rigel-mcp/src/server.rs`, `crates/rigel-runner/src/exec.rs`,
  `crates/rigel-engine/src/protocol.rs`, `docs/tasks/ui-parity.md`.
- **Tests:** desktop e2e test running a collection with one DB and one Kafka item (wiremock or
  opt-in services); "Send vs Runner wire request" test; builder unit tests per entry point;
  restricted-mode regression tests.
- **Dependencies:** ADR for the builder.
- **Complexity:** XL.
- **Closes:** WF-01, WF-02, WF-05, WF-09, SEC-06.

### P1-02 One cancel path: desktop Stop and CLI Ctrl-C through the engine cancel flag
- **Description:** Desktop Runner and Runs set `RunOptions.cancel` on Stop and keep awaiting, so
  teardown and `after_all` run and the summary records `cancelled: true`; a second click
  hard-aborts. Pass cancel into `RunnerHost.cancel` so `pm.eventually` and `sleep` stop. Race the
  in-flight send against the cancel flag. Keep cancelled runs in history.
- **Acceptance criteria:** Stop during a run with an `after_all` runs it; the run stays in history
  as cancelled; a script waiting in `pm.eventually` returns promptly after Stop.
- **Files/crates:** `apps/rigel-desktop/src/panels/runner/mod.rs`,
  `apps/rigel-desktop/src/panels/runs/exec.rs`, `crates/rigel-engine/src/{runner.rs,single.rs}`,
  `crates/rigel-script/src/js.rs`, `docs/testing.md`.
- **Tests:** engine test that cancel during a wait ends it and teardown runs; desktop e2e test
  for Stop with `after_all`.
- **Dependencies:** P0-14.
- **Complexity:** M.
- **Closes:** WF-04, COR-01 (in-flight cancel part).

### P1-03 `rigel run --config` honours every saved option
- **Description:** Replace `apply_run_config` with `run_store::apply_config`; add capture,
  correlate and export there or in the P1-01 builder.
- **Acceptance criteria:** A config with seed, before_all, after_all, capture, correlate and
  export_environment behaves the same in `rigel run --config` and the desktop Runs panel.
- **Files/crates:** `crates/rigel-cli/src/main.rs`, `crates/rigel-engine/src/run_store.rs`,
  `docs/cli.md`.
- **Tests:** round-trip test that every `RunConfig` field changes CLI behaviour.
- **Dependencies:** P1-01.
- **Complexity:** S.
- **Closes:** WF-03.

### P1-04 JUnit and Markdown include hooks, skipped cases, steps and restricted state
- **Description:** Emit `<testsuite name="hooks">` with one case per hook; skipped requests as
  skipped cases; hooks and e2e steps in the Markdown failure block; "restricted / N scripts
  skipped" in Markdown, JUnit and HTML. Add the `trust`/`incomplete` fields to the desktop JSON
  report and Markdown to the desktop reporters.
- **Acceptance criteria:** A run whose `before_all` fails produces a failing JUnit case and a
  Markdown failure entry naming the hook.
- **Files/crates:** `crates/rigel-engine/src/{report_junit.rs,report_html.rs}`,
  `crates/rigel-cli/src/report_md.rs`, `apps/rigel-desktop/src/panels/runner/options.rs`.
- **Tests:** report snapshot tests for hook failure, skipped request, restricted run.
- **Dependencies:** none.
- **Complexity:** S.
- **Closes:** COR-02, SEC-07 (report-label residual).

### P1-05 One "production" rule
- **Description:** Add an explicit `production = true` field to environments, with name and
  colour heuristics as fallback, and one shared function in `rigel-engine` (or `rigel-policy`).
  Use it in CLI `db`, `pm.db`, desktop DB, fixtures, integrations, MCP and policy. Add a
  production guard for publish: `--allow-prod-publish` in the CLI, typed confirmation in the
  desktop.
- **Acceptance criteria:** One test table of environment names and colours gives the same answer
  on every surface. `rigel db query -e production --allow-writes` asks for (or requires) the
  production flag. Publishing to a production environment needs the flag or confirmation.
- **Files/crates:** `crates/rigel-model` (environment), `crates/rigel-engine` or
  `crates/rigel-policy`, `crates/rigel-cli/src/{cmd_db.rs,e2e_db.rs,e2e_publish.rs}`,
  `apps/rigel-desktop/src/panels/{database/conn.rs,coll_settings/integrations.rs,coll_settings/fixtures.rs,protocols}`.
- **Tests:** shared table test; CLI tests for `db query` and publish in production.
- **Dependencies:** ADR (environment field).
- **Complexity:** M.
- **Closes:** DB-03, MSG-02.

### P1-06 One Kafka profile location
- **Description:** Until the connections model (P2-01) lands, have the Kafka tab and the run path
  search both `kafka/*.kafka.toml` and `messaging/<profile>.toml`, and show the resolved path in
  the tab.
- **Acceptance criteria:** A profile picked in the Kafka tab is the one `rigel run` uses.
- **Files/crates:** `apps/rigel-desktop/src/panels/protocols/kafka/model.rs`,
  `crates/rigel-stream/src/config.rs`, `crates/rigel-cli/src/e2e_messages.rs`,
  `crates/rigel-model/src/kinds.rs` (doc).
- **Tests:** loader tests for both directories.
- **Dependencies:** none.
- **Complexity:** S.
- **Closes:** WF-07.

### P1-07 Bounded desktop messaging memory
- **Description:** Bounded channels with backpressure (Kafka `blocking_send`, messaging
  `send().await`) or drop-oldest with a "N dropped" counter. Clip bodies (~256 KiB) before the
  channel; keep the full payload on demand. Total byte budget in `LineLog` (for example 64 MiB).
  `held` as a `VecDeque`.
- **Acceptance criteria:** Consuming from Earliest on a topic of 1 MB messages keeps desktop memory
  under the budget; pausing a busy stream does not stall the UI.
- **Files/crates:** `apps/rigel-desktop/src/panels/protocols/{model.rs,pump.rs,kafka/mod.rs,kafka/session.rs,kafka/model.rs,messaging/mod.rs,messaging/session.rs}`.
- **Tests:** `LineLog` byte-budget and eviction tests; `held` cap test; channel backpressure test.
- **Dependencies:** none.
- **Complexity:** M.
- **Closes:** PERF-01, PERF-02.

### P1-08 MQTT max packet size
- **Description:** `set_max_packet_size` with a configurable default of 8-16 MiB; clear error on
  oversize.
- **Acceptance criteria:** A 64 KiB payload publishes and is received in desktop, CLI and steps.
- **Files/crates:** `crates/rigel-messaging/src/mqtt.rs`, config docs.
- **Tests:** in-process or testenv test with a ≥64 KiB payload.
- **Dependencies:** none.
- **Complexity:** S.
- **Closes:** MSG-03.

### P1-09 NoSQL truncation and next-page flags
- **Description:** Pass `opts.max_rows` per query to the engine; carry `truncated` and `next_page`
  through `RowStream`; show them in the grid and CLI JSON; fix "Load more" for NoSQL.
- **Acceptance criteria:** A Mongo result cut by the 16 MB cap is reported truncated; DynamoDB
  continuation works from the grid.
- **Files/crates:** `crates/rigel-db/src/core.rs`, `crates/rigel-db/src/session.rs`,
  `crates/rigel-db-nosql/src/conn.rs`, desktop grid, `crates/rigel-cli/src/cmd_db.rs`.
- **Tests:** adapter tests for byte-cap truncation and Dynamo `LastEvaluatedKey`.
- **Dependencies:** owner decision on the `rigel-db` trait change.
- **Complexity:** M.
- **Closes:** DB-08.

### P1-10 Redis and DynamoDB preview queries
- **Description:** Per-kind preview: Redis by key TYPE (GET, HGETALL/HSCAN, LRANGE 0 99, SSCAN,
  ZRANGE 0 99 WITHSCORES, XRANGE COUNT 100, plus TTL); DynamoDB `scan` with limit. Fix
  `starter_query`.
- **Acceptance criteria:** Clicking a Redis key of each type or a Dynamo table shows data.
- **Files/crates:** `apps/rigel-desktop/src/panels/database/model.rs`, model tests.
- **Tests:** one preview test per kind and Redis type.
- **Dependencies:** none.
- **Complexity:** S.
- **Closes:** DB-09.

### P1-11 GraphQL introspection resolves variables, auth and network
- **Description:** Build introspection on `send_one` or the app client with the active
  environment's variables, the `exec::skeleton` auth chain, the app token cache, policy and
  network settings; key `SchemaCache` by interpolated URL and environment.
- **Acceptance criteria:** Introspection works for `{{base_url}}/graphql` with folder-level Bearer
  auth, behind the app proxy.
- **Files/crates:** `crates/rigel-engine/src/graphql.rs`,
  `apps/rigel-desktop/src/panels/request/body/graphql.rs`.
- **Tests:** wiremock test with a variable URL and inherited auth header.
- **Dependencies:** none.
- **Complexity:** M.
- **Closes:** COR-08.

### P1-12 OAuth: "Get token" uses the real cache; cache scoped per collection; single-flight
- **Description:** "Get new access token" resolves auth with active variables and uses `app.client`
  and `app.tokens_handle()`. Key the token cache by collection root as well. Add a per-key mutex or
  `OnceCell` so only one fetch or refresh runs per key.
- **Acceptance criteria:** A token fetched in the Auth panel is used by the next Send and listed in
  the token manager. A token from collection A is not attached in collection B. N parallel
  requests with an expired token cause one refresh.
- **Files/crates:** `apps/rigel-desktop/src/panels/request/auth.rs`, `apps/rigel-desktop/src/app.rs`,
  `crates/rigel-engine/src/auth/{oauth2.rs,mod.rs}`.
- **Tests:** wiremock test counting token requests under parallel sends; cache-scope unit test.
- **Dependencies:** none.
- **Complexity:** M.
- **Closes:** COR-09, SEC-12, COR-10.

### P1-13 Retries never repeat non-idempotent side effects
- **Description:** No retries for `kafka`/`message`/`db` write items unless the item opts in;
  document that retries re-run scripts.
- **Acceptance criteria:** `--retries 2` on a failing Kafka produce item publishes once.
- **Files/crates:** `crates/rigel-engine/src/runner.rs`, `crates/rigel-model/src/kinds.rs`,
  `docs/testing.md`.
- **Tests:** runner test counting side-effect calls under retries.
- **Dependencies:** none.
- **Complexity:** S.
- **Closes:** COR-03.

### P1-14 WebSocket step Lagged handling
- **Description:** Collect from `MessageLog::since(seq)` in CLI steps, as the desktop does; report
  `dropped` and fail `expect_messages` if any were dropped.
- **Acceptance criteria:** A server burst of 1000 frames is fully reflected in `messages[]` or
  the step fails with a dropped count.
- **Files/crates:** `crates/rigel-cli/src/e2e_protocols.rs` (moves with P1-01),
  `crates/rigel-realtime/src/ws.rs`.
- **Tests:** in-process burst test.
- **Dependencies:** none (coordinate with P1-01 file moves).
- **Complexity:** S.
- **Closes:** MSG-11.

### P1-15 Nightly live-services CI and one real cross-system flow
- **Description:** A nightly and `workflow_dispatch` job that starts `testenv` services and runs
  `scripts/test-services.sh test` (DB live tests, `e2e_stack`, `e2e_services`, Kafka docker tests).
  Add free emulators: Schema Registry, a SASL_SSL Kafka listener, ElasticMQ, Pub/Sub emulator.
  Add one golden flow collection plus a small demo app (HTTP → Postgres row → Kafka event → Redis
  key → Loki log → OTLP trace) run through the CLI and the desktop runner, with summaries diffed.
  Make Kafka `listen` wait for partition assignment.
- **Acceptance criteria:** The nightly job is green; the golden flow passes from both CLI and
  desktop with matching summaries.
- **Files/crates:** `.github/workflows/`, `testenv/`, `scripts/test-services.sh`,
  `crates/rigel-cli/tests/`, `apps/rigel-desktop/src/e2e_tests/`, `examples/`.
- **Tests:** the job itself; a desktop headless runner test for the golden flow.
- **Dependencies:** P1-01 for the desktop half.
- **Complexity:** L.
- **Closes:** WF-10; provides live evidence for DOC-07.

### P1-16 Database driver defaults: verified TLS for remote hosts, connect timeout
- **Description:** When `[tls]` is absent and the host is not loopback, default Postgres and
  MySQL to `verify-full` (or at least `require`). Wrap connect and ping in
  `tokio::time::timeout`.
- **Acceptance criteria:** A remote Postgres without TLS fails with a clear message unless TLS is
  configured off explicitly. Test connection to a blackholed host fails within the timeout.
- **Files/crates:** `crates/rigel-db/src/{postgres.rs,mysql.rs,mssql.rs,session.rs,config.rs}`.
- **Tests:** config unit tests for the default; connect timeout test against a non-routable
  address or a listener that never answers.
- **Dependencies:** none.
- **Complexity:** S.
- **Closes:** DB-11 (engine default), DB-14.

### P1-17 Kafka commit safety, `pm.messages` TLS, `rigel test` trust per root
- **Description:** Kafka: `StartPosition::Committed` as the default with `--group`; refuse
  `--commit` with explicit `--from` unless `--force-reset`; never commit lower than the group's
  offset unless asked. `pm.messages`: map `ca_file`, `client_cert`, `client_key` and trust-gated
  `insecure` into `TlsOptions`; error on ignored settings. `rigel test`: decide trust per root.
- **Acceptance criteria:** `rigel kafka consume --group g --commit --from earliest` is refused
  without `--force-reset`. A step against a broker with a private CA works with `ca_file`.
  `rigel test trusted/ untrusted/` runs the second root restricted.
- **Files/crates:** `crates/rigel-cli/src/{cmd_kafka.rs,e2e_messages.rs,cmd_test.rs}`,
  `crates/rigel-stream/src/kafka.rs`, `crates/rigel-messaging/src/tls.rs`.
- **Tests:** Kafka start-position unit tests; TLS mapping tests; multi-root trust test.
- **Dependencies:** P0-11 (trust gate for `insecure`).
- **Complexity:** M.
- **Closes:** MSG-04, MSG-05, SEC-04.

---

## P2: UX, performance, incomplete workflows, documentation

### P2-01 Unified connections model and Connections screen
- **Description:** One `connections/<name>.toml` schema: a common conceptual interface (kind,
  host, port, user, `secret_var`, `tls{}`, `ssh{}`) with protocol-specific `options`. Loaded by
  `rigel-db`, `rigel-stream`, `rigel-messaging`, `rigel-queues`, `rigel-integrations` and the
  CLI. One Connections screen reachable from the sidebar: list, edit, delete, TLS, SSH, test,
  status, per-environment values. Secrets only in the keychain (no literal fields; refuse
  literal `sasl_password`/`secret` on save). Items reference a connection by name. Migration keeps
  old files readable. Add Edit/Delete and TLS/SSH to the DB form as the first step.
- **Acceptance criteria:** One Redis or Kafka server is configured once and used by the DB view,
  messaging view and runs. No connection secret is written to a collection file.
- **Files/crates:** `rigel-model`, `rigel-db`, `rigel-stream`, `rigel-messaging`, `rigel-queues`,
  `rigel-integrations`, `rigel-cli`, `apps/rigel-desktop/src/panels/{database,protocols,coll_settings}`.
- **Tests:** schema round-trip and migration tests; loader tests per crate; desktop form tests
  (edit keeps unknown fields).
- **Dependencies:** ADR; P1-06.
- **Complexity:** XL.
- **Closes:** UX-01, UX-02, UX-12, SEC-19, DB-11 (form part).

### P2-02 Storage, logs and traces UI
- **Description:** Form editor with Test connection; a Logs/Traces drawer that queries by the last
  send's run id or trace id; minimal object browser for storage.
- **Acceptance criteria:** After a Send, the user can see the matching Loki lines and Jaeger trace
  without leaving the app.
- **Files/crates:** `apps/rigel-desktop/src/panels/coll_settings/integrations.rs`,
  `crates/rigel-integrations`.
- **Tests:** wiremock tests for query-outside-run APIs; desktop model tests.
- **Dependencies:** P2-01.
- **Complexity:** L.
- **Closes:** UX-03.

### P2-03 Workbench layout and command palette entities
- **Description:** Activity bar (Collections, Environments, Connections, Captures, Runs, Git);
  Inbox, Mock, Proxy, Runs and NetLog as dockable tabs or a bottom panel. Palette providers for
  requests, environments, connections, saved runs and recent tabs, with prefix modes. Rename
  protocol "toggle" actions or focus an existing empty tab; delete legacy sheet paths.
- **Acceptance criteria:** Inbox and a request tab are visible together; Cmd-P finds a request by
  name among 10k.
- **Files/crates:** `apps/rigel-desktop/src/{panels/host.rs,chrome.rs,sidebar.rs,palette.rs,render.rs,session_ui.rs}`.
- **Tests:** palette provider tests at budget scale; desktop e2e for docking.
- **Dependencies:** `docs/design/system.md`.
- **Complexity:** L.
- **Closes:** UX-04, UX-06, UX-07.

### P2-04 Consistent controls, states and keyboard focus
- **Description:** Replace `protocols/form.rs::button` and `DatabaseView::btn` with `ui::button`.
  Typed `Notice{level, text}` instead of keyword sniffing. Shared empty states for protocol logs.
  One verb set (Send/Run, Cancel, Disconnect). Complete keyboard reachability; high-contrast
  palette.
- **Acceptance criteria:** Tab reaches Connect, Produce and Publish; "0 errors" renders as
  success; every busy view offers the same cancel verb.
- **Files/crates:** `apps/rigel-desktop/src/{ui.rs,panels/protocols,panels/database,panels/traffic,app.rs,render.rs,theme.rs}`.
- **Tests:** focus-order tests; notice-level tests; contrast test for the new palette.
- **Dependencies:** none.
- **Complexity:** M.
- **Closes:** UX-08, UX-09, UX-11 (keyboard and contrast part; screen reader waits for gpui).

### P2-05 Streaming and log view performance
- **Description:** Notify the app only on status change; recompute tab dirty state on input
  events. Cache pretty text by `(seq, raw)` and copy via `Arc<str>`. Incremental filtering; mask in
  the session task. Batch Runner, Runs and Load progress with `protocols::pump`.
- **Acceptance criteria:** A busy stream no longer drives full-window re-renders; selecting a
  large message while streaming does not stall.
- **Files/crates:** `apps/rigel-desktop/src/{proto_tab.rs,panels/protocols/{tab.rs,logpane.rs,model.rs,realtime/mod.rs},panels/runner/mod.rs,panels/runs/mod.rs,panels/load/mod.rs}`.
- **Tests:** filter incremental tests; desktop bench for render counts.
- **Dependencies:** P1-07.
- **Complexity:** M.
- **Closes:** PERF-03, PERF-04, PERF-05, PERF-09.

### P2-06 Capture inbox per-event work
- **Description:** Batch inbox and proxy refreshes with `protocols::pump`; cache lowercased
  searchable text and derived detail per item at insert.
- **Acceptance criteria:** A webhook flood does not make search typing lag.
- **Files/crates:** `apps/rigel-desktop/src/panels/inbox/{mod.rs,model.rs}`,
  `apps/rigel-desktop/src/panels/traffic/proxy.rs`.
- **Tests:** model tests for cached search text.
- **Dependencies:** none.
- **Complexity:** S.
- **Closes:** PERF-08.

### P2-07 D-REQ-01 and D-RSP-01
- **Description:** Cache file sizes in the body view and refresh off-thread. Build the "Copy all"
  string off-thread; cache per-line char counts for visible long lines. Update `docs/defects.md`.
- **Acceptance criteria:** No `std::fs::metadata` on the render path; Copy of a 100 MB response
  does not freeze the UI.
- **Files/crates:** `apps/rigel-desktop/src/{widgets/file_pick.rs,panels/request/body.rs,panels/request/body/plan.rs,panels/response/{viewer.rs,mod.rs},json.rs}`,
  `docs/defects.md`.
- **Tests:** unit tests for the caches.
- **Dependencies:** none.
- **Complexity:** S.
- **Closes:** PERF-06, PERF-07.

### P2-08 Persisted history and app network settings for non-HTTP
- **Description:** Persist history per collection (bounded file). Pass app CA bundles and proxy
  (where supported) to realtime (`ws::open_with_ca`), gRPC, Kafka and messaging TLS.
- **Acceptance criteria:** History survives restart. WSS and Kafka work behind a TLS-inspecting
  proxy with the app CA bundle.
- **Files/crates:** `apps/rigel-desktop/src/panels/host.rs`, `crates/rigel-app-core/src/state/history.rs`,
  `apps/rigel-desktop/src/panels/app_settings/prefs.rs`, protocol sessions.
- **Tests:** history persistence test; realtime test with a private CA (exists for CLI).
- **Dependencies:** P2-01 (shared TLS block).
- **Complexity:** M.
- **Closes:** UX-10 (history part), WF-08.

### P2-09 Windows shortcuts and menu
- **Description:** Verify on a Windows laptop. In-window app menu on Windows/Linux. Avoid
  Ctrl+Alt+letter outside macOS or ignore when AltGr is held.
- **Acceptance criteria:** On a German layout, AltGr+Q types "@" in a URL field; the View menu is
  reachable on Windows.
- **Files/crates:** `apps/rigel-desktop/src/{main.rs,actions.rs,chrome.rs}`.
- **Tests:** keymap tests per platform; Windows real-laptop checklist entry.
- **Dependencies:** Windows build.
- **Complexity:** M.
- **Closes:** UX-05.

### P2-10 Security hardening sweep
- **Description:** Host-header check for mock and capture HTTP. Refuse non-loopback `rigel mcp
  --http` without `--allow-remote`; accept `RIGEL_MCP_TOKEN` or a token file. Block link-local and
  metadata addresses for script sends by default; `DenyPrivateAddresses` as a policy toggle.
  Temporary trust store in the safety demo. Redacting `Debug` (or a `Secret<String>` newtype) for
  credential structs.
- **Acceptance criteria:** Each item has a regression test.
- **Files/crates:** `crates/rigel-mock`, `crates/rigel-capture`, `crates/rigel-cli/src/cmd_mcp.rs`,
  `crates/rigel-mcp/src/lib.rs`, `crates/rigel-engine/src/{net/address.rs,single.rs}`,
  `apps/rigel-desktop/src/panels/safety/demo.rs`, `crates/rigel-model`, `crates/rigel-engine/src/auth`.
- **Tests:** Host-header refusal; bind refusal; metadata address refusal; `Debug` redaction tests.
- **Dependencies:** none.
- **Complexity:** M.
- **Closes:** SEC-02, SEC-14, SEC-15, SEC-16, SEC-17.

### P2-11 Database session robustness and limits
- **Description:** MSSQL `execute` through the cancellable path; poison and reconnect after a
  timeout. Reconnect once on connection errors; track transaction state with Commit/Rollback;
  ROLLBACK on cancel. "Load more" via a kept-alive stream or keyset with a ceiling. Ranged Redis
  reads. Fail closed when a tunnel URL cannot be rewritten; default Redis/Mongo ports. Relative
  SQLite paths. Smaller notes from DB-19 (CSV formula escaping, save-to-file export, Mongo
  `maxTimeMS`, plugin drivers in desktop and `pm.db`).
- **Acceptance criteria:** Per item in the listed findings.
- **Files/crates:** `crates/rigel-db/src/{mssql.rs,session.rs,registry.rs,sqlite.rs,config.rs}`,
  `crates/rigel-db-nosql/src/{redis_store.rs,mongo.rs}`, `apps/rigel-desktop/src/panels/database`.
- **Tests:** unit and opt-in live tests per item.
- **Dependencies:** P1-16.
- **Complexity:** L.
- **Closes:** DB-10, DB-12, DB-13, DB-15, DB-16, DB-17, DB-19.

### P2-12 Runner consistency and correctness details
- **Description:** Runner panel as a thin UI over `run_store::run_matrix`; one `parse_data` in the
  engine. `[[extract]]` `required = true`. Non-HTTP items without a synthetic 200; honour
  `timeout_ms` for DB items. Uncatchable Python timeout. Finer exit codes. Per-workspace cookie
  jar.
- **Acceptance criteria:** Same data file behaves the same in CLI, Runner and Runs; extraction
  misses fail when required; a DB item honours `timeout_ms`.
- **Files/crates:** `apps/rigel-desktop/src/panels/runner`, `crates/rigel-engine/src/{run_store.rs,single.rs,protocol.rs,extract.rs}`,
  `crates/rigel-script/src/python/mod.rs`, `crates/rigel-cli/src/json_out.rs`,
  `apps/rigel-desktop/src/panels/cookies/store.rs`.
- **Tests:** per item; Python catch-all loop test.
- **Dependencies:** P1-01.
- **Complexity:** L.
- **Closes:** WF-06, COR-04, COR-05, COR-06, COR-07, COR-11.

### P2-13 Messaging smaller items
- **Description:** Forward NATS connection events; fix the JetStream label (or add a pull
  source); `pubsub:` and `servicebus:` wait sources (non-destructive); offset clamp warning,
  OAUTHBEARER-over-plaintext warning, Ctrl-C commit, cancel-safe SQS deletes, MQTT ack by packet
  id, registry cache cap, off-thread cert load, fixed `client_id` warning.
- **Acceptance criteria:** Per item in the listed findings.
- **Files/crates:** `crates/rigel-messaging`, `crates/rigel-queues`, `crates/rigel-stream`,
  `crates/rigel-cli/src/e2e_messages.rs`, desktop messaging panels.
- **Tests:** per item.
- **Dependencies:** P0-09.
- **Complexity:** M.
- **Closes:** MSG-07, MSG-08, MSG-09, MSG-10.

### P2-14 Documentation drift
- **Description:**
  - README positioning around e2e testing; MCP under "Preview (2.0)"; server marked paused
    (DOC-02, DOC-12).
  - ARCHITECTURE crate table and system overview (DOC-03); crate list in README (DOC-04).
  - REQUIREMENTS status markers generated from or pointed at `features.toml` (DOC-05).
  - ADR index complete; renumber the two extra 0014s; mark 0010 superseded by 0019; amend 0016
    (DOC-01, DOC-09).
  - `features.toml`: delete duplicate ids, add a duplicate check to `feature_report.py`, set
    overclaimed rows to partial, tag paused `srv.*`/`ent.*`/`gui.team-client`/`gui.server-account`/
    `gui.remote-runs`/`gui.schedules`, change the report label (DOC-01, DOC-06, DOC-07).
  - ADR 0019 vs `repos --org` and its backlog rows (DOC-08, owner decision).
  - SECURITY.md: stale gaps 1 and 11, DB section, OpenSSL statement, ADR 0019 reference (DOC-16,
    SEC-20).
  - `docs/desktop.md`, stale numbers, `docs/defects.md` command, undocumented 512 MiB cap
    (DOC-10, DOC-11, DOC-13, DOC-15).
  - Showcase README flags and stale text; `docs/testing.md` cancel claim; `docs/tasks/ui-parity.md`;
    doc test that parses every `rigel run …` line (DOC-17).
  - "Superseded" banner on `docs/PROJECT_AUDIT.md` (DOC-14).
  - **CLAUDE.md** "Read first" server bullet, layout table and audit pointer (DOC-01, DOC-04,
    DOC-14): **needs the owner's approval before editing.**
- **Acceptance criteria:** No document says the server is in 1.0 scope; `feature_report.py` exits
  non-zero on duplicate ids; the doc test passes.
- **Files/crates:** `README.md`, `ARCHITECTURE.md`, `REQUIREMENTS.md`, `CHANGELOG.md`,
  `SECURITY.md`, `CONTRIBUTING.md`, `CLAUDE.md` (with approval), `docs/**`, `examples/showcase/README.md`,
  `scripts/feature_report.py`.
- **Tests:** duplicate-id check; CLI doc-parse test.
- **Dependencies:** owner approval for CLAUDE.md; P1-15 for live evidence on catalog rows.
- **Complexity:** M.
- **Closes:** DOC-01 to DOC-17, SEC-20.

---

## P3: valuable enhancements from competitive gaps

### P3-01 Consumer-lag and wait-for-message assertions
- **Description:** Assertions such as "group `orders-svc` reached lag 0 within 10 s" and "a message
  with key X reached partition N"; consume filters in the same expression language as other
  assertions.
- **Acceptance criteria:** A collection step can wait for lag 0 without sleeping.
- **Files/crates:** `crates/rigel-stream`, script host (`pm.messages`), shared run library.
- **Tests:** opt-in Kafka tests; unit tests on lag computation.
- **Dependencies:** P1-01.
- **Complexity:** M.
- **Closes:** COMP-01, COMP-04.

### P3-02 Schema Registry in the desktop
- **Description:** Registry auth, decode on view, schema-encoded produce in the Kafka tab.
- **Acceptance criteria:** Avro and Protobuf messages show decoded in the desktop.
- **Files/crates:** `apps/rigel-desktop/src/panels/protocols/kafka`, `crates/rigel-stream/src/registry.rs`.
- **Tests:** wiremock registry tests; testenv registry (P1-15).
- **Dependencies:** P2-01.
- **Complexity:** M.
- **Closes:** COMP-02.

### P3-03 MSK IAM via AWS profiles and SSO
- **Description:** Reuse `rigel_queues::aws` credential loading in MSK IAM with refresh per
  token; MSK IAM, client cert and registry fields in the Kafka form.
- **Acceptance criteria:** MSK IAM works with `AWS_PROFILE` and refreshed credentials.
- **Files/crates:** `crates/rigel-stream/src/msk_iam.rs`, `crates/rigel-queues/src/aws.rs`,
  `apps/rigel-desktop/src/panels/protocols/kafka/model.rs`.
- **Tests:** unit tests with a fake credentials file.
- **Dependencies:** P2-01.
- **Complexity:** M.
- **Closes:** MSG-06, COMP-03.

### P3-04 MQTT topic tree and retained setup/teardown
- **Description:** Topic tree with activity; assert on retained state; clear retained topics in
  setup and teardown; last-vs-previous diff.
- **Acceptance criteria:** A test can clear and assert retained messages.
- **Files/crates:** `crates/rigel-messaging/src/mqtt.rs`, desktop messaging panel.
- **Tests:** testenv mosquitto tests.
- **Dependencies:** P1-08.
- **Complexity:** M.
- **Closes:** COMP-05.

### P3-05 Binary decoders and Redis command capture
- **Description:** MessagePack, Protobuf and HEX formatters before asserting; optional Redis
  MONITOR capture during a step.
- **Acceptance criteria:** A MessagePack cache value can be asserted as JSON.
- **Files/crates:** `crates/rigel-script`, `crates/rigel-db-nosql`, desktop log pane.
- **Tests:** decoder unit tests with fixed vectors.
- **Dependencies:** none.
- **Complexity:** M.
- **Closes:** COMP-06, COMP-07.

### P3-06 DB before/after snapshots
- **Description:** Snapshot a query result before and after a step and assert on the diff ("one
  row inserted into `orders`").
- **Acceptance criteria:** `pm.db` (or a step option) exposes a diff with inserted, deleted and
  changed rows.
- **Files/crates:** `crates/rigel-script`, shared run library, `crates/rigel-db`.
- **Tests:** SQLite-based tests in CI.
- **Dependencies:** P1-01.
- **Complexity:** M.
- **Closes:** COMP-08.

### P3-07 CI templates for GitLab, Jenkins and Azure
- **Description:** Snippets with trust set explicitly and `-r junit`; fix GitHub Action word
  splitting of `args`; upload JUnit/HTML artifacts.
- **Acceptance criteria:** Each template runs the showcase in its CI system.
- **Files/crates:** `integrations/`, `docs/`.
- **Tests:** doc-parse test (P2-14) covers commands.
- **Dependencies:** P1-04.
- **Complexity:** S.
- **Closes:** COMP-10.

### P3-08 `pm.execution.location` / `runRequest` and keybinding overrides
- **Description:** Add `pm.execution.location` (folder chain) and `runRequest(path)` via the host;
  warn on unresolved `setNextRequest`. Wire `rigel_app_core::state::keymap` with a
  `keybindings.toml` (or delete the module).
- **Acceptance criteria:** Postman v11 scripts using these APIs run; users can rebind a shortcut.
- **Files/crates:** `crates/rigel-script/src/prelude.js`, `crates/rigel-engine/src/runner.rs`,
  `crates/rigel-app-core/src/state/keymap.rs`, `apps/rigel-desktop/src/actions.rs`.
- **Tests:** script tests; keymap override tests.
- **Dependencies:** none.
- **Complexity:** M.
- **Closes:** COR-12, COMP-11, COMP-12, UX-10 (keymap part).

### P3-09 Shallow NoSQL schema browsing and connection import
- **Description:** Paginated SCAN with MATCH, TYPE/TTL; Mongo indexes and sampled fields; Dynamo
  `DescribeTable`; type-aware `pm.db.get` for Redis. Import connection definitions from DBeaver,
  DbGate or Kafbat files.
- **Acceptance criteria:** Redis tree pages beyond 200 keys; a DBeaver connection file imports.
- **Files/crates:** `crates/rigel-db-nosql`, `crates/rigel-import`, desktop DB panel.
- **Tests:** fake RESP server tests; importer fixtures.
- **Dependencies:** P2-01 for import.
- **Complexity:** M.
- **Closes:** DB-18, COMP-09.

---

## P4: future or owner-deferred

### P4-01 Server and enterprise
- **Description:** Resume only by owner decision (ADR 0019). Open defects D-SRV-01 and D-AUD-01
  stay in `docs/defects.md`.
- **Closes:** none now.
- **Complexity:** XL.

### P4-02 AI/MCP (release 2.0)
- **Description:** Per ADR 0016, including MCP server parity with Kafbat and Restura, and the
  D-OBS-01 GUI replay view.
- **Closes:** COMP-13 (when resumed).
- **Complexity:** XL.

### P4-03 Plugin publisher signatures
- **Description:** Ed25519 signatures over manifest and wasm with pinned publisher keys; refuse
  private IPs for plugin HTTP unless granted.
- **Dependencies:** key-distribution ADR.
- **Tests:** signature valid, invalid, missing.
- **Complexity:** M.
- **Closes:** SEC-13.

### P4-04 HTTP response streaming
- **Description:** Streaming view for `text/event-stream`/NDJSON in the HTTP tab; optionally a
  lower desktop body cap.
- **Tests:** streaming body tests with wiremock.
- **Complexity:** L.
- **Closes:** PERF-10.

### P4-05 Screen-reader support
- **Description:** Adopt gpui accessibility when upstream provides it.
- **Dependencies:** gpui upgrade.
- **Complexity:** L.
- **Closes:** UX-11 (screen-reader part).

---

## Finding coverage

Every finding ID in `PRODUCT_AUDIT.md` maps to a task:

| Finding group | Tasks |
|---|---|
| SEC-01, SEC-03, SEC-05, SEC-07, DB-01 | P0-01 to P0-05 (done) |
| SEC-02, SEC-14, SEC-15, SEC-16, SEC-17 | P2-10 |
| SEC-04 | P1-17 |
| SEC-06 | P1-01 |
| SEC-08, SEC-18 | P0-06 |
| SEC-09 | P0-10 |
| SEC-10, SEC-11 | P0-11 |
| SEC-12 | P1-12 |
| SEC-13 | P4-03 |
| SEC-19 | P2-01 |
| SEC-20 | P2-14 |
| DB-02 | P0-07 |
| DB-03 | P1-05 |
| DB-04 | P0-08 |
| DB-05, DB-06 | P0-12 |
| DB-07 | P0-13 |
| DB-08 | P1-09 |
| DB-09 | P1-10 |
| DB-10, DB-12, DB-13, DB-15, DB-16, DB-17, DB-19 | P2-11 |
| DB-11 | P1-16 (default), P2-01 (form) |
| DB-14 | P1-16 |
| DB-18 | P3-09 |
| MSG-01 | P0-09 |
| MSG-02 | P1-05 |
| MSG-03 | P1-08 |
| MSG-04, MSG-05 | P1-17 |
| MSG-06 | P3-03 |
| MSG-07 to MSG-10 | P2-13 |
| MSG-11 | P1-14 |
| WF-01, WF-02, WF-05, WF-09 | P1-01 |
| WF-03 | P1-03 |
| WF-04 | P1-02 |
| WF-06 | P2-12 |
| WF-07 | P1-06 |
| WF-08 | P2-08 |
| WF-10 | P1-15 |
| COR-01 | P0-14, P1-02 |
| COR-02 | P1-04 |
| COR-03 | P1-13 |
| COR-04 to COR-07, COR-11 | P2-12 |
| COR-08 | P1-11 |
| COR-09, COR-10 | P1-12 |
| COR-12 | P3-08 |
| UX-01, UX-02, UX-12 | P2-01 |
| UX-03 | P2-02 |
| UX-04, UX-06, UX-07 | P2-03 |
| UX-05 | P2-09 |
| UX-08, UX-09 | P2-04 |
| UX-10 | P2-08 (history), P3-08 (keymap) |
| UX-11 | P2-04 (keyboard, contrast), P4-05 (screen reader) |
| PERF-01, PERF-02 | P1-07 |
| PERF-03, PERF-04, PERF-05, PERF-09 | P2-05 |
| PERF-06, PERF-07 | P2-07 |
| PERF-08 | P2-06 |
| PERF-10 | P4-04 |
| DOC-01 to DOC-17 | P2-14 |
| COMP-01, COMP-04 | P3-01 |
| COMP-02 | P3-02 |
| COMP-03 | P3-03 |
| COMP-05 | P3-04 |
| COMP-06, COMP-07 | P3-05 |
| COMP-08 | P3-06 |
| COMP-09 | P3-09 |
| COMP-10 | P3-07 |
| COMP-11, COMP-12 | P3-08 |
| COMP-13 | P4-02 |
