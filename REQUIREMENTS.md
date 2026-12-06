# Rigel requirements

## Product focus (decided 2026-12-02)

**Rigel is one tool for end-to-end testing of full-stack applications.** A single collection
can seed data, call the API, wait for the async effects, and check every place the app writes
to: the database, message queues, email, webhooks, SMS, file storage, logs and traces. The run
then cleans up and produces one report, in the desktop app, the CLI and CI.

Rules every feature is judged against:
- **Testing first.** Build in depth what an end-to-end test needs (connect, act, capture,
  assert, clean up), not full admin tools. For example: database queries and assertions, not
  ER diagrams or migrations.
- **Integrate, don't rebuild.** Use best-of-breed tools where they exist (e.g. Playwright for
  browser steps), and fold their results into Rigel's report.
- **Capture what the app sends out.** Mail, webhooks, SMS and push are caught locally and
  exposed to tests (`pm.mail.waitFor`, `pm.webhook.waitFor`, ...).
- **Fast and native stays non-negotiable.** Startup, idle memory and binary size budgets in
  `ARCHITECTURE.md` are enforced; new modules load lazily; niche drivers and protocols ship
  as WASM plugins.
- **Safe by default.** Credentials only in the keychain or secret variables; database
  connections read-only unless enabled; production environments confirm writes; capture
  servers bind to loopback.
- **Fully open source.** Apache-2.0 (includes a patent grant). No paid edition, no feature
  flags behind a license, no seat or workspace limits, no required account or telemetry, and
  every server-side piece self-hostable and able to run offline. This applies to the
  enterprise features too when they are built.
- **Desktop first, lean baseline (decided 2026-12-02).** The native desktop app is the main
  experience and works fully offline with no server, account, telemetry, background service,
  database or container. Optional capabilities (databases, messaging, browser automation,
  performance testing, enterprise client) are separate modules: compiled in behind cargo
  features or loaded as plugins, and heavy runtimes (e.g. Playwright browsers) are provisioned
  only on first use. Enterprise features activate only when an organization connects a server.
- **Measured, not claimed.** Startup time, idle memory, memory under large runs, binary size,
  scheduling latency and throughput have budgets in `ARCHITECTURE.md`, checked by reproducible
  benchmarks in CI. A lane that breaks a budget is not merged.
- **Two ways to write tests, one engine.** Visual collections and flows in the app, and
  code-first test files in the repository, both run by the same Rust engine.
- **Server and enterprise are in scope (decided 2026-12-02).** Every `srv.*` and `ent.*` feature is
  planned in `docs/tasks/wave9-server.md`. All of it is open source and self-hostable,
  including air-gapped installs.


Status: ✅ done · 🚧 in progress · ⬜ planned

## Functional

### Request engine
- ✅ All HTTP methods, query params, headers, redirects, timeouts, cookie jar, TLS verify toggle
- ✅ Bodies: raw, JSON, x-www-form-urlencoded, multipart (files), GraphQL, binary file
- ✅ Auth: Basic, Bearer, API key (header/query), inheritance request → folder → collection
- ✅ Auth: Digest, OAuth 2.0 (client credentials, password), AWS SigV4, JWT (HS*)
- ⬜ Auth: OAuth 2.0 auth-code + PKCE, device flow; NTLM; Hawk; client certificates (mTLS)
- ⬜ Proxy (HTTP/SOCKS/PAC), custom CA bundles, HTTP/3
- ⬜ Timing breakdown (DNS, TCP, TLS, TTFB)

### Protocols
- ⬜ GraphQL introspection, WebSocket, Socket.IO, SSE, gRPC (reflection + .proto), MQTT, SOAP

### Organization
- ✅ Collections, folders, requests on disk; environments (in projects, ADR 0030); variable precedence (run values > data > environment)
- ✅ Secrets never written to disk (`secret = true`; supplied via `RIGEL_SECRET_<KEY>`)
- ⬜ OS keychain vault; history; tabs (desktop)

### Scripting & testing
- ✅ Pre-request and test scripts (JS), `pm.*` API, Chai-style `pm.expect`, legacy `tests[]`
- ✅ Flow control: `setNextRequest`, `skipRequest`; async tests
- ✅ Sandbox: no host access, memory cap, timeout
- ⬜ `pm.sendRequest`, `require('crypto-js'|'lodash'|'moment')` shims, Python engine

### Automation
- ✅ CLI runner: iterations, CSV/JSON data, folder filter, bail, delay, reporters (CLI/JSON/JUnit)
- ⬜ Server-scheduled monitors, distributed runner agents, CI templates

### End-to-end testing
- ⬜ Setup/teardown hooks, `pm.eventually`, fixtures, seeded fake data, per-run isolation
- ⬜ Retries, quarantine, flaky detection; one report across API, DB, messages, mail, webhooks
- ⬜ Contract testing (OpenAPI validation, consumer/provider), mock call verification, fault injection
- ⬜ Message, file-storage, log and trace assertions; TOTP codes; Playwright browser step
- ⬜ Capture: email (local SMTP catcher, inbox, `pm.mail`), webhooks, SMS and push

### Databases & plugins
- ⬜ PostgreSQL, MySQL, SQLite, SQL Server, MongoDB, Redis, DynamoDB; `pm.db.*`; database window
- ⬜ WASM plugin system (drivers, protocols, auth, importers, codegen, script libraries)

### Import / export / codegen
- ✅ Import: Postman v2.0/v2.1, cURL
- ⬜ Import: OpenAPI 3/Swagger, HAR, Insomnia, Bruno; export to Postman
- ⬜ Code generation: curl, Python, JS, Go, Rust, Java, C#

### API lifecycle
- ⬜ OpenAPI editor + linting, mock servers, documentation portal

### Version control
- ✅ Git-native file format
- ⬜ Branch/commit/push/pull from the app; semantic request-level diff and merge
- ⬜ GitHub / GitLab / Bitbucket / Azure DevOps integration, PR review view

### Desktop & web
- ⬜ Native desktop app (Windows, macOS, Linux)
- ⬜ Web UI served by the server

## Non-functional

| Area | Requirement |
|---|---|
| Performance | Budgets in ARCHITECTURE.md, enforced in CI |
| Security | Script sandbox; secrets encrypted at rest; rustls; SSRF guards on server runners |
| Reliability | Offline-first, autosave, crash-safe writes |
| Compatibility | Postman collection + `pm.*` fidelity |
| Portability | Windows, macOS, Linux; x86_64 + arm64 |
| Accessibility | Keyboard-first, screen-reader labels, themes |
| Extensibility | Plugin system (WASM) |
| Privacy | No login required; telemetry off by default |
| Distribution | Signed installers (MSI, PKG, deb/rpm), controllable auto-update |

## Enterprise (self-hosted server)

### Tier 1 — pass a security review
- ⬜ SSO via OIDC (Okta, Entra ID, Google, Keycloak); enforce SSO; JIT provisioning
- ⬜ RBAC: org / team / workspace roles; groups
- ⬜ Immutable audit log, searchable, exportable
- ⬜ Encrypted secret vault; OS keychain on desktop; automatic redaction in logs/history
- ⬜ Docker/compose deployment with Postgres
- ⬜ Corporate networks: proxies, PAC, custom CAs, mTLS, Kerberos/NTLM proxy auth
- ⬜ Managed desktop config (MDM / registry / plist): pin server URL, disable personal workspaces, control updates
- ⬜ Domain capture and invite controls

### Tier 2 — operate at scale
- ⬜ SCIM 2.0 provisioning, SAML 2.0
- ⬜ Git provider integration incl. self-hosted GitHub Enterprise / GitLab
- ⬜ Fork → pull request → review → merge for collections; protected collections
- ⬜ Runner agents in private networks; monitors; CI plugins
- ⬜ Notifications: Slack, Microsoft Teams, email, PagerDuty, webhooks
- ⬜ SIEM streaming (Splunk, Datadog, Elastic, syslog)
- ⬜ External secret managers (Vault, AWS SM, Azure KV, GCP SM)
- ⬜ Admin console: seats, user lifecycle, ownership transfer, usage reports

### Tier 3 — governance
- ⬜ Policies: block public sharing/export, runner egress allow-lists, script controls
- ⬜ API governance linting (Spectral-compatible), secret scanning
- ⬜ Internal API catalog; partner workspaces
- ⬜ BYOK encryption, FIPS 140-3 mode, HA + Helm, air-gapped install, retention/GDPR tooling
