# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Code generation targets for Python `httpx` (`python-httpx`) and Elixir `Req` (`elixir-req`).

### Fixed
- `rigel kafka` and the desktop Kafka panel try every address `localhost` resolves to, and
  connection errors name the addresses that failed.
- Desktop updates no longer look stuck at 100%: verifying and preparing the download are shown
  as their own steps. On Windows the ready screen says to reopen Rigel after the installer.

## [1.0.0-rc.2] - 2026-12-29

### Added
- **Kubernetes** (ADR 0050): `rigel k8s` and a desktop window. Kubeconfig profiles kept outside
  the project, contexts and namespaces, pods, deployments, services, events, logs with grep,
  exec, shell (command line), port-forward, rolling restart, scale and delete pod. Profiles are
  read-only until exec or changes are turned on. See `docs/cli.md`.
- Library only (no command or screen yet): bounded search, peek, explain, diff and correlation
  helpers for Kafka, messaging, queues, databases, logs, object storage and stored runs.

### Fixed
- Secret redaction removes a whole private key block, not only its `BEGIN` line, so saved run
  responses, logs and exports no longer keep the body of a key that was never declared as a secret.

### Security
- Updated `zbus` and `zvariant` (RUSTSEC-2026-0724, -0740, -0741).

## [1.0.0-rc.1] - 2026-12-18

The first release candidate for 1.0. From here only fixes go in before 1.0.0.

### Added
- Desktop: **Requirements** is one click away: a button on the left rail (below Runs), View >
  Requirements & Traceability in the macOS menu bar, and Cmd/Ctrl+Alt+V. Before, it was only
  in the project tree's right-click menu and the command palette.
- Desktop: **Export PDF** on a protocol run's evidence (next to Verify) writes `report.pdf`
  into the evidence folder through its change history (ADR 0045) and opens it.
- Desktop: **Agent Activity** panel: a live list of the MCP tool calls agents make, filtered by
  assistant, decision (allow, deny, confirm), errors and text; Open jumps to the request, Copy
  gives a secret-masked summary to paste back to the agent.
- Runs: **cross-service run diff** (status, assertion flips, database/Kafka/Redis/message steps,
  published evidence, latency regressions) in Run Compare, and **Copy Failure Packet for
  Agent**: a compact, secret-masked Markdown summary of what failed.
- CLI: **`rigel record --out <dir>`** runs a local proxy and writes the traffic as a clean,
  numbered flow of `.req.toml` files: the base URL as `{{base_url}}`, credentials as `{{var}}`
  placeholders (no secret is written), reused IDs and tokens chained between steps, and
  starter tests. The proxy hint is printed for sh, PowerShell and cmd.
- MCP: **tool profiles** (ADR 0049): `rigel mcp --profile core|validation|all`
  (or `RIGEL_MCP_PROFILE`). `core` (17 tools) keeps an agent's context small; `validation`
  adds the GxP/SOX tools; `all` has every tool. The desktop Connect button and the install
  scripts register `--profile all`; an entry on `core` shows "Connected (core tools only)".
- MCP: **`verify_change`** maps changed files or keywords to the saved requests, SQL, topics
  and services they touch and runs only those, through the same policy and approval guards.
- MCP: the server reports itself as `rigel` with Rigel's version; user-level installs for
  GUI assistants (Cursor, VS Code, Antigravity) use the absolute path of `rigel`.
- Performance: binary-size and CLI start-up budgets (`scripts/bench-binary.sh --check`,
  `docs/perf/budgets.toml`).

### Changed
- MCP: bare `rigel mcp` now serves the `core` profile. A hand-written config that needs the
  validation tools adds `--profile validation` (or `all`).

### Security
- MCP: a token URL the governance policy forbids is refused before the agent policy asks you
  to approve the request (RIGEL-AUDIT-101 follow-up). The policy docs say that the governance
  policy applies to every agent tool that sends or connects.
- Run diff and failure packets mask URL credentials, sensitive query parameters, credential
  headers, tokens and published or credential JSON paths before anything is copied.

## [0.9.0-beta.5] - 2026-12-17

### Added
- Auth: OAuth 2.0 with a certificate or private key instead of a client secret (ADR 0044).
  `client_auth = "private_key_jwt"` and `grant = "jwt_bearer"` (RFC 7523) sign a fresh
  5-minute assertion (RS256, PS256 or ES256) from a PKCS#12 or PEM key held in a secret
  variable (`client_key_var`, `client_key_password_var`; optional `assertion_audience`,
  `assertion_alg`, `subject`). Entra ID gets `x5t` / `x5t#S256`. Results and protocol
  evidence record the identity (client id, key thumbprint, scope), never the key or token.
  The desktop OAuth 2.0 editor offers the choice; `rigel services` oidc verifies assertions
  offline.
- Validation: PDF evidence reports (ADR 0045). `rigel protocol report <evidence>
  [--template reports/<name>.typ] [--pdf] [--pdfa]` and the MCP tool `render_report` render a
  deterministic PDF with an embedded Typst engine and add it through the evidence change
  history; project templates under `reports/` are part of the freeze digest. Scripts hand
  findings to the report with `rigel.evidence.publish(key, value)` (JavaScript and Python).
- Scripts: Python scripts may import an audited set of pure-computation standard modules
  (ADR 0046): `re`, `string`, `textwrap`, `difflib`, `unicodedata`, `hashlib`, `hmac`,
  `base64`, `binascii`, `datetime`, `math`, `statistics`, `decimal`, `fractions`,
  `itertools`, `functools`, `collections`, `operator`, `csv`, `urllib.parse`, `io`
  (`StringIO`/`BytesIO`) and `time` (clock reads only). Still no files, processes, sockets or
  `random`. `rigel validate` reports any other import and any `open(` before a run.
- Policy: reads sent as POST (ADR 0047). Under `read_only`, GraphQL queries and SQL `SELECT`s
  sent to Databricks, Snowflake, Athena and Redshift statement APIs count as reads, and a
  reviewed `[[read_requests]]` entry can mark any other POST endpoint as a read. Classifiers
  fail closed; `rigel policy check` / `explain` and the audit log say why a send counted as a
  read.
- MCP: agent parity for validation protocols (ADR 0048). `create_project` can create a named
  folder below the home folder after the user confirms; `create_cross_test` steps take
  `params` and `auth`; folders declare `[[fixtures]]` (a fresh `rigel mock` or `rigel
  services` instance per run) with the tools `start_fixtures`, `reset_fixtures` and
  `stop_fixtures`; `rigel prove --folder`; a reference scenario in `examples/agent-parity/`.
- Secret scanner: short paging cursors (`continuationToken`, `nextPageToken`, ...) are judged
  by their value, and a person can record reviewed false positives in `not-secret.toml`
  (agents cannot write it; `validate` lists every entry).

### Changed
- Under an org or team `read_only` policy, GraphQL queries and classified SQL `SELECT`s are
  now allowed without any extra configuration (before, every POST was refused).
- Scripts: `rigel.expect(x).to.match(...)` and mail `code(pattern)` use real regular
  expressions when a Python script loads `re` (before, a substring match).

### Security
- MCP: every agent tool that sends a request applies the governance policy, not only
  `run_protocol` (RIGEL-AUDIT-101): `run`, `run_collection`, `run_request`, `send_request`
  and `test_connection` check requests, token URLs, redirects, TLS settings and the dialed
  address through the same guards as `rigel run`.
- Python sandbox: every module the sandbox loads is audited (real `sys` replaced by the
  stub, unaudited modules closed, loaders cleared); tests walk everything reachable from each
  module for an escape. The threat model in `SECURITY.md` is updated.
- Reads over POST: a JSON body that repeats a key is never a read (a server may act on the
  other copy); a GraphQL body counts as a read only as `application/json` (when a Content-Type
  is sent) and without `extensions.persistedQuery`.
- OAuth 2.0 assertions: a PEM or PKCS#12 bundle whose certificate is not the private key's is
  refused, so `x5t` and the evidence thumbprint always name the signing key.
- Reports: the MCP tool `render_report` accepts only `.typ` templates under `reports/`; a
  render is limited to 120 seconds.
- Dependencies: wasmtime 51.0.2 (RUSTSEC-2026-0691, -0692, -0693). quick-xml 0.38 via typst's
  bibliography support (RUSTSEC-2026-0194, -0195) has no fixed release upstream; it parses only
  CSL styles that reviewed report templates name (documented exception in `deny.toml`).

## [0.9.0-beta.4] - 2026-12-16

### Fixed
- Desktop: no more crash ("min > max, or either was NaN") when the editor or response viewer
  is shorter than 28 px or has no content size yet (#26, #29). Scroll thumb sizing is one
  shared, panic-free helper.
- Desktop: in the body editor and response viewer a sideways wheel or trackpad swipe now
  scrolls only sideways instead of also moving the text up or down, and the scroll is no
  longer passed on to the parent (#27).
- Scripts: a script that uses ES `import` (for example `import random from "random"`) or `require()`s a library that is not bundled now fails with a message that says ES `import` is not supported, lists the libraries `require()` accepts and points to `Math.random()`, `rigel.faker` and the `{{$randomInt}}` / `{{$guid}}` variables (issue #28).

### Changed
- Dependencies: quick-xml 0.42, sha2 0.11, base64 0.23, serde-saphyr 2, rustls, tokio, tonic,
  rmcp and other minor and patch updates. The gRPC `--insecure` verifier now uses the
  aws-lc-rs crypto provider, the same one as the rest of the TLS stack.
- CI: updated GitHub Actions (checkout 7, upload-artifact 7, download-artifact 8,
  attest-build-provenance 4). The Rust toolchain pin of the MSRV job stays at 1.97.

## [0.9.0-beta.3] - 2026-12-14

### Added
- Scripts: a global `rigel`, Rigel's own name for the scripting API. It is the same object as
  `pm` (`rigel === pm` in JavaScript, `rigel is pm` in Python), so `rigel.test`,
  `rigel.expect`, `rigel.response`, `rigel.db`, ... work everywhere `pm.*` does, and one script
  can use both. `pm` stays, unchanged, so imported Postman scripts keep running (the differences from Postman are
  listed in `docs/file-format.md`).
  `rigel.send`, `rigel.setVar` and `rigel.getVar` reach the code-first client (still also at
  `pm.rigel` / `rigel.rigel`); in `rigel test` files `rigel.request(...)` stays callable.

### Changed
- Rigel now writes `rigel.` in what it generates (MCP `create_cross_test`, `rigel spec
  gen-tests`, `rigel new` examples and templates, desktop snippets, completions and the no-code
  assertion builder) and in its docs and examples. Scripts that use `pm.` keep working, and the
  assertion builder still reads blocks it wrote with `pm.`.
- Export to Postman writes `rigel.` as `pm.` (outside strings and comments), so exported
  scripts run in Postman. Import keeps `pm.` as written.
- MCP: the approval check before a run also recognises `rigel.db`, `rigel.redis`,
  `rigel.messages`, `rigel.sendRequest` and the code-first `rigel.send` / `rigel.request`;
  summaries, coverage and `prove` read `rigel.test` / `rigel.expect` like the `pm.` forms.

### Security (pre-1.0 audit)
- Policy host rules now apply to desktop Runs/Runner/Load, the Database window, messaging,
  Kafka and cloud-queue panels, connection tests, GraphQL schema fetches and OAuth token
  requests; database and messaging checks use the host the driver or client really dials.
- Trust: `rigel new` and the app trust only what they create; ad-hoc sends and `rigel test
  auth` in untrusted collections ignore collection network settings.
- MCP: no credentials on cross-origin redirects; project `agent-policy.toml` is read;
  `--http` tokens must be at least 32 characters.
- Validation evidence: verify detects deleted files and reports dry run and verdict; steps
  without checks fail; incomplete runs exit 1; evidence records build, executable, targets.
- Secret masking covers encoded forms everywhere; Python import machinery closed; MySQL
  `--` comment rule fixed; SSH tunnels refuse bypassing connection strings; install script
  runs only when fully downloaded. Details: `docs/audits/1.0/findings.md`.
- Policy: `rigel db`, `rigel grpc`, `rigel ws` and `rigel sse` check the policy before they
  connect, with rules scoped to the environment and collection; the desktop checks gRPC,
  WebSocket, Socket.IO, SSE and GraphQL subscriptions too. URL connections are judged by
  their own scheme (`wss://host:443/`), brokers and databases as `tcp://host:port/`.
- Desktop Kafka: host rules are judged against the configured brokers, not only the address
  they resolve to.
- MCP and evidence wording: secret masking is described as best effort, and a signed manual
  step reads "name as typed; not an electronic signature".

### Known issues
- Desktop: after a collection folder is copied by hand into another project's folder, that
  project may not open from the project menu on some machines. Removing the copied folder
  restores it. Under investigation.

### Changed (breaking)
- MCP: every data-changing action an agent starts (HTTP methods other than GET/HEAD/OPTIONS,
  database writes, message publishes, e-mail, gRPC and WebSocket sends) asks the user in the
  chat first (MCP elicitation). A client that cannot ask is refused unless the server was
  started with `--allow-agent-writes`, which a person sets in the MCP config. In a
  production environment Rigel asks every time, even with that flag.
- MCP: `rigel mcp --http` listens only on a loopback address; pass `--allow-remote` to listen
  elsewhere.

### Added
- `rigel mcp install --client claude|vscode|gemini|cursor|codex|copilot|antigravity|generic`
  prints or writes (`--write`) the config for each client, with `--trust` and
  `--allow-agent-writes`. The entry has no absolute paths, so it can be committed.
- `rigel mcp` with no path finds the project from the current folder like git; with none it
  starts without a project and offers `create_project`. `--trust-project` trusts the project
  it found.
- MCP tools: `send_request` (one unsaved request), `delete_item`, `set_env_var`,
  `set_folder_order`, and not-equals assertions and unique step names in `create_cross_test`.
- Validation protocols (GxP / SOX, ADR 0041): requirements, linked automated and manual test
  cases with IQ/OQ/PQ phases, traceability, protocol runs that write a hashed evidence folder,
  `rigel protocol sign-step` (records a manual step with the tester's name as typed; not an
  electronic signature), `verify` and `freeze` (a git tag recorded in the evidence). The
  same backend runs in the desktop (Requirements screen, Freeze button, evidence viewer), the
  CLI and MCP (`validation_guide`, `list_requirements`, `add_requirement`,
  `update_requirement`, `create_test_case`, `traceability`, `run_protocol`, `protocol_status`,
  `verify_evidence`). Guide: `docs/validation.md`.
- The MCP audit log records the client name, version and a per-connection session id from the
  handshake.
- Desktop: errors in editors are underlined in red. The Python prelude is compiled once per
  process, so Python scripts start faster.
- User guide site (mdBook) published with GitHub Pages.
- Windows: `rigel.exe` and `rigel-desktop.exe` carry version information (product, version,
  publisher) and the desktop program shows the Rigel icon in Explorer.
- Release: Windows builds are signed through SignPath (free for open source) once the project
  is approved and `SIGNPATH_API_TOKEN` is set; until then they stay unsigned. Code signing
  policy: `docs/code-signing-policy.md`.

### Fixed
- Windows and Linux: on first launch the window fits the screen (at most 90% of it, centered).
  A fixed 1360x860 window started above the top of smaller screens (a laptop at 150%
  scaling), which hid the title bar and the minimize, maximize and close buttons.
- Linux: Rigel draws its own title bar and window buttons, and the window edges resize it.
  GNOME on Wayland (Ubuntu, Red Hat) draws no frame for apps, so the window had none.
- Light theme: control borders at 3:1 contrast and a sidebar, tab strip and hover color that
  stand apart from the white content; inputs and cards no longer blend into one white sheet.
- Windows: the desktop app is a GUI program, so starting it from the Start menu no longer opens
  a terminal window next to it (closing that terminal also closed Rigel).
- Desktop: no longer crashes when it draws an empty field whose placeholder has more than one
  line (vendored gpui-component, patch 6).
- Desktop: an empty project name says "Give the project a name."; a pinned tab's method badge
  no longer wraps; a tab's tooltip no longer covers its menu; the missing-value check before a
  run ignores `{{names}}` in a request's docs and saved examples.
- MCP: `set_env_var` checks its input, not-equals assertions fail safe, and items an agent
  creates are appended in the desktop's order.

### Security
- MCP trust: home-folder and filesystem-root projects are never trusted, discovery never walks
  into or above the home folder, symlinks are refused, and tools are always listed.
- Agent writes: the approval is a scope enforced on every send (approved method and host pairs
  and counts, publishes and database writes only when approved); method-override headers count
  as the method; a write never follows a redirect to another origin; `send_request` only goes
  to hosts the project already used or an `allowed_hosts` policy lists.

## [0.9.0-beta.2] - 2026-12-10

### Changed (breaking)
- Projects: variables live only in environments, one project is one app and one git repo with
  `collections/`, `environments/` and `connections/` (ADR 0030). The beta.1 layout is not read;
  re-import. `--global-var` is removed: use `--env-var`.
- Connections belong to the project and have one set of values; the `[env.<name>]` sections and
  the Default/environment tabs are gone, and a file that still has one is refused. Environment
  variables are plain `key = value` (choices and Multi removed). Connections live in the left
  sidebar, grouped by kind, with test buttons, and are tested again when the environment
  changes (ADR 0038).
- The desktop app has no git screens (no commit, compare revisions or pull requests); use your
  own git tools (ADR 0030). The `rigel git` CLI commands remain.
- Secrets are stored in one encrypted vault file per project under one master key (one keychain
  item; DPAPI on Windows), so macOS asks for the keychain password at most once per session
  instead of once per secret (ADR 0037). Secrets saved by earlier builds are not migrated: enter
  them once again. You may delete the old per-secret items (Keychain Access, kind "application
  password", service `dev.rigel.Rigel`); keep the one named `Rigel Safe Storage` (account
  `Rigel`), which is the master key. A vault Rigel cannot open is never overwritten:
  `rigel secrets reset` sets it aside so you can start over. New: `rigel secrets set` and `rigel secrets delete`.
- `rigel run` exits 1 when the workspace is untrusted and its scripts were skipped (no tests
  ran). Pass `--trust` or set `RIGEL_TRUST=1` in CI; the GitHub Action has a `trust` input.
- Database, storage, log and trace secrets named by `password_var` / `*_var` are read from the
  environment only as `RIGEL_SECRET_<NAME>`; a bare `<NAME>` (for example `PG_PASSWORD`) is no
  longer read, so a collection file cannot name an unrelated process variable.
- A `{{variable}}` inside the SQL of a `kind = "db"` item is refused; pass values through
  `params` with a placeholder. NoSQL (JSON) statements insert values as escaped JSON strings.
- `rigel run` applies a 5 minute request timeout when none is set (`--timeout-request 0` turns
  it off). Ctrl-C stops after the current request (teardown and reports still run); a second
  Ctrl-C exits 130.
- `rigel db query` and `rigel db schema` refuse an untrusted collection; pass `--trust` or set
  `RIGEL_TRUST=1`. `[ssh]` user and host values that start with `-`, contain spaces or `@` are
  refused.
- MongoDB `update` and `delete` with an empty (or missing) `filter` are refused unless the
  arguments include `"all": true`.

### Fixed
- Run on database items, the connection a database query uses, saving connections and literal
  script blocks keeping their text, `runOnly` mail filters under `--capture`, `allow_hosts` in
  load profiles, one run id per `rigel run`, load profile errors shown, renaming a request
  renames its file, files outside the collection can be sent, and the other fixes listed in
  `docs/release/0.9.0-beta.2.md`.

### Security
- Mock server reads example `body_file`s only from inside the collection.
- Code-first test files are refused in restricted (untrusted) workspaces, in the desktop too.
- Plain `secret = true` variable values are masked in console output and every report.
- A trusted collection's `[network]` settings no longer stay on the desktop's shared HTTP client.
- Desktop: a production confirmation covers one run; fixtures honour `allow_writes`; watching an
  AMQP queue no longer consumes its messages; the Redis console refuses what the driver refuses.
- SQL read-only checks: SQL Server `DENY`/`DBCC`/`OPENQUERY`/`xp_`, Postgres `set_config()` and
  other side-effect functions, MySQL `/*! */` executable comments. Redis `EVAL`/`FCALL`/`FUNCTION`
  and server administration commands are never allowed.
- A Kafka profile's `tls.insecure_skip_verify` needs `rigel kafka --insecure`; desktop WebSocket
  and gRPC items from an untrusted workspace no longer connect with certificate checks off.

### Added
- HTTP/3 over QUIC (quinn and h3): force it per request, or let Auto upgrade through `Alt-Svc`
  when no proxy is used; `rigel run --http3` (ADR 0039).
- Email request kind, `smtp` connection and `pm.mail.send`, with a hand-written SMTP client;
  testing an SMTP connection sends no mail (ADR 0040).
- Kafka and Redis testing: header and regex message matching, expect-none, Redis consumer
  groups, `pm.redis`, per-environment `[hosts]` aliases, a what-happened timeline, Watch from
  now and a Redis key list with changes.
- Autosave of edited requests after a 2 second pause (never over a change made outside Rigel),
  remembered window size and position, resizable sheets, hidden folders shown with an eye button,
  pooled database connections, Run on database items, Kafka publish on Kafka connections,
  Python syntax highlighting, `rigel validate`, test summaries, `prove` and service coverage.
- End-to-end integrations (JavaScript and Python): `pm.storage` (S3, MinIO, R2, GCS), `pm.logs` (Loki,
  Elasticsearch, OpenSearch), `pm.traces` (Jaeger, Tempo) with `--correlate` (`traceparent`, `x-rigel-run-id`),
  and `pm.browser` (Chrome, Chromium or Edge over CDP, opt-in per collection). New `rigel-integrations` crate,
  docs in `docs/storage.md`, `docs/observability.md`, `docs/browser.md`.
- End-to-end assertions: `pm.db` (SQL and NoSQL), `pm.messages.waitFor` (Kafka, SQS, Redis, MQTT, AMQP, NATS)
  and a combined timeline of database, message, mail and probe steps in the JSON, HTML and JUnit reports.
- Request engine: all HTTP methods and body modes, cookies, redirects, proxies, custom CAs,
  mTLS, HTTP/2 and per-phase timing.
- Authentication: Basic, Bearer, API key, Digest, OAuth 1.0, OAuth 2.0 (all grants, PKCE,
  device code), JWT, AWS SigV4, NTLM, Hawk, Akamai EdgeGrid and ASAP.
- Sandboxed JavaScript scripting with Postman's `pm.*` API, `pm.sendRequest` and bundled libraries.
- Collection runner with data files, iterations and JUnit/JSON reports.
- Import from Postman, OpenAPI/Swagger, HAR, Insomnia, Bruno and cURL; export to Postman and HAR.
- Code generation for 22 languages and clients.
- gRPC, WebSocket, SSE, Socket.IO, GraphQL subscription and Kafka clients.
- Request-level git commands in the CLI (`rigel git`: status, diff, pull, merge, pull requests).
- MCP server for AI agents with policies, secret masking and an audit trail.
- Team server code (`crates/rigel-server`: orgs, RBAC, API tokens, OIDC SSO, hash-chained audit
  log). Not shipped: the release has no server package, the server is paused and out of 1.0
  scope (ADR 0019), and `main`'s version should not be deployed.
- Desktop app (gpui) with light and dark themes, command palette and session restore.
