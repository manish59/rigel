# Rigel architecture

## Goals, in priority order

1. **Fast and light.** A native app, not a browser in disguise. Many tabs and
   huge responses must stay smooth. See [Performance budgets](#performance-budgets).
2. **Local-first, no forced login.** Works offline; your data stays on disk in
   git-friendly files. Team features come from a server *you* host.
3. **Postman-compatible where it counts.** Import Postman collections, and run
   their `pm.*` scripts unchanged.
4. **Enterprise-ready, open source.** SSO, RBAC, audit, self-hosting, all Apache-2.0.

## System overview

```
 Desktop app (native Rust, GPU UI)        Web UI (TypeScript, served by server)
   └─ rigel-engine in-process                └─ requests run on runner agents
            │  optional sync                          │ REST + WebSocket
            ▼                                         ▼
 ┌───────────────────── rigel-server (axum + Postgres) ─────────────────────┐
 │ teams · RBAC · SSO · SCIM · audit · secrets · git · scheduler · mocks    │
 └───────────────────────────────┬──────────────────────────────────────────┘
                                 │ job queue
                Runner agents (rigel-engine + script sandbox), anywhere
```

**One engine everywhere.** The same `rigel-engine` runs in the desktop app,
the `rigel` CLI, and server-side runner agents. A browser cannot send arbitrary
HTTP (CORS, no client certs, no raw sockets), so the web UI executes requests
through a runner agent.

## Crates

| Crate | Status | Responsibility |
|---|---|---|
| `rigel-model` | ✅ | Collection / folder / request / environment types; TOML on-disk format |
| `rigel-script` | ✅ | `ScriptEngine` trait, JSON contract, QuickJS engine with the `rigel.*` API (alias `pm.*`) |
| `rigel-engine` | ✅ | Interpolation, HTTP (reqwest/rustls), auth schemes, runner |
| `rigel-import` | ✅ | Importers behind `trait Importer` |
| `rigel-k8s` | ✅ | Kubeconfig profiles, resources, logs, exec and port-forward; read-only by default (ADR 0050) |
| `rigel-cli` | ✅ | `rigel run / import / new`; CLI, JSON, JUnit reporters |
| `rigel-codegen` | planned | Code generators behind `trait CodeGen` |
| `rigel-protocols` | planned | GraphQL introspection, WebSocket, gRPC, SSE, MQTT |
| `rigel-vcs` | planned | gitoxide: branch, commit, semantic collection diff/merge |
| `rigel-desktop` | planned | Native UI (gpui or iced — decided by benchmark spike) |
| `rigel-server` | planned | axum + Postgres; teams, SSO, RBAC, audit, sync, scheduler |
| `rigel-agent` | planned | Runner agent: pulls jobs, streams results |

## On-disk format (git-native)

```
my-api/
  rigel.toml              collection: name, variables, auth, scripts
  environments/dev.toml   one file per environment (secret values never written)
  users/                  folder
    folder.toml           optional: display name, order, auth, scripts
    get-user.req.toml     one request per file
```

One small file per request keeps diffs readable and merge conflicts local.
Example request:

```toml
name = "Create user"
seq = 2
method = "POST"
url = "{{base_url}}/users"

[body]
type = "json"
text = """
{ "name": "{{user}}" }
"""

[scripts.tests]
lang = "js"
code = """
pm.test("created", () => pm.response.to.have.status(201));
"""
```

`format = 1` in `rigel.toml` versions the format. Unknown future script
languages (`lang = "python"`) already parse; engines report them unsupported.

## Execution pipeline (per request)

1. Build the **script view** (URL + params, headers, raw body; uninterpolated).
2. Run **pre-request scripts**: collection → folders → request. Scripts may
   change variables and the request, skip it, or jump (`setNextRequest`).
3. **Prepare**: interpolate `{{vars}}` (precedence run values > data > environment,
   ADR 0030), encode the body, apply simple auth.
4. **Auth hook** (`auth::apply`): OAuth2 token, SigV4 signature, JWT.
5. **Send** (reqwest + rustls, shared cookie jar and connection pools).
6. On **401**, `auth::challenge` may return a retried request (Digest, OAuth2 refresh).
7. Run **test scripts**: collection → folders → request.

## Scripting

- Contract: `ScriptInput` (variables, request, response, info) → `ScriptOutput`
  (variables, request, tests, console, flow control) as JSON. Language-neutral.
- JavaScript: QuickJS via `rquickjs`; fresh runtime per script (<1 ms),
  memory cap (64 MB) and timeout (5 s) enforced; no fs/network/process access.
  `pm.*`, Chai-style `pm.expect`, legacy `postman.*`/`tests[]` are a JS prelude.
- Python (future): CPython compiled to WASI, run in wasmtime, same contract.

## Performance budgets

| Metric | Budget |
|---|---|
| Cold start to usable window | < 300 ms |
| RSS with 100 open tabs | < 250 MB |
| Tab switch | < 16 ms (one frame) |
| Open a 50 MB JSON response | < 1 s, then 60 fps scroll |
| Idle CPU | ~0% |
| CLI: 1,000 requests to localhost | < 2 s |
| **App open → sidebar + restored tabs visible** (10k-request workspace, 50 tabs) | **< 150 ms**, warm cache |
| Workspace index load (10k requests, warm) | < 20 ms |
| Restore session state (50 tabs) | < 10 ms |
| Open a restored tab (parse request + map cached response) | < 5 ms (any body size) |
| Background re-validation of 10k files | < 150 ms, off the UI thread |

Startup rules: draw the window before touching disk; render the sidebar from a
binary **workspace index** (validated in the background by mtime/size, parsed in
parallel only where changed); restore **session state** (tabs, drafts, scroll)
but parse only the active tab; cached responses are memory-mapped, never copied
eagerly.

UI rules: a tab is a small struct, only the active tab renders; response bodies
live in off-heap buffers, and only visible lines are laid out and highlighted;
all I/O and scripts run off the UI thread.

## Decisions log

| Decision | Choice | Why |
|---|---|---|
| Desktop UI | Native GPU (gpui preferred; spike to confirm) | Electron/webview is the bloat we're replacing; WebKitGTK is slow on Linux |
| Web UI | Separate TypeScript app | Team/admin features in browser; desktop is the power tool |
| Scripting | JS (QuickJS) now, Python (WASM) later | Postman compatibility; sandboxable; tiny |
| Storage | TOML, one file per request | Readable diffs, git-native collaboration |
| TLS | rustls | Memory-safe; FIPS mode possible via aws-lc-rs |
| License | Apache-2.0 | Maximal adoption, enterprise-friendly |
| Server | axum + Postgres, Docker-first | Self-hosted like Jenkins |


## AI-native layer (planned)

Agents can already call HTTP APIs directly with curl. Rigel only earns a place
in the middle if it measurably makes agents **cheaper, safer and more
observable**:

| Value | Mechanism |
|---|---|
| Fewer tokens | `rigel mcp` returns status, timing and a compact schema/shape of the body with a handle; the agent pulls only the fields it needs (JSONPath/jq). Saved requests are invoked by name, so the agent doesn't re-write URLs, headers and auth every time. |
| Secrets never reach the model | Auth (OAuth flows, signing, vault secrets) is applied inside Rigel; the agent only sees `{{token}}`-style references. |
| Guardrails | Per-agent policies: host allow-lists, method/environment rules, approval prompts, rate limits. |
| Observability | Every agent call lands in history tagged with the agent's identity, replayable and diffable in the GUI, and goes to the audit log on the server. |
| Reviewable work | Agents author requests and tests as plain files; humans review them in the GUI or as a pull request. |

These claims are proven with a published benchmark (`ai.benchmark`) of the
same agent tasks run via raw curl and via Rigel MCP, comparing tokens, cost
and success rate.

## Event-streaming clients (planned)

Kafka uses `rdkafka` (librdkafka, the industry-standard client, with full
SASL/TLS/MSK IAM support) behind a `trait StreamClient`. The same UI also
serves MQTT, AMQP, NATS, Redis streams and cloud queues. Message lists use the
same virtualized viewer as HTTP responses.


## Decision: desktop UI framework = gpui (2026-12-02)

Measured with the same prototype and benchmark (`docs/spikes/`), macOS, release builds:

| | gpui | iced | Tauri |
|---|---|---|---|
| Startup | **182 ms** | 742 ms | 1,623 ms |
| RSS, 200 tabs | **84 MB** | 97 MB | 212 MB (tree) |
| Load 50 MB JSON | **114 ms** | 250 ms | 1,132 ms |
| Frame p99 while scrolling | 16.8 ms | 17.2 ms | 45 ms (30 Hz cap) |
| Idle CPU | **0.01%** | 0.4% | 1.1% |

gpui also has the strongest editing story (gpui-component editor: tree-sitter,
undo, IME). Conditions: **must build on stable Rust** (pin compatible
gpui/gpui-component revisions; no nightly), and keep behaviour in
`rigel-app-core` so the UI layer stays thin and replaceable.
