# Feature inventory for functional testing (approved 2026-12-04: all items)

Purpose: every user-facing feature of the desktop app, with the variations worth testing.
Once approved, each line becomes one or more functional test cases with fixed test data
and screenshots, reusable later for tutorials (`docs/qa/cases/`, `docs/qa/screens/`).

How to approve: tick `[x]` on each suite (or line) to include, strike or delete what to
drop, and write notes under any line. Priority: **P1** = beta testers will hit it,
**P2** = common, **P3** = advanced.

Out of scope here (paused or deferred by earlier decisions): server/web, enterprise, AI/MCP.
Test targets are local only: `testenv/api-server` (HTTP + auth) and the `testenv/` Docker
stack (Postgres, MySQL, SQL Server, MongoDB, Redis, DynamoDB Local, Kafka, RabbitMQ, MQTT,
NATS, S3/RustFS, Loki, Jaeger).

---

## A. First run and app shell
- [x] **A1 (P1)** Welcome screen: Just start (scratch), New collection, Open folder, Open recent, templates picker (12 templates)
- [x] **A2 (P1)** Open folder: one collection / folder of several collections (chooser) / empty folder / missing folder; loading card + Cancel
- [x] **A3 (P1)** Collection tabs in title bar: open 3, switch, unsaved drafts survive switching, close, `+` menu, restart restores
- [x] **A4 (P1)** Nav bar / title bar: every button (environment picker, theme, layout toggle, search) at wide and narrow widths
- [x] **A5 (P2)** Command palette + keyboard shortcuts (send, save, new tab, close tab, next/prev collection)
- [x] **A6 (P2)** Themes light/dark, editor and UI zoom (+, −, reset), persisted
- [x] **A7 (P2)** About window (version, GitHub links), Settings (proxy, certs, TLS, timeouts, editor), Updates
- [x] **A8 (P2)** Report a problem: scrubbed preview, crash banner on next launch

## B. Collections, sidebar, tabs, saving
- [x] **B1 (P1)** Sidebar: new request (each kind), new folder, rename, duplicate, delete, drag reorder, nested 3 deep, filter
- [x] **B2 (P1)** Request tabs: open, pin, duplicate, reorder, close others, unsaved marker, save / save as, autosave drafts
- [x] **B3 (P1)** Session restore after quit: tabs, drafts, active collection
- [x] **B4 (P2)** Collection settings: variables, auth, scripts, fixtures, integrations
- [x] **B5 (P2)** Request docs (Markdown), collection docs

## C. HTTP requests (against testenv/api-server)
- [x] **C1 (P1)** Methods: GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS
- [x] **C2 (P1)** Params table: add, toggle, bulk edit, two-way sync with URL
- [x] **C3 (P1)** Headers: add, toggle, presets, auto headers visible, bulk edit
- [x] **C4 (P1)** Body modes: none, JSON, raw text/XML/HTML, form-data with file, urlencoded, binary file, GraphQL (query + variables); beautify
- [x] **C5 (P2)** Redirects on/off, timeouts, cookies across requests, gzip/br/zstd, TLS verify off, custom CA, mTLS client cert, proxy
- [x] **C6 (P2)** Find / replace in body and scripts (case, whole word, regex)

## D. Authorization (each type: success, wrong credential, missing credential)
- [x] **D1 (P1)** No auth, Inherit from folder/collection (with preview)
- [x] **D2 (P1)** Basic, Bearer, API key (header and query)
- [x] **D3 (P1)** OAuth 2.0: client credentials (header and body), password, authorization code + PKCE (browser), refresh after expiry, wrong scope (403), token manager (list, refresh, clear)
- [x] **D4 (P2)** OAuth 2.0 implicit, device flow
- [x] **D5 (P2)** Digest, JWT (HS256 / RS256 / ES256), AWS SigV4
- [x] **D6 (P3)** OAuth 1.0, NTLM, Hawk, Akamai EdgeGrid, ASAP
- [x] **D7 (P2)** Secrets: values in OS keychain, never on disk; masked in UI, console and reports

## E. Variables and environments
- [x] **E1 (P1)** Create/edit/switch environments; scopes and precedence (global, collection, environment, local)
- [x] **E2 (P1)** `{{var}}` highlight, hover value, inline edit popover, autocomplete, unresolved warning
- [x] **E3 (P2)** Dynamic variables ($guid, $timestamp, faker), choice variables (run once per value)
- [x] **E4 (P2)** Prod environment: red accent + confirm before send; environment diff; find usages
- [x] **E5 (P2)** Secret references (keychain, env, Vault/AWS/Azure/GCP) set and test-resolve

## F. Responses
- [x] **F1 (P1)** Pretty / Raw / Preview (HTML, image, PDF), headers, cookies, timing, size
- [x] **F2 (P1)** Error states: connection refused, DNS failure, timeout, TLS error, sign-in needed
- [x] **F3 (P2)** JSON tree: fold, copy path, JSONPath filter; find in response (incl. 25 MB body)
- [x] **F4 (P2)** Save response, copy as cURL, set as variable / extract rules, compare two responses
- [x] **F5 (P3)** Visualizer

## G. Scripts and tests
- [x] **G1 (P1)** Pre-request and test scripts at collection / folder / request level; console.log in Console
- [x] **G2 (P1)** Assertions: pm.test / pm.expect / pm.response.to.*; test results panel pass and fail
- [x] **G3 (P1)** No-code assertion builder (status, time, JSON path, header, body)
- [x] **G4 (P2)** pm.sendRequest, pm.cookies, require() libraries, setNextRequest/skip, async tests, pm.eventually
- [x] **G5 (P2)** Python scripts (*_test.py), code-first tests window
- [x] **G6 (P2)** Sandbox limits: infinite loop times out, memory cap, no file/host access
- [x] **G7 (P2)** Workspace trust: untrusted collection runs no scripts until trusted; trusted folders list

## H. Collection runner and reports
- [x] **H1 (P1)** Run collection / folder; iterations; CSV and JSON data files; bail on failure; delay
- [x] **H2 (P1)** Runner results: pass/fail per request, drill into failures, re-run failed
- [x] **H3 (P2)** Options: overrides, seed, parallel, retries, hooks, fixtures, capture, export environment
- [x] **H4 (P2)** Reports: saved runs, HTML/JUnit/JSON export, compare runs, baseline pin, flaky/slow trends
- [x] **H5 (P3)** Load testing window (VUs, stages, thresholds, report)

## I. Databases (testenv stack; each: Test connection, browse schema, query, read-only blocks writes, error case)
- [x] **I1 (P1)** Connections: new, edit, duplicate, delete, copy from another collection, credentials in keychain, environments
- [x] **I2 (P1)** PostgreSQL
- [x] **I3 (P1)** MySQL / MariaDB
- [x] **I4 (P2)** SQLite (file)
- [x] **I5 (P2)** SQL Server
- [x] **I6 (P2)** MongoDB (find, aggregate)
- [x] **I7 (P1)** Redis (keys browser, commands, TTL)
- [x] **I8 (P3)** DynamoDB Local
- [x] **I9 (P2)** Prod connection: write needs confirmation; row caps, timeouts, export results; SSH tunnel and TLS options
- [x] **I10 (P2)** pm.db.query / pm.db.find in scripts and runner
- [x] **I11 (P1)** NEW Connections window: every connection across collections, Test / Test all, open collection (in progress)

## J. Messaging and streaming (each: connect, publish, live subscribe, assertion, wrong credentials)
- [x] **J1 (P1)** RabbitMQ / AMQP (exchange, queue, routing key)
- [x] **J2 (P1)** Kafka: topics/partitions, produce (key, headers), consume (offset/time, filter), group lag; SASL; Schema Registry (Avro/Protobuf/JSON)
- [x] **J3 (P1)** Redis pub/sub and streams
- [x] **J4 (P2)** MQTT (QoS 0/1, retained)
- [x] **J5 (P2)** NATS + JetStream
- [x] **J6 (P3)** SQS/SNS, Google Pub/Sub, Azure Service Bus (receive N + release; emulators where available)
- [x] **J7 (P2)** Message assertions in runner (expect a message within T)

## K. Other protocols
- [x] **K1 (P1)** WebSocket: connect, send text/JSON, saved messages, live log, auth headers
- [x] **K2 (P2)** Server-Sent Events, Socket.IO
- [x] **K3 (P1)** GraphQL: introspection, autocomplete, query + variables, subscriptions
- [x] **K4 (P2)** gRPC: reflection and .proto, unary, server/client/bidi streaming, metadata
- [x] **K5 (P3)** SOAP (WSDL import, envelope)

## L. Capture, mock, proxy, network
- [x] **L1 (P1)** Inbox: start/stop, receive mail, webhook, SMS; pm.mail/webhook waitFor; OTP/link extraction; settings and fault simulation (crash fixed today)
- [x] **L2 (P2)** Mock server: from collection, from OpenAPI (validate), from file, record mode, fault injection, call verification
- [x] **L3 (P2)** Proxy window: rules, traffic table, save as request
- [x] **L4 (P3)** Network checks: DNS, TCP, TLS certificate, HTTP health
- [x] **L5 (P3)** Storage (S3/MinIO), logs (Loki), traces (Jaeger), browser step

## M. Import, export, codegen
- [x] **M1 (P1)** Import: paste cURL (adds to open collection, fixed today), Postman v2.0/v2.1, OpenAPI 3 / Swagger 2, HAR, Insomnia, Bruno, Postman environments, WSDL/GraphQL schema, GitHub URL, drag-drop file/folder, undetected format + Import as
- [x] **M2 (P2)** Export: Postman, OpenAPI JSON/YAML, Insomnia, Bruno, cURL, environments; re-import round trip
- [x] **M3 (P2)** Code snippets: cURL, Python, JS (fetch/axios/Node), Go, Rust, Java, C#, PHP, Ruby, Swift, Kotlin, PowerShell

## N. API design
- [x] **N1 (P2)** OpenAPI editor: diagnostics, outline, form edit, create requests from spec
- [x] **N2 (P2)** Lint rules + SARIF, spec diff / breaking changes, contract tests, test generation, docs site

## O. Version control
- [x] **O1 (P2)** Git panel: clone by URL, pull with request-level changes, commit, push, branch
- [x] **O2 (P2)** Semantic diff between revisions, merge with per-field conflict resolver
- [x] **O3 (P3)** Pull request list and review (GitHub, GitLab, Azure DevOps, Bitbucket)

## P. Install, update, platforms
- [x] **P1 (P1)** One-line install macOS/Linux/Windows; DMG, MSI, zip, deb, rpm, AppImage open and run
- [x] **P2 (P1)** Windows real-laptop checklist (display scaling, paths with spaces, antivirus, uninstall)
- [x] **P3 (P2)** Auto-update from beta.1 to beta.2 with signature check
- [x] **P4 (P2)** CLI parity: `rigel run`, `rigel send`, reports, exit codes, piping output (broken-pipe bug found today)

---

## Proposed method (after approval)

1. One case file per line: steps, test data, expected result, screenshot names.
2. Each case is automated as a gpui window test that drives the real app and saves
   screenshots (light theme, fixed size) to `docs/qa/screens/<case>/NN-step.png`; cases
   that need a person (real browser login, Windows laptop) get a short manual checklist.
3. Run, record pass/fail in `docs/qa/results.md`; every failure gets a fix and a
   regression test, then the case is re-run until it passes.
4. Order: all P1 suites first, then P2, then P3; Windows re-run of P1 on a real machine.
