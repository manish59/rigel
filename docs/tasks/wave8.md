# Wave 8: every remaining non-server, non-enterprise feature

Decided 2026-12-02: **Server & web** (`srv.*`) and **Enterprise** (`ent.*`) features are out of
scope until further discussion. The server GitHub sign-in work is paused on branch
`worktree-agent-ab2d4baa4c6e12f42` (WIP commit, unreviewed). Everything else in
`docs/features.toml` that is not done after wave 7 is covered by a lane below.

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
