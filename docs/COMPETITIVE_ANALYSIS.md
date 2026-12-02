# Competitive analysis

How Rigel compares with the tools its users already know: API clients and the tools teams
combine with them for end-to-end testing. Scope and priorities stay in
[REQUIREMENTS.md](../REQUIREMENTS.md) (see "Product focus"); this page explains the landscape
behind them.

**Method.** Researched on 2026-12-02. Licenses, archive state and last-push dates come from
the GitHub REST API for each repository. Other facts come from official documentation,
READMEs and pricing pages. Facts taken only from a search-result snippet of an official page,
not from a fetched page, are marked *(snippet)*. Facts that could not be confirmed are marked
**unverified**. Prices and plan limits change often; re-check them before quoting. All URLs
were accessed on 2026-12-02.

## Summary

| Tool | Kind | Stack | License (core) | Files in git | Scripting | Paid tiers |
|---|---|---|---|---|---|---|
| Postman | API client + platform | desktop + web (Electron **unverified**) | proprietary | YAML v3 collections + Native Git | JS `pm.*` | yes; Free is 1 user |
| Bruno | API client | Electron | MIT | yes (YAML / `.bru`) | JS (sandboxed by default) | yes (open core) |
| Insomnia | API client | Electron | Apache-2.0 | Git Sync (YAML v5) | JS | yes; most features need an account |
| Hoppscotch | API client (web-first) | Vue web + Tauri desktop | MIT | no native file format (**unverified**) | JS | yes (cloud / enterprise) |
| Yaak | API client | Tauri + Rust + React | MIT (source) | yes (mirror to filesystem) | plugins, template tags | prebuilt binaries need a paid license for work use |
| HTTPie | CLI + desktop | Python CLI; closed desktop | BSD-3 (CLI) | sessions are JSON files | none | desktop **unverified** |
| Hurl | file-based HTTP tests | Rust on libcurl | Apache-2.0 | yes (`.hurl`) | none (by design) | no |
| Schemathesis | property-based API testing | Python (Hypothesis) | MIT | n/a (generated from the spec) | Python hooks | none mentioned |
| k6 | load testing | Go + embedded JS | AGPL-3.0 | yes (JS scripts) | JS | Grafana Cloud k6 |
| Playwright | browser + API testing | Node/TS, Python, Java, .NET | Apache-2.0 | yes (code) | code | no |
| Mailpit | mail catcher | Go single binary | MIT | n/a | n/a | no |
| Testcontainers | disposable containers for tests | many languages | MIT | yes (code) | code | Testcontainers Cloud / Desktop |
| Pact | contract testing | Rust core + SDKs | MIT | Pact JSON files | code | PactFlow |

## API clients

### Postman
- **Architecture:** desktop app plus web app. The framework (commonly reported as Electron)
  is **unverified** from a fetched page.
- **Protocols:** HTTP, WebSocket, Socket.IO, GraphQL, gRPC, MQTT
  ([docs](https://learning.postman.com/docs/getting-started/basics/using-api-client/)). SSE
  is not listed there.
- **Collection format:** schema v3.0.0 is YAML on disk, one `*.request.yaml` per request plus
  `definition.yaml` files. The previous format is v2.1.0 JSON. Newman cannot run v3
  collections; the Postman CLI is needed
  ([collection schemas](https://learning.postman.com/docs/use/use-collections/collections-schemas)).
- **Git:** "Native Git" keeps a local view in the repo (`postman/`, `.postman/resources.yaml`)
  and syncs it with a cloud view through `postman login`, `postman init` and
  `postman workspace pull/push`
  ([Native Git](https://learning.postman.com/docs/use/native-git/overview)). Listed on all
  tiers including Free ([pricing](https://www.postman.com/pricing/)). Whether it works
  without an account is **unverified**.
- **Scripting:** JavaScript `pm.*` sandbox (**unverified** from a fetched page in this round;
  it is the API Rigel reimplements).
- **CLI/CI:** the proprietary Postman CLI (login-based), and Newman, the older open-source
  runner (Apache-2.0, last push 2026-10-09, [repo](https://github.com/postmanlabs/newman)).
- **Self-hosting:** none; cloud platform.
- **License:** proprietary; the app-support repo has no license
  ([repo](https://github.com/postmanlabs/postman-app-support)).
- **Notable limits** ([pricing](https://www.postman.com/pricing/)): Free is 1 user, 100 AI
  credits/month, 1,000 monitoring requests/month, 10k Postman API calls/month; Free lacks
  data files in the runner, private workspaces and multi-protocol runs. Solo $9/mo, Team
  $19/user/mo, Enterprise by quote.

### Bruno
- **Architecture:** Electron (`packages/bruno-electron` declares `electron ~43.8.4`,
  [repo](https://github.com/usebruno/bruno)).
- **Protocols:** REST, GraphQL, SOAP, gRPC, WebSocket
  ([docs](https://docs.usebruno.com/send-requests/overview), *snippet*); gRPC scripting is
  beta (*snippet*).
- **Collection format:** a folder on the filesystem; requests in OpenCollection YAML, older
  collections in the `.bru` text format
  ([README](https://raw.githubusercontent.com/usebruno/bruno/main/readme.md)).
- **Import/export:** `bru import` from Postman, OpenAPI, WSDL
  ([CLI docs](https://docs.usebruno.com/bru-cli/overview), *snippet*). Insomnia import was not
  found on fetched pages.
- **Git:** files live in your repo; "offline-only", no cloud sync. Git UI operations (push,
  branch, conflict resolution) are paid ([pricing](https://www.usebruno.com/pricing)).
- **Scripting:** JavaScript in Safe Mode (sandboxed, default) or Developer Mode (`require`,
  Node built-ins, filesystem). The CLI defaults to Safe Mode since v3.0.0
  ([sandbox docs](https://docs.usebruno.com/get-started/javascript-sandbox), *snippet*).
- **CLI/CI:** `@usebruno/cli` (`bru run`), Docker images.
- **Self-hosting:** not applicable (no server).
- **Plugins:** none found.
- **License:** MIT, open core.
- **Notable limits:** the free edition is limited to public Git repos (private repos are
  paid), 2 workspaces and 5 OpenAPI syncs a month; secret-manager integration is paid. Pro
  $6, Ultimate $11, Enterprise $18 per user/month
  ([pricing](https://www.usebruno.com/pricing)).

### Insomnia (Kong)
- **Architecture:** Electron (`electron 43.2.0`, [repo](https://github.com/Kong/insomnia)).
- **Protocols:** GraphQL, REST, WebSocket, SSE, gRPC
  ([README](https://raw.githubusercontent.com/Kong/insomnia/develop/README.md)).
- **Storage and git:** Local Vault ("100% local"), Git Sync to any Git repository, or Cloud
  Sync (optionally end-to-end encrypted) (README).
- **Import/export:** import Insomnia v4 JSON / v5 YAML, Postman v2.0/2.1, HAR, OpenAPI
  3.0/3.1, Swagger, WSDL, cURL; export YAML v5 and HAR; OpenAPI export is CLI-only
  ([docs](https://developer.konghq.com/insomnia/import-export/), *snippet*).
- **Scripting:** pre-request and after-response JavaScript
  ([docs](https://developer.konghq.com/insomnia/requests/), *snippet*); API details
  **unverified**.
- **CLI/CI:** `inso` (lint, tests, `inso run collection`)
  ([reference](https://docs.insomnia.rest/inso-cli/cli-command-reference), *snippet*).
- **Plugins:** Plugin Hub (README).
- **License:** Apache-2.0.
- **Notable limits:** without an account only the local Scratch Pad is available; most other
  features need a (free) account. Free Git Sync is limited to 3 users and 1,000 mock
  requests/month; Pro $12, Enterprise $45 per user/month
  ([pricing](https://insomnia.rest/pricing)).

### Hoppscotch
- **Architecture:** Vue web app (`vue 3.5.41`), Tauri desktop app
  (`packages/hoppscotch-desktop/src-tauri`), plus backend, CLI, agent, relay and JS-sandbox
  packages ([repo](https://github.com/hoppscotch/hoppscotch)).
- **Protocols:** HTTP (custom methods), GraphQL, WebSocket, SSE, Socket.IO, MQTT. gRPC is not
  listed ([README](https://raw.githubusercontent.com/hoppscotch/hoppscotch/main/README.md)).
- **Format / import-export:** collections and environments as JSON files or GitHub gists;
  cURL import; code generation for 10+ languages. Full importer list **unverified**.
- **Git:** no native git file format found (**unverified**).
- **Scripting:** JavaScript pre-request scripts and tests.
- **CLI/CI:** `hoppscotch-cli`.
- **Self-hosting:** Docker / compose in the repo; SSO is an "Enterprise edition feature"
  (README).
- **License:** MIT.
- **Notable limits** ([pricing](https://hoppscotch.com/pricing)): Business $6/user/mo (team
  workspaces, docs publishing, mocking, admin); Enterprise $11/user/mo (SAML/OIDC, SCIM,
  audit logs, RBAC).

### Yaak
- **Architecture:** "Built with Tauri, Rust, and React"
  ([README](https://raw.githubusercontent.com/mountain-loop/yaak/main/README.md)).
- **Protocols:** REST, GraphQL, gRPC, WebSocket, SSE (README).
- **Storage and git:** offline-first, no telemetry; "Mirror workspaces to your filesystem for
  versioning in Git". One YAML file per request, folder or environment is **unverified**
  (*snippet* only). Secrets are encrypted with keys in the OS keychain.
- **Import:** Postman, Insomnia, OpenAPI, Swagger, cURL.
- **Plugins:** plugin API for auth, template tags, UI and themes.
- **CLI/CI:** Rust CLI on npm (`@yaakapp/cli`): send requests, folders or workspaces,
  `--parallel`, `--fail-fast`; "designed to work well with AI agents"
  ([CLI docs](https://yaak.app/docs/cli)).
- **License:** source is MIT ([repo](https://github.com/mountain-loop/yaak)).
- **Notable limits:** prebuilt binaries need a paid license for work or commercial use
  (Individual $79/yr or $349 lifetime, Business $149/user/yr; 30-day trial; 3 devices per
  license; [pricing](https://yaak.app/pricing)). Community PRs are limited to bug fixes.

### HTTPie (CLI and Desktop)
- **CLI architecture:** Python; `http`/`https` commands with `:`, `=`, `:=`, `==` item
  syntax; `--offline` builds without sending ([repo](https://github.com/httpie/cli)).
- **CLI format:** sessions are plain-text JSON files.
- **CLI plugins:** auth (AWS, NTLM, OAuth1, JWT), transports, converters, formatters
  ([plugins](https://httpie.io/docs/cli/plugins)).
- **CLI license:** BSD-3-Clause. **Maintenance:** last release 3.2.4 on 2024-11-01, last
  push 2024-12-17 (GitHub API).
- **Desktop/Web:** closed source (the repo publishes releases only, license NOASSERTION;
  [repo](https://github.com/httpie/desktop)); last push 2025-03-19; REST, GraphQL, HTTP;
  usable offline without an account, minus sync and creating new spaces
  ([desktop](https://httpie.io/desktop), *snippet*). Framework, pricing (the pricing page
  returned 404) and scripting are **unverified**.

## Testing tools

### Hurl
- **Architecture:** Rust binary on libcurl ([hurl.dev](https://hurl.dev/)).
- **Protocols:** HTTP/1.0 to HTTP/3; GraphQL and SOAP as bodies. gRPC and WebSocket are not
  mentioned.
- **Format:** plain-text `.hurl` files with `[Captures]`, `[Asserts]`, `[Options]`
  sections; JSONPath and XPath assertions. Git-friendly.
- **Import/export:** `hurlfmt` exports to JSON
  ([FAQ](https://hurl.dev/docs/frequently-asked-questions.html)).
- **Scripting:** none by design ("There is no JavaScript runtime"; templating only reads
  variables).
- **CLI/CI:** text, JUnit, TAP and HTML reports.
- **License:** Apache-2.0 ([repo](https://github.com/Orange-OpenSource/hurl)). 8.1.0 released
  2026-10-28.

### Schemathesis
- **Architecture:** Python, built on Hypothesis property-based testing
  ([README](https://raw.githubusercontent.com/schemathesis/schemathesis/master/README.md)).
- **Inputs:** OpenAPI 2.0, 3.0, 3.1, 3.2; GraphQL; gRPC (unary only). Every failure comes with
  a curl/grpcurl reproducer ([docs](https://schemathesis.readthedocs.io/en/stable/)).
- **CLI/CI:** `uvx schemathesis run <schema>`, pytest integration, GitHub Action
  `schemathesis/action@v3`; HTML, JUnit, NDJSON, JSON, VCR, HAR and Allure reports.
- **Extensibility:** custom checks, auth refresh, fuzz dictionaries.
- **License:** MIT; no paid tier on the fetched pages.

### k6 (Grafana)
- **Architecture:** Go with an embedded JavaScript engine
  ([README](https://raw.githubusercontent.com/grafana/k6/master/README.md)). The engine name
  and TypeScript support are **unverified** on the fetched page.
- **Protocols:** HTTP, WebSockets, gRPC, Browser.
- **Format:** JavaScript test scripts; extension ecosystem (the `xk6` name **unverified**).
- **CI:** CLI with outputs to many back ends; SaaS in Grafana Cloud k6.
- **License:** AGPL-3.0 ([repo](https://github.com/grafana/k6)). v1.34.1 on 2026-11-30.

### Playwright (Microsoft)
- **Architecture:** libraries for Node.js/TypeScript, Python, Java, .NET; Chromium, Firefox,
  WebKit ([repo](https://github.com/microsoft/playwright)).
- **API testing:** `APIRequestContext` (`request` fixture, `page.request`,
  `apiRequest.newContext()`), with storage state shared between browser and API contexts
  ([API testing](https://playwright.dev/docs/api-testing)).
- **CLI/CI:** `npx playwright test`; reporters list, line, dot, html, blob, json, junit,
  github and custom ([reporters](https://playwright.dev/docs/test-reporters)).
- **License:** Apache-2.0.

### Mailpit (and MailHog)
- **Architecture:** Go single static binary, multi-arch Docker images
  ([repo](https://github.com/axllent/mailpit)).
- **Features:** SMTP with STARTTLS/TLS and auth; web UI with live updates; REST API; optional
  POP3; chaos (injected SMTP errors); relay with allow-list; tags; HTML, link and spam checks;
  webhooks. Keeps the last 500 messages by default
  ([README](https://raw.githubusercontent.com/axllent/mailpit/develop/README.md)).
- **Storage:** SQLite, temporary by default, persistent with `--database`; rqlite for
  distributed setups ([storage docs](https://mailpit.axllent.org/docs/configuration/email-storage/), *snippet*).
- **License:** MIT. v2.4.0 on 2026-11-12.
- **MailHog:** the Mailpit README calls it "no longer maintained". Last release v1.0.1 on
  2020-08-11, last push 2024-02-13, not formally archived, MIT
  ([repo](https://github.com/mailhog/MailHog)).

### Testcontainers
- **Architecture:** libraries that start disposable Docker containers from test code, in
  Java, Go, .NET, Node.js, Python, Rust, Haskell, Ruby, Clojure, Elixir, PHP, Scala and more;
  "all you need is Docker"; 50+ modules ([site](https://testcontainers.com/)).
- **License:** MIT ([Java](https://github.com/testcontainers/testcontainers-java),
  [Go](https://github.com/testcontainers/testcontainers-go)).
- **Commercial:** Docker acquired AtomicJar on 2023-12-11
  ([press release](https://www.docker.com/press-release/testing-shifts-left-with-docker-acquisition-of-atomicjar/), *snippet*).
  Testcontainers Cloud minutes are bundled with Docker paid plans
  ([pricing](https://www.docker.com/pricing/), *snippet*, figures not re-checked);
  Testcontainers Desktop is closed source with a paid Turbo mode
  ([docs](https://testcontainers.com/desktop/docs/), *snippet*).

### Pact
- **Model:** consumer-driven "contract by example" tests for HTTP and message integrations
  ([docs](https://docs.pact.io/)).
- **Architecture:** Rust reference implementation with a C FFI that most language SDKs build
  on; CLI mock server, verifier and stub server as binaries and Docker images
  ([pact-reference](https://raw.githubusercontent.com/pact-foundation/pact-reference/master/README.md)).
- **Format:** Pact JSON files; specification versions 1 to 4
  ([spec](https://github.com/pact-foundation/pact-specification)).
- **Plugins:** plugin architecture ([pact-plugins](https://github.com/pact-foundation/pact-plugins));
  gRPC/Protobuf plugin ([repo](https://github.com/pactflow/pact-protobuf-plugin)).
- **Self-hosting:** open-source Pact Broker ([repo](https://github.com/pact-foundation/pact_broker)).
  PactFlow (SmartBear) is the commercial broker; bi-directional contract testing is
  PactFlow-only ([FAQ](https://pactflow.io/faq/), *snippet*).
- **License:** MIT.

## Where Rigel differs

Facts about Rigel are from `docs/features.toml` and the code on 2026-12-02; see
[PROJECT_AUDIT.md](PROJECT_AUDIT.md) for what is done, partial or missing.

1. **Native GPU desktop app, not Electron or a webview.** Bruno and Insomnia are Electron;
   Hoppscotch and Yaak are Tauri. Rigel's gpui prototype started in 182 ms vs 1,623 ms for
   the same prototype in Tauri ([ADR 0001](decisions/0001-gui-toolkit-gpui.md)). The shipped
   app still has to prove its budgets again.
2. **Fully open source with no paid edition.** Postman is proprietary; Bruno, Insomnia and
   Hoppscotch gate team, git-UI or SSO features; Yaak requires a paid license for work use of
   its binaries. Rigel has no license-gated features, no account and no telemetry
   ([ADR 0004](decisions/0004-apache-2-fully-open-source.md)).
3. **End-to-end scope in one tool.** API clients stop at the HTTP response. Rigel puts
   capture servers (mail, webhooks, SMS and push; `crates/rigel-capture`), mocks
   (`crates/rigel-mock`) and, planned, database assertions, message assertions and a
   Playwright step into the same collection and report
   ([ADR 0005](decisions/0005-end-to-end-testing-focus.md)). The test-core features (hooks,
   `pm.eventually`, fixtures, unified report) are not built yet.
4. **Postman script compatibility with a sandbox by default.** Rigel runs `pm.*` scripts in
   QuickJS with no file or process access; Bruno's Developer Mode and Postman's sandbox take
   different trade-offs. Hurl deliberately has no scripting.
5. **Broad protocols in one binary:** HTTP, gRPC, WebSocket, SSE, Socket.IO, GraphQL
   subscriptions and Kafka (with Schema Registry) are done; MQTT, AMQP, NATS and SOAP are
   planned. None of the protocol lists fetched for the other clients mentions Kafka.
6. **AI agents as a first-class client.** `rigel mcp` gives agents saved requests with
   secrets masked, policy guardrails and an audit log ([docs/ai.md](ai.md)). Yaak's CLI is
   agent-friendly but this survey found no equivalent policy or masking layer.
7. **Git-native files like Bruno, Yaak and Postman v3**, but TOML, one file per request,
   with request-level diffs and Git operations in the free app.

Where Rigel is behind: maturity and user base; desktop panels are not verified in a running
app; no published releases or installers; no plugin ecosystem yet (Insomnia, Yaak, HTTPie,
k6 and Pact have one); no property-based testing (Schemathesis); no load testing at k6's
level; no contract broker (Pact).

## What to integrate rather than rebuild

Following the "integrate, don't rebuild" rule in `REQUIREMENTS.md`:

| Need | Integrate | How | Planned in |
|---|---|---|---|
| Browser steps | **Playwright** | run `npx playwright test --reporter=json` as a subprocess; fold the JSON results (and trace links) into Rigel's report; pass Rigel variables (base URL, tokens, run id) as environment variables | wave 8 lane R (`test.browser`) |
| Generated negative tests | **Schemathesis ideas** | do not embed Python; borrow its approach: derive positive, missing-field, invalid-type, boundary and enum cases from the OpenAPI schema, emit them as editable Rigel request files, and attach a curl reproducer to every failure | wave 8 lane S (`test.generate`) |
| Contract testing | **Pact files** | verify a provider against existing Pact JSON contracts, and validate responses against OpenAPI; interoperate with a Pact Broker rather than build one | wave 8 lane R (`test.contract`) |
| Real dependencies (DB, broker, mail) in CI | **Testcontainers / docker compose** | Rigel connects to whatever is running; document compose recipes; Rigel's own default tests stay Docker-free | docs; opt-in live suites |
| Mail capture for teams already on **Mailpit** | Mailpit REST API | `rigel-capture` covers the default case; optionally read an existing Mailpit inbox through its API so teams keep their setup | not planned yet |
| Load testing | **k6** | keep Rigel's `run.perf` to light smoke/perf checks; export collections to k6 scripts for real load tests (k6 is AGPL, so integrate as an external tool only) | wave 8 lane F (`run.perf`) |
| Plain-text file tests | **Hurl** | importer from `.hurl` files is a cheap way to win Hurl users | not planned yet |
| Observability assertions | Loki, Elasticsearch, OpenTelemetry back ends | query over HTTP, do not run a tracing store | wave 8 lane R (`test.observability`) |
