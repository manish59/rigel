# Rigel: project summary

As of 2026-12-06 (main at `c3acfa4`, version 0.9.0-beta.2 not yet tagged). The full feature
list at the end is generated from `docs/features.toml`, the catalog the project tracks
progress in, so nothing there is left out.

## 1. What Rigel is

Rigel is a fast, native, fully open-source (Apache-2.0) API client: a Postman alternative
written in Rust. Its focus is **end-to-end testing of full-stack apps**: one tool that sends
requests, checks what the app does in its database, queues, storage, logs and email, and runs
the same tests from a desktop app, the CLI and CI.

**Product rules** (`REQUIREMENTS.md` → Product focus):
- Testing first.
- Integrate, don't rebuild (git, secret managers, CI and trackers are used, not rewritten).
- Capture what the app sends out (email, webhooks, messages).
- Fast and native (no Electron).
- Safe by default (production guard, secrets never in files).
- Fully open source, no paid edition.
- One engine for visual and code-first tests.
- Desktop first, with a lean baseline. AI/MCP features are planned for 2.0.

**Audience:** developers and QA testing their own apps; most beta testers use Windows, so
Windows is release-blocking. Budget: zero (free signing via SignPath for Windows, no paid
Apple account; terminal one-liner installs).

## 2. How it is built

- **Language/UI:** Rust; desktop UI on gpui (`apps/rigel-desktop`); scripting via QuickJS
  (JavaScript, `pm.*` compatible with Postman) and RustPython (Python).
- **Size:** 31 library crates + the desktop app, about 3,300 automated tests, 780 commits
  since 2026-12-02.
- **Files on disk:** plain TOML, one small file per request, git-friendly.

| Crate | Purpose |
|---|---|
| rigel-model | Data model and on-disk format: projects, collections, requests, environments, connections, load profiles |
| rigel-engine | Variables and templating, HTTP, every auth scheme, the collection runner, load testing, reports, run history |
| rigel-script | Sandboxed JavaScript and Python scripting (`pm.*`, `pm.faker`, assertions) |
| rigel-cli | The `rigel` binary: run, send, test, load, mock, import, export, env, db, scan, … |
| rigel-import | Importers (Postman, Insomnia, Bruno, cURL, OpenAPI, RAML, HAR, GraphQL SDL, …) and exporters |
| rigel-codegen | Code snippets from a request (many languages) |
| rigel-workspace | Fast open: parallel loader, sidebar index, session restore, scaffold and starter templates |
| rigel-app-core | Framework-independent desktop app logic |
| rigel-secrets | OS keychain storage per project, external references (Vault, AWS, Azure, GCP, env) |
| rigel-secretscan | Secret scanner with redacted findings (`rigel scan secrets`) |
| rigel-policy | Governance policies shared by the CLI, MCP, runners and desktop |
| rigel-db | SQL databases (Postgres, MySQL, SQLite, SQL Server) with read-only and production guards |
| rigel-db-nosql | MongoDB, Redis as a store, DynamoDB |
| rigel-hubs | `pm.db` and `pm.messages` backends for scripts |
| rigel-integrations | `pm.storage` (S3), `pm.logs` (Loki, Elasticsearch/OpenSearch), `pm.traces` (Jaeger, Tempo), `pm.browser` |
| rigel-capture | Capture servers for e2e tests (SMTP inbox, webhooks) |
| rigel-messaging | MQTT, AMQP (RabbitMQ), NATS/JetStream |
| rigel-stream | Kafka |
| rigel-queues | Redis pub/sub and streams, SQS, SNS, Google Pub/Sub, Azure Service Bus |
| rigel-realtime | WebSocket, SSE, Socket.IO, GraphQL subscriptions |
| rigel-grpc | Dynamic gRPC (reflection or `.proto`) |
| rigel-spec | OpenAPI/Swagger model, validation, contract tests, test generation, docs |
| rigel-mock | Mock server from saved examples or a spec, record/replay |
| rigel-plugin | WASM plugin system |
| rigel-diag | Problem reports and crash reports |
| rigel-update | Signed self-update |
| rigel-vcs | Git and GitHub integration (in-app git screens are scheduled for removal, ADR 0030) |
| rigel-mcp | MCP server for AI agents (2.0 scope) |
| rigel-server, rigel-runner | Team server and private runner (paused, ADR 0019) |
| rigel-testkit | Local fixture servers for tests |

## 3. The project model (ADR 0030, merged 2026-12-05)

```
shop/                                ← project = one app = one git repo
  rigel-project.toml                 ← name, id, selected environment
  environments/                      ← the only place for variables
    local.toml  staging.toml  prod.toml
    .local/                          ← personal values, git-ignored
  connections/                       ← databases, messaging, storage, observability
  collections/
    orders/  payments/  products/    ← one collection per service, request files only
```

- One environment picker switches every collection and connection of the project; the choice
  is saved. There is always a selected environment.
- Variable lookup: run values (set by scripts or extract, never saved) → test data rows
  (CSV/JSON) → selected environment. Collection variables and globals were removed;
  `pm.collectionVariables` / `pm.globals` remain as aliases for imported Postman scripts.
- Environment editor: one grid of keys × environments; Duplicate with *keys only* (hints),
  *keys and values* or *empty*; secrets and production never copied; keys added, renamed
  (with a preview of the request files that change) and deleted in every environment; a
  missing-values prompt before Send and before a run.
- CLI: `rigel new project`, `rigel env list|copy|use|check`.
- Secrets: values in the OS keychain per project id, names only in files; CI uses
  `RIGEL_SECRET_<NAME>`.
- No compatibility with the beta.1 layout (no full release yet): beta.1 users re-import.

## 4. Main capabilities (detail in the feature list below)

- **Requests:** every HTTP method, params, headers, all body types (JSON, raw, form, multipart,
  GraphQL, binary), cookies, redirects, timeouts, proxies, TLS and client certificates, HTTP/2.
- **Auth:** Basic, Bearer, API key, Digest, OAuth 1 and 2 (all grants, browser sign-in), AWS
  SigV4, JWT, NTLM, Hawk, Akamai EdgeGrid, ASAP; inherited from collection or folder.
- **Variables and templating:** `{{var}}`, ~100 dynamic values (`{{$randomEmail}}`), template
  expressions (`{{ faker.name() }}`, `random.int(1,9)`), and `--var NAME=a,b` matrices.
- **Scripts and tests:** pre-request and test scripts in JS or Python, Postman-compatible
  `pm.*`, `pm.faker`, `pm.eventually`, assertions without code, extract rules.
- **End-to-end checks:** `pm.db` (SQL and NoSQL), `pm.messages` (Kafka, MQTT, AMQP, NATS,
  Redis, cloud queues), `pm.storage`, `pm.logs`, `pm.traces`, `pm.browser`, captured email
  and webhooks, fixtures (setup/cleanup SQL).
- **Runner and CI:** collection/folder runs, data-driven runs, parallel folders, reports
  (JUnit, HTML, JSON), run history and diffs, GitHub Action, exit codes for CI.
- **Load testing:** virtual users, fixed iterations, or arrival rate (requests per second);
  ramp stages, think time, per-user data, pass/fail thresholds (`p95<300ms`), live charts,
  HTML reports, safety caps and a confirmation before hitting non-local hosts.
- **Protocols:** HTTP, GraphQL, gRPC, WebSocket, SSE, Socket.IO, SOAP, MQTT, AMQP, NATS,
  Kafka, queues.
- **API lifecycle:** OpenAPI import/validation, contract tests, test generation, docs site,
  mock server with record/replay.
- **Import/export/codegen:** Postman (single and bulk workspace dumps), Insomnia, Bruno,
  cURL, OpenAPI, RAML, HAR, GraphQL SDL; exports never carry credentials; code snippets.
- **Desktop app:** tabs, collection tabs in the title bar, project view, command palette,
  sidebar filter, response viewers, history, runner and load windows, connections grid,
  safety window (secret scan and secret references), problem reports, light/dark themes,
  self-update.
- **Safety:** production environments in red with typed confirmation for writes, read-only
  database defaults, a trust prompt for scripts from unknown folders, secret scanning,
  redaction in logs and reports.
- **Team work:** through the user's own git host (ADR 0019); "Create issue" as a request in
  the collection. Team server and enterprise features are paused.

## 5. Status

- **Released:** v0.9.0-beta.1 (2026-12-04), v0.9.0-beta.2 (2026-12-10), v0.9.0-beta.3
  (2026-12-14, the pre-1.0 security audit; notes `docs/release/0.9.0-beta.3.md`), v0.9.0-beta.4
  (2026-12-16, crash and scroll fixes; notes `docs/release/0.9.0-beta.4.md`), v0.9.0-beta.5
  (2026-12-17; notes `docs/release/0.9.0-beta.5.md`), v1.0.0-rc.1 (2026-12-18, the first 1.0
  release candidate; notes `docs/release/1.0.0-rc.1.md`).
- **Before 1.0:** the owner verifies every feature on Windows, macOS and Linux; open audit
  items are tracked in `docs/audits/1.0/STATUS.md`.
- **Scorecard** (`python3 -I scripts/feature_report.py`): 327 catalogued features, about 79%
  of the 1.0 scope done, 12% partial, 9% left; most of what is left is server and
  enterprise work, which is paused.

## 6. Next, in order

1. **Remove in-app git screens** (Git panel, VCS window, Propose change, GitHub browser,
   `rigel git`); users keep using their own git tools. Rigel keeps a read-only branch name.
2. **Secret policy** (ADR 0030 §4): secret by field (auth, connections, credential headers),
   provider format, key name and value shape; captured into the keychain on entry; checked on
   save; a pre-commit hook for any git tool. Until then: a token pasted into an auth field is
   still saved in the request file.
3. **Small leftovers:** fallbacks to old connection paths, a real `production = true` field,
   publish not including project environments (moot after step 1), a UI audit of the new
   screens.
4. **Proposed (not decided):** project-level journeys (a buy cycle across orders, products and
   payments, usable for normal runs and load tests) and a simpler load-test screen that asks a
   question ("How many users can it take?", "Find max requests per second") instead of showing
   every option.
5. Feature freeze, testing, publishing and marketing (`feature-freeze-plan`).

## 7. Key decisions (ADRs in `docs/decisions/`)

| ADR | Decision |
|---|---|
| 0004 | Apache-2.0, fully open source, no paid edition |
| 0010 / 0019 | Server and enterprise planned, then paused; team work goes through git hosts |
| 0012 | Python scripting on RustPython |
| 0014 | Safety window |
| 0018 | Signed self-update |
| 0021 | Windows is first class |
| 0022 / 0023 / 0027 | Reusable connections; Default values + per-environment overrides, one grid |
| 0024 | Cloud queues: receive N and release |
| 0025 | Opening a folder never walks an unbounded tree |
| 0026 | Collection tabs in the title bar |
| 0028 | Secret sources, team secrets, audit log (deferred) |
| 0029 | Workspace view (now Project), bulk Postman import, exports without credentials |
| 0030 | Projects, environments-only variables, secret policy, in-app git removal |

## 8. Where to look

- `README.md`, `ARCHITECTURE.md`, `REQUIREMENTS.md`, `SECURITY.md` (threat model)
- `docs/environments.md` (projects and environments guide), `docs/templating.md` (dynamic
  values and faker), `docs/templates.md` (12 starter templates)
- `docs/features.toml` + `scripts/feature_report.py` (scorecard), `docs/PROJECT_AUDIT.md`
- `docs/tasks/` (task specs), `docs/qa/` (manual checks), `docs/release/` (release notes)

## 9. Full feature list

Generated from `docs/features.toml`. Evidence: unit = unit tests, mock = against a local mock
server, vectors = official test vectors, live = real CLI against a live server, review =
independent review with no open defects. "(2.0)" marks features planned for release 2.0.

### Request engine (26/29 done)

| Feature | Status | Evidence |
|---|---|---|
| All HTTP methods | ✅ done | unit, mock, live, review |
| Query params (enable/disable) | ✅ done | unit, mock, live, review |
| Headers (enable/disable) | ✅ done | unit, mock, live, review |
| Raw body (text/XML/HTML/JS) | ✅ done | unit, review |
| JSON body | ✅ done | unit, mock, live, review |
| x-www-form-urlencoded body | ✅ done | unit, review |
| Multipart form-data + file upload | ✅ done | unit, review |
| GraphQL body (query + variables) | ✅ done | unit, review |
| Binary file body | ✅ done | review |
| Follow/disable redirects | ✅ done | review |
| Request timeouts | ✅ done | review |
| Cookie jar across requests | ✅ done | review |
| Disable TLS verification | ✅ done | review |
| gzip/br/deflate/zstd decoding | ✅ done | live, review |
| HTTP/2 | 🟡 partial | review |
| HTTP/3 | ⬜ to do | — |
| Client certificates (mTLS) | ✅ done | unit, mock, review |
| Custom CA certificates | ✅ done | unit, mock, review |
| Proxy (HTTP/SOCKS/PAC/system) | ✅ done | unit, mock, review |
| Timing breakdown (DNS/TCP/TLS/TTFB) | 🟡 partial | review |
| Variable scopes + precedence | ✅ done | unit, mock, review |
| Dynamic variables ($guid, $timestamp, faker set) | ✅ done | unit, review |
| No-code extract rules ([[extract]]: json, header, regex, status to a variable) applied in send, runner and CLI; Set as variable in the response viewer | ✅ done | unit, mock |
| Secret values never written to project files (kept in an encrypted per-project vault in the user data folder) | ✅ done | unit, review |
| Projects (ADR 0030): rigel-project.toml with an id and the selected environment; collections share environments/ and connections/; one layout: a collection outside a project is refused (rigel new project, desktop 'Create project here') | ✅ done | unit, mock |
| Personal values: environments/.local/<env>.toml overlays its environment, git-ignored, never written by a save | ✅ done | unit |
| Variables are run values > data > environment; no collection variables or globals; pm.environment/collectionVariables/globals set run values (the last two are Postman aliases) | ✅ done | unit, mock |
| Environment operations: copy (keys only / with values / empty; secrets and production never copied), add/rename/delete a key everywhere, missing values; rigel env list/copy/use/check (exit 1 when values are missing) | ✅ done | unit, mock |
| Selected environment persisted in the project file; rigel run/send/export and MCP use it without -e | ✅ done | unit, mock |

### Authorization (17/18 done)

| Feature | Status | Evidence |
|---|---|---|
| Basic | ✅ done | unit, live, review |
| Bearer token | ✅ done | unit, mock, review |
| API key (header/query) | ✅ done | unit, review |
| Inherit auth from folder/collection | ✅ done | unit, mock, review |
| Digest (RFC 7616) | ✅ done | unit, vectors, mock, review |
| OAuth 2.0 client credentials | ✅ done | unit, mock, review |
| OAuth 2.0 password grant | ✅ done | unit, mock, review |
| AWS Signature v4 | ✅ done | unit, vectors, review |
| JWT bearer (HS256/384/512) | ✅ done | unit, vectors, review |
| JWT RS/ES/PS algorithms | ✅ done | unit, vectors, review |
| OAuth 2.0 auth code + PKCE | ✅ done | unit, vectors, mock, review |
| OAuth 2.0 implicit | ✅ done | mock, review |
| OAuth 2.0 device flow | ✅ done | mock, review |
| OAuth 1.0 | 🟡 partial | unit, vectors, review |
| NTLM | ✅ done | unit, vectors, mock, review |
| Hawk | ✅ done | unit, vectors, review |
| Akamai EdgeGrid | ✅ done | unit, review |
| ASAP (Atlassian) | ✅ done | unit, review |

### Scripting & tests (19/20 done)

| Feature | Status | Evidence |
|---|---|---|
| Pre-request scripts (collection/folder/request) | ✅ done | unit, mock, review |
| Test scripts (collection/folder/request) | ✅ done | unit, mock, live, review |
| pm.environment/globals/collectionVariables/variables/iterationData | ✅ done | unit, mock, review |
| pm.request (read/modify) | ✅ done | unit, mock, review |
| pm.response + to.have/to.be assertions | ✅ done | unit, review |
| pm.expect (Chai BDD) | ✅ done | unit, review |
| Legacy postman.* / tests[] / responseBody | ✅ done | unit, review |
| setNextRequest / skipRequest | ✅ done | unit, mock, review |
| Async tests / promises | ✅ done | unit, review |
| Sandbox: no host access, memory cap, timeout | ✅ done | unit, review |
| console.log capture | ✅ done | unit, review |
| pm.sendRequest | ✅ done | unit, mock, review |
| require(): crypto-js, lodash, moment, uuid, ajv, xml2js… | ✅ done | unit, mock |
| pm.cookies | ✅ done | unit, mock, review |
| pm.visualizer | 🟡 partial | unit |
| pm.vault | ✅ done | unit, review |
| Shared script library (package library) | ✅ done | unit, review |
| Python scripting engine (RustPython, sandboxed) + *_test.py | ✅ done | unit, mock, review |
| Python pm.faker with the same functions and seeded stream as JS | ✅ done | unit |
| Reused runtime + precompiled prelude (perf) | ✅ done | unit |

### Runner & automation (12/15 done)

| Feature | Status | Evidence |
|---|---|---|
| Collection runner | ✅ done | mock, live, review |
| Iterations | ✅ done | mock, live, review |
| CSV/JSON iteration data | ✅ done | mock, review |
| Run a folder / single request | ✅ done | review |
| Bail on failure, delay between requests | ✅ done | review |
| Reporters: CLI, JSON, JUnit | ✅ done | live, review |
| HTML reporter | ✅ done | unit |
| Export environment after run | ✅ done | review |
| Stored runs keep each response (status, headers, zstd body; 1 MiB/request, 50 MiB/run caps; secrets masked; off/failures/all); desktop run detail shows the stored body and headers in the response viewer | ✅ done | unit, mock |
| Run-to-run semantic response diff (JSON paths, arrays by id, volatile headers skipped, status/timing deltas, runs/diff.toml ignore rules); rigel runs diff and the desktop Compare view (requests with change counts, field before/after) | ✅ done | unit, mock |
| Baseline per run configuration (rigel runs baseline, rigel run --against-baseline exits 1 on differences; pins survive retention); desktop Pin as baseline and "n requests differ from the baseline" on each run | ✅ done | unit, mock |
| Scheduled monitors | ⬜ to do | — |
| Performance / load testing (VUs, stages, arrival rate, thresholds, CLI + desktop, JSON/HTML reports); multi-core: thread-per-core workers, merged metrics (docs/load-testing.md#performance) | ✅ done | unit, mock |
| CI templates (GitHub Actions, GitLab, Jenkins) | 🟡 partial | unit |
| Reproducible benchmarks vs Postman/Newman, Bruno, Hurl, k6 (startup, memory, throughput, import) | 🟡 partial | bench |

### End-to-end testing (21/27 done)

| Feature | Status | Evidence |
|---|---|---|
| Setup / teardown hooks (collection, folder, run); teardown always runs | ✅ done | unit, mock |
| pm.eventually: retry an assertion until it passes or times out (async systems) | ✅ done | unit, mock |
| Test data fixtures (SQL / JSON / CSV) loaded and cleaned up per run | ✅ done | unit |
| Seeded fake data generation (reproducible runs) | ✅ done | unit |
| Per-run IDs and namespaces so parallel CI runs never collide | ✅ done | unit |
| Retries, quarantine tag, flaky detection and timing trends across runs | ✅ done | unit, mock |
| One report for API, database, message, mail and webhook steps (HTML + JUnit) | ✅ done | — |
| Contract testing: validate responses against OpenAPI; consumer/provider contracts | ✅ done | unit, mock |
| Mock call verification (called N times with X, in order, never) + fault injection (latency, error status, dropped connection, slow body, garbage): pm.mock, rigel run --mock, rigel mock --fault | ✅ done | unit, mock |
| Message assertions: expect a message on a topic/queue matching X within T | ✅ done | unit, live |
| File storage assertions: pm.storage get/head/list/exists/put/delete/waitFor on S3-compatible stores (AWS S3, MinIO, R2, GCS interop), SigV4-signed (Azure Blob not yet) | 🟡 partial | unit, mock, vectors, live |
| Log and trace assertions: pm.logs (Loki, Elasticsearch, OpenSearch) and pm.traces (Jaeger, Tempo), traceparent / x-rigel-run-id correlation (--correlate) | ✅ done | unit, mock, live |
| Browser step: pm.browser drives an installed Chrome/Chromium/Edge over CDP (open, click, fill, text, waitFor, screenshot, cookies, localStorage, evaluate); opt-in per collection, temp profile (Playwright CLI not integrated) | 🟡 partial | unit, mock, live |
| TOTP / HOTP code generation for MFA flows | ✅ done | unit, vectors |
| Email capture: local SMTP catcher, inbox UI, pm.mail.waitFor, links/OTP extraction, per-run inboxes | 🟡 partial | unit, mock |
| Webhook catcher: local URL records incoming calls, pm.webhook.waitFor | ✅ done | unit, mock |
| SMS and push capture (fake Twilio / SNS / FCM endpoints) with OTP extraction | ✅ done | unit, mock |
| OpenAPI-driven test generation (positive, missing-field, invalid-type, boundary, enum, auth-failure), saved as editable files | ✅ done | unit, mock |
| Parallel collection runs (--parallel N) with deterministic report order | ✅ done | unit, mock |
| Run a single request from the CLI (rigel send <path>) with the same engine | ✅ done | unit, mock |
| Infrastructure checks: DNS records, TCP ports, TLS certificate expiry/chain/protocols, health endpoints | ✅ done | unit, mock |
| testenv/ stack: one docker compose of official images (Postgres, MySQL, SQL Server, MongoDB, Redis, DynamoDB Local, Kafka, RabbitMQ, MQTT, NATS, S3 via RustFS, Loki, Jaeger; OpenSearch in the full profile) + seed + demo collection hitting each (testenv/collection) + live suites (scripts/test-services.sh test) | ✅ done | unit, live |
| Auth testing: missing/expired/wrong-scope tokens, cross-user access (IDOR), JWT claim checks | ✅ done | unit, mock |
| Code-first tests: JS/TS test files in the repo run by the same engine (rigel test ./tests), interchangeable with visual collections | 🟡 partial | unit, mock |
| Workflow engine: dependency graphs, thousands of steps, bounded concurrency, resource limits, deadlines, resume after failure | ⬜ to do | — |
| Step-through debugging: breakpoints, pause/step/resume, inspect variables and responses mid-run | ⬜ to do | — |
| Pull secrets at run time from Vault, AWS Secrets Manager, Azure Key Vault, GCP Secret Manager (local, no server) | ✅ done | unit, mock |

### Databases & plugins (11/13 done)

| Feature | Status | Evidence |
|---|---|---|
| Database connections in collections: read-only by default, prod write confirm, timeouts, row caps, SSH tunnel, TLS | ✅ done | unit, live |
| PostgreSQL driver | ✅ done | unit, live |
| MySQL / MariaDB driver | ✅ done | unit, live |
| SQLite driver | ✅ done | unit |
| SQL Server driver | ✅ done | unit, live |
| MongoDB driver | ✅ done | unit, live |
| Redis data browsing and commands | ✅ done | unit, mock, live |
| DynamoDB (SigV4, no AWS SDK) | ✅ done | unit, mock, live |
| Database window: connection tree, schema browser, query editor with completion, results grid, export | ✅ done | — |
| pm.db.query / pm.db.find in scripts; database assertions in collection runs | ✅ done | live |
| WASM plugin system: drivers, protocols, auth, importers, codegen, script libraries; signed, permissioned | 🟡 partial | — |
| Modular capabilities: lean baseline build, optional modules (databases, messaging, browser, perf) enabled per need, on-demand provisioning of heavy runtimes, versioned compatibility | ⬜ to do | — |
| Workspace trust: collections from untrusted sources open in restricted mode (no scripts, no request-level proxy or TLS overrides, no file reads) until the user trusts them | ✅ done | unit, mock |

### Import / export / codegen (23/23 done)

| Feature | Status | Evidence |
|---|---|---|
| Import Postman v2.0/v2.1 | ✅ done | unit, mock, live, review |
| Import cURL | ✅ done | unit, mock, live, review |
| Import OpenAPI 3 / Swagger 2 | ✅ done | unit, review |
| Import HAR | ✅ done | unit |
| Import Insomnia | ✅ done | unit, review |
| Import Bruno | ✅ done | unit, review |
| Import Postman environments/globals; collection variables and globals go into every environment (environment wins, none gives local); a Postman export folder becomes one project with shared environments/ and collections/ | ✅ done | unit |
| Import WSDL / RAML / GraphQL schema | ✅ done | unit |
| Export to Postman v2.1 | ✅ done | unit |
| Export to OpenAPI | ✅ done | unit |
| Export to Insomnia v4 JSON (round-trips through our importer; scripts and unsupported auth warned; secrets blank) | ✅ done | unit |
| Export to a Bruno collection folder (.bru files, bruno.json, environments; re-imports; Bruno API for scripts not translated) | ✅ done | unit |
| Export to cURL commands (one file, comment header per request, optional variable resolution against an environment; scripts dropped with a warning) | ✅ done | unit |
| Export OpenAPI as YAML | ✅ done | unit |
| Export every environment as Postman environment files (desktop folder export; CLI one at a time); secrets blank with a warning | ✅ done | unit |
| Codegen: cURL | ✅ done | unit, live, review |
| Codegen: Python (requests, httpx) | ✅ done | unit, live |
| Codegen: JavaScript (fetch, axios, Node) | ✅ done | unit, live |
| Codegen: Go | ✅ done | unit |
| Codegen: Rust (reqwest) | ✅ done | unit |
| Codegen: Java (OkHttp, HttpClient) | ✅ done | unit |
| Codegen: C# (HttpClient) | ✅ done | unit, review |
| Codegen: PHP, Ruby, Swift, Kotlin, PowerShell | ✅ done | unit, review |

### Protocols (15/15 done)

| Feature | Status | Evidence |
|---|---|---|
| GraphQL schema introspection + autocomplete | ✅ done | unit, mock |
| WebSocket | ✅ done | unit, mock, review |
| Socket.IO | ✅ done | unit, mock, review |
| Server-Sent Events | ✅ done | unit, mock, review |
| gRPC (reflection + .proto, all streaming modes) | ✅ done | unit, mock, review |
| MQTT | ✅ done | unit, mock, live |
| SOAP | ✅ done | unit |
| Kafka client: browse topics/partitions, consume (from offset/time, filters), produce (key, headers), consumer-group lag | ✅ done | unit, mock, live, review |
| Kafka Schema Registry: Avro / Protobuf / JSON Schema decode + encode | ✅ done | unit, mock, live, review |
| Kafka security: SASL PLAIN/SCRAM/OAUTHBEARER, mTLS, AWS MSK IAM | ✅ done | unit, review |
| RabbitMQ / AMQP 0-9-1 | ✅ done | unit, mock, live |
| NATS + JetStream | ✅ done | unit, mock |
| Redis pub/sub + streams | ✅ done | unit, mock |
| SQS / SNS / Google Pub/Sub / Azure Service Bus | ✅ done | unit, mock |
| GraphQL subscriptions (graphql-ws) | ✅ done | unit, mock, review |

### API lifecycle (6/12 done)

| Feature | Status | Evidence |
|---|---|---|
| OpenAPI editor | 🟡 partial | unit |
| Spec linting / governance rules | ✅ done | unit |
| Spec diff and breaking-change detection (rigel spec diff), usable as a CI gate | ✅ done | unit, mock |
| Mock servers | ✅ done | unit, mock |
| Mock from an OpenAPI spec: responses from spec examples ($ref'd and named) or schema-generated bodies, Prefer code/example, optional request validation (400 problem+json): rigel mock --spec --validate, desktop Mock window Open spec + Validate | ✅ done | unit, mock |
| Mock server straight from a file, format detected: OpenAPI, Postman v2.0/v2.1 (saved responses; others get a generated 200, listed), HAR (each response replayed), other importable formats or a collection folder; route table on start; :id/{id}/{{var}} segments match anything, x-rigel-example / Prefer pick an example, else 2xx first: rigel mock --from, desktop Mock window Mock from file | ✅ done | unit, mock |
| Record mode: run a collection once against the real API, save redacted responses as examples, serve them offline: rigel mock record, desktop Mock window Record (binary bodies not recorded) | ✅ done | unit, mock |
| Documentation generation + publishing | 🟡 partial | unit |
| Visual flows | ⬜ to do | — |
| Saved response examples | 🟡 partial | unit |
| Mock server from an OpenAPI spec: responses from spec examples or generated from schemas, optional request validation against the spec | ⬜ to do | — |
| Record mode: send a collection once against the real API, save responses as examples, then serve them offline as a mock | ⬜ to do | — |

### Desktop GUI (73/96 done)

| Feature | Status | Evidence |
|---|---|---|
| Parallel collection loading | ✅ done | unit, review |
| Workspace index cache (instant sidebar on open) | ✅ done | unit, review |
| Session restore (tabs, drafts, scroll) | ✅ done | unit, review |
| Memory-mapped response cache | ✅ done | unit, review |
| Scale budgets checked on demand: 10k/50k-request collections, 1,000 collections, 200 MB responses, 100k data rows, CLI in a 2 GB container (scripts/bench-scale.sh, docs/perf/budgets.md) | 🟡 partial | bench |
| Framework benchmark spike (gpui vs iced vs Tauri) | ✅ done | bench |
| Native window, sidebar, tabs | ✅ done | unit, live, review |
| Request editor (params/headers/body/auth/scripts) | 🟡 partial | unit, live, review |
| Virtualized response viewer + syntax highlighting | ✅ done | live, review |
| Environment editor: one grid of keys x environments (no Globals or Collection scopes); add/rename/delete a key in every environment, rename previews and rewrites the requests using it; empty values red (ADR 0030) | ✅ done | unit |
| Duplicate environment: keys only (default; source values as grey hints, never sent), keys and values, or empty; secret values and production never copied; production tick | ✅ done | unit |
| Before Send and before a run: the environment leaves a value the request or collection uses empty -> 'Fill them or send/run anyway?' | ✅ done | unit, mock |
| Projects in the desktop: Project view, one environment picker for every collection (saved in rigel-project.toml, never 'No environment'), 'Create project here' for a folder of collections, New collection under the open project's collections/ or as its own project; runner and Runs fill keychain secrets and .local values like Send | ✅ done | unit, mock |
| Color-coded environments (prod = red accent bar, confirm before send) | ✅ done | unit |
| Environment diff (dev vs prod: missing/different variables) | ✅ done | unit |
| Find all usages of a variable across the collection | ✅ done | unit |
| Secrets in the OS keychain (macOS Keychain, Windows Credential Manager, Secret Service); scoped by project id (ADR 0030) | ✅ done | unit |
| History | ✅ done | unit |
| Cookie manager | ✅ done | unit |
| Console (network + script logs) | ✅ done | unit |
| Collection runner UI | ✅ done | unit |
| Search + command palette + shortcuts | 🟡 partial | unit |
| Themes (light/dark) + accessibility | ✅ done | unit, live |
| WebSocket / Socket.IO / SSE / GraphQL subscription tabs: connect, send, live message log, saved messages, assertions | ✅ done | — |
| gRPC tab: reflection or .proto, service/method picker, message editor from schema, all streaming modes, metadata | ✅ done | — |
| Kafka window: topics/partitions, live consume with filters, produce form (key, headers, Schema Registry), group lag | ✅ done | — |
| Messaging window: Redis (commands, pub/sub, streams), MQTT, AMQP, NATS, SQS/SNS, Pub/Sub, Service Bus: publish + live subscribe | ✅ done | — |
| New-request type picker (HTTP, GraphQL, WebSocket, gRPC, Kafka, Redis, ...) saved in collections and run by the runner. Every kind opens as a normal editor tab with the HTTP layout (kind badge, target field, Connect/Publish/Invoke/Run, sub-tabs, response pane). Gaps: script tests do not run in interactive protocol tabs (Tests view shows results only from the runner), gRPC has no Authorization sub-tab (use Metadata), Realtime Authorization uses the protocol form not the HTTP auth panel. Kafka and messaging items save their connection (brokers, SASL, TLS, address) with the item, {{vars}} resolve from the active environment at connect time; a literal password is saved as typed with a warning (the CLI runner still reads brokers from profiles) | 🟡 partial | unit, mock |
| Proxy capture / interceptor: plain HTTP recorded in full, HTTPS as tunnels (host and bytes only, no MITM; ADR 0014) | 🟡 partial | unit, mock |
| Mock servers window: start/stop, route table, live log, fault injection, open from a collection or a spec file, copy the base URL | ✅ done | — |
| Proxy window: per-host rules, traffic table, save as request (add to mock: not built; builds on gui.interceptor) | ✅ done | — |
| Network checks window: DNS, TCP, TLS certificate inspector, HTTP health | ✅ done | — |
| Capture settings and fault simulation in the inbox (persistence, limits, fail-rcpt, 451, delay, webhook rules, copy app settings) | ✅ done | — |
| Report viewer: saved runs, drill into assertions and captured mail/webhook/DB steps, compare runs | ✅ done | unit |
| Code-first tests window (*.test.js, *_test.py) and generated auth tests | ✅ done | unit |
| Run on a team runner: server login, runner labels, job status, artifacts | ⬜ to do | — |
| Schedules and monitors UI: cron jobs, run now, history, logs | ⬜ to do | — |
| Runner options: data file, variable overrides, seed, parallel, retries, hooks, capture, E2E, reporters, export environment | ✅ done | unit |
| Slow and flaky request history and trends in runner results | 🟡 partial | unit |
| Policy window: validate, explain a run, approvals, enforcement prompts | ✅ done | unit, mock |
| Trusted folders list with revoke | ✅ done | unit |
| Secret references (Vault, AWS, Azure, GCP, keychain, env): set, test-resolve, verify, provider setup | ✅ done | unit, mock |
| Scan a collection for committed secrets with findings list and fixes | ✅ done | unit |
| Plugin manager: install, manifest, capability grants, revoke, remove | ✅ done | unit |
| AI agents settings: start/stop MCP server, token, exposed collections, call log (2.0) | ⬜ to do | — |
| Git merge with per-field conflict resolver, continue/abort | ✅ done | unit |
| Request-level diff between any two revisions | ✅ done | unit |
| Pull request list, review and open (GitHub, GitLab, Azure DevOps, Bitbucket) | 🟡 partial | unit, mock |
| OpenAPI spec editor tab: diagnostics, outline, form editor, create requests from spec | 🟡 partial | unit |
| Spec lint problems panel and rule config, SARIF export | ✅ done | unit |
| Spec diff and breaking-change view | ✅ done | unit |
| Contract tests in the UI: validate responses against OpenAPI, violations list, runner summary | 🟡 partial | unit, mock |
| Documentation site generation dialog with preview | ✅ done | unit |
| OpenAPI-driven test generation sheet | ✅ done | unit |
| No-code assertion builder (status, time, JSON path, header, body) writing the test script | ✅ done | unit |
| Fixtures tab in collection settings (SQL/JSON/CSV load and cleanup) | ✅ done | unit |
| Scripts helpers: faker catalog with preview, TOTP generator, auto-start capture for pm.mail/webhook/sms | ✅ done | unit |
| OAuth token manager: list, refresh, clear tokens | ✅ done | unit |
| Team server account: server URL, sign in, org and workspace picker | ⬜ to do | — |
| Settings > Updates and managed (MDM) configuration | ✅ done | unit, manual |
| Params table: enable toggles, bulk edit, two-way sync with URL | ✅ done | unit |
| Headers editor: auto-generated headers visible, presets, bulk edit | ✅ done | unit |
| Body mode selector: none, form-data, urlencoded, raw (JSON/XML/Text/HTML/JS), binary, GraphQL | ✅ done | unit |
| Beautify body (JSON/XML/HTML/GraphQL) | ✅ done | unit, bench |
| Find, replace, replace all (match case, whole word, regex) in body + script editors | ✅ done | unit, bench |
| Find in response (incl. 50 MB bodies) | ✅ done | unit, bench |
| Auth tab with a form for every auth type + inherit preview | ✅ done | unit |
| Script editor: pm.* autocomplete, snippets, lint | ✅ done | unit |
| Test results panel | ✅ done | unit |
| Response views: pretty, raw, preview (HTML/image/PDF), visualize | ✅ done | unit |
| Response headers, cookies, timing breakdown, size | ✅ done | live |
| JSON folding / tree view, copy path, filter (JSONPath) | ✅ done | unit, bench |
| {{var}} highlighting: hover shows value + scope, unresolved flagged | ✅ done | unit |
| Click a {{var}} in URL/headers/body/auth: popover shows value per scope, edit in place, pick the scope to save to, create if missing | ✅ done | — |
| {{ autocomplete in every template field (URL, params, headers, auth, body editor, protocol fields, env values): all scopes with winning-scope badge and masked preview, $dynamic with description and example, filters after |, fuzzy filter, Enter/Tab insert closing }}, Ctrl+Space, create missing variable | ✅ done | unit |
| Environment selector + quick look | 🟡 partial | unit |
| Tabs: pin, duplicate, reorder, close others, unsaved markers | ✅ done | unit, review |
| Save / save as / autosave drafts | ✅ done | unit |
| Code snippet panel | ✅ done | unit |
| Import: drag-drop files, paste cURL, from URL/GitHub | ✅ done | unit |
| Save / download response, copy as cURL | ✅ done | live |
| Settings (proxy, certs, TLS, timeouts, editor) | ✅ done | unit |
| Collection/request docs (Markdown) | ✅ done | unit |
| Zoom: UI scale + editor font zoom (Cmd/Ctrl +, -, 0) with toolbar buttons, persisted | 🟡 partial | unit |
| Compare responses / requests side by side | ✅ done | unit, bench |
| OpenTelemetry: inject traceparent, link to trace in Jaeger/Tempo/Honeycomb | ⬜ to do | — |
| Git panel: clone, pull with request-level changes, commit, push, branch | ✅ done | unit |
| Signed installers (MSI, PKG, deb/rpm) + auto-update | 🟡 partial | — |
| Report a problem / request a feature: scrubbed diagnostics preview, prefilled GitHub issue form, crash capture + next-launch banner, `rigel bug-report` | ✅ done | unit |
| Linux packages: .deb, .rpm, .tar.gz, AppImage, Flatpak; x86_64 + arm64 | 🟡 partial | — |
| macOS: signed + notarized .dmg (universal), Homebrew cask (tap `manish59/tap`; not notarized yet) | 🟡 partial | — |
| Windows: signed MSI + winget + portable zip | 🟡 partial | — |
| CLI packages: Homebrew (tap `manish59/tap`, updated by hand per release), apt/rpm repos, cargo install, static musl tarball, Docker image | 🟡 partial | — |
| Auto-update with signature verification; enterprise can disable/pin via policy | 🟡 partial | unit, mock, vectors |
| SBOM, signed release artifacts and build provenance | 🟡 partial | — |

### AI-native (5/10 done)

| Feature | Status | Evidence |
|---|---|---|
| MCP server (rigel mcp, stdio + HTTP): list/run requests and collections, read history (2.0) | ✅ done | unit, mock, review |
| Token-saving responses: status + schema/shape summary + handle; agent queries fields with JSONPath/jq instead of reading full bodies (2.0) | ✅ done | unit, mock, review |
| Secret-blind agents: auth injected by Rigel, known secret values masked in every result (best effort; scripts in a trusted project can still read secrets) (2.0) | ✅ done | unit, mock, review |
| Agent guardrails: host allow-lists, method/environment rules (e.g. no DELETE on prod), approval prompts, rate limits (2.0) | ✅ done | unit, mock, review |
| Agent observability: every agent call recorded with agent identity, replayable + diffable in the GUI, audit-logged (2.0) | 🟡 partial | unit, mock, review |
| Agents author collections/tests as files (from OpenAPI, code, traffic); humans review in the GUI or a PR (2.0) | ⬜ to do | — |
| In-app assistant (opt-in, BYO key or local model): explain response, write tests, generate requests (2.0) | ⬜ to do | — |
| Machine-friendly CLI: stable JSON output + exit codes for every command (2.0) | 🟡 partial | unit |
| MCP tools to validate OpenAPI specs and generate test definitions (2.0) | ⬜ to do | — |
| Measured token/cost benchmark: agent tasks via raw curl vs via Rigel MCP (2.0) | ✅ done | unit, mock |

### Version control (8/9 done)

| Feature | Status | Evidence |
|---|---|---|
| Git-native file format | ✅ done | unit, review |
| Clone repo + discover collections (Rigel, Postman JSON, OpenAPI) | ✅ done | unit, manual, review |
| Pull with request-level change summary | ✅ done | unit, manual, review |
| List GitHub / GHE repos with token or gh CLI | ✅ done | mock, review |
| Branch / commit / push / pull in app | ✅ done | unit, review |
| Semantic request-level diff | ✅ done | unit |
| Merge + conflict resolution UI | ✅ done | — |
| GitHub / GitLab / Bitbucket / Azure DevOps | ✅ done | — |
| Pull request review view | 🟡 partial | unit, mock |

### Server & web (8/16 done)

| Feature | Status | Evidence |
|---|---|---|
| Team server (axum + Postgres, Docker): code exists, paused, not part of 1.0, do not deploy (ADR 0019) | ⏸ paused | unit, mock, live, review |
| Web UI | ⬜ to do | — |
| Team workspaces | 🟡 partial | unit, mock |
| Sync + real-time collaboration | ⬜ to do | — |
| Comments + activity feed | ⬜ to do | — |
| Runner agents (private networks) | ✅ done | unit, mock, review |
| Slack / Microsoft Teams / email / webhooks | ⬜ to do | — |
| Sign in with GitHub / Google / Microsoft (operator-configured) + GitHub org/team-mapped access | ✅ done | unit, mock, review |
| Invitations the invitee accepts; membership, ownership, leave | ✅ done | unit, mock, review |
| Version history, conflict detection and resolution for shared collections | ⬜ to do | — |
| Review and approval workflows for collection and environment changes | ⬜ to do | — |
| Service accounts, machine identities, session management, token revocation | ✅ done | unit, live |
| Control plane: authorized execution jobs, scheduling, status, cancellation, sanitized results, job history | ✅ done | unit, mock, review |
| Private runner registration and identity, mTLS to control plane, isolation, network policy, resource limits, health | ✅ done | unit, mock, review |
| Artifact collection from runners (reports, logs, captured mail, screenshots) with retention | ✅ done | unit, mock, review |
| Desktop app as an optional client of a self-hosted server: sign in, shared workspaces, run on private runners; nothing required for local use | ⬜ to do | — |

### Enterprise (11/24 done)

| Feature | Status | Evidence |
|---|---|---|
| SSO: OIDC | ✅ done | unit, mock, live, review |
| SSO: SAML 2.0 | ✅ done | unit, live |
| SCIM 2.0 provisioning | ✅ done | unit, live |
| RBAC + groups | ✅ done | unit, mock, live, review |
| Audit log (+ export) | ✅ done | unit, mock, live, review |
| SIEM streaming | ✅ done | unit, mock |
| Encrypted secret vault + external managers | ⬜ to do | — |
| Managed desktop config (MDM) | ⬜ to do | — |
| Domain capture + invite controls | ✅ done | unit, mock |
| Admin console + usage reports | ⬜ to do | — |
| Sharing/export/egress policies | 🟡 partial | unit, mock |
| Secret scanning | ✅ done | unit, mock |
| Private API catalog + partner workspaces | ⬜ to do | — |
| BYOK + FIPS 140-3 mode | ⬜ to do | — |
| HA, Helm, air-gapped install, backup/restore | ⬜ to do | — |
| Group sync from the identity provider + MFA policy enforcement | ✅ done | unit, live |
| Predefined roles (owner, admin, team admin, developer, viewer, auditor, service account) + deny-by-default resource permissions | ✅ done | unit, live |
| Multi-organization tenant isolation with cross-tenant access tests | ✅ done | unit, live |
| Secret rotation workflows, environment-scoped secret access, secret access auditing | ⬜ to do | — |
| Audit search, retention configuration and administrative reporting | 🟡 partial | unit, live |
| Policy engine enforced on server and runners (prod access, allowed domains, timeouts, approvals, OpenAPI validation, breaking-change gates, execution locations) | 🟡 partial | unit, mock |
| Docker Compose, Kubernetes manifests and Helm chart | ⬜ to do | — |
| Air-gapped installs: offline bundles, private registries, manual update packages, integrity verification, offline docs | ⬜ to do | — |
| System health, usage metrics, version management, diagnostic bundles | ⬜ to do | — |
