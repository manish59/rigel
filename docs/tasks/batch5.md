# Batch 5: ten parallel tasks

Shared rules (on top of `/CLAUDE.md`):
- **Lanes:** each task owns the files listed for it. Everything else is read-only.
- **Shared files** (add only; the lead resolves merge conflicts):
  - root `Cargo.toml`: `[workspace.dependencies]` lines;
  - `crates/rigel-cli/src/main.rs`: put your subcommand's code in
    `crates/rigel-cli/src/cmd_<name>.rs`, then add one enum variant and one
    match arm in `main.rs`;
  - `crates/rigel-cli/Cargo.toml`: dependency lines.
- **New dependencies** are allowed when they are well-maintained and popular,
  and you justify each one in your report. Prefer pure Rust. Check the real
  API in `~/.cargo/registry/src` before using it.
- **Tests:** no internet in tests. Docker is available locally. Integration
  tests that need a container (Kafka, Postgres) run only when
  `RIGEL_DOCKER_TESTS=1`, and skip with a printed note otherwise. Run them
  yourself with the variable set and report the result.
- **Product rule:** Rigel has Postman's capabilities and is faster and leaner.
  No needless copies of big bodies, and no blocking on async threads.

---

## 1. `codegen`: code snippets
Owns: new crate `crates/rigel-codegen`, and `rigel-cli/src/cmd_codegen.rs`.
- **API:** `generate(req: &PreparedRequest, target: Target, opts: &CodegenOptions) -> String`,
  where `PreparedRequest` is the engine's final, fully resolved request. Also
  `targets() -> &[TargetInfo]` (id, label, language for highlighting).
- **Targets:** curl (bash and Windows cmd/PowerShell quoting), HTTPie,
  wget, Python (requests and http.client), JavaScript (fetch, axios,
  Node https), Go (net/http), Rust (reqwest), Java (java.net.http and
  OkHttp), Kotlin (OkHttp), C# (HttpClient), PHP (cURL and Guzzle),
  Ruby (Net::HTTP), Swift (URLSession), Dart (http), PowerShell
  (Invoke-RestMethod).
- **Options:** indent (spaces or tabs), follow-redirects, timeout, trim
  body, and include or omit auto headers.
- **Bodies:** every body kind generates correctly: raw, JSON, urlencoded,
  multipart (file parts reference the path) and binary. Escaping must be
  correct for each language's string literals; test hostile inputs
  (quotes, `$`, backticks, newlines, unicode, `%`).
- **CLI:** `rigel codegen <request path> --target python-requests [--env x]`.
- **Tests:**
  - A snapshot test per target.
  - For curl, Python and Node (installed locally), an **execution test**:
    run the generated snippet against a local wiremock-equivalent server
    (e.g. a tiny `std::net::TcpListener` echo) and assert that the received
    method, path, headers and body are identical. Mark these `#[ignore]` if
    the toolchain is missing.

## 2. `import-openapi`: OpenAPI 3.0/3.1 and Swagger 2.0 → collection
Owns: `crates/rigel-import/src/openapi.rs`, its tests and fixtures, and one
registration line in `rigel-import/src/lib.rs` (add only).
- Read JSON or YAML; choose a maintained YAML crate. Detect the format by
  the `openapi:` or `swagger:` key.
- `$ref` resolution:
  - Local refs, plus relative-file refs when imported from a path.
  - Detect cycles; a cyclic schema example stops at depth 3.
- **Folders** come from the first tag, or the path's first segment when
  there are no tags.
- **Request names** come from the `summary`, else the `operationId`, else
  the method and path.
- **URLs:**
  - `servers[0]` becomes a `baseUrl` collection variable, with server
    variables substituted from their defaults.
  - Path params become `Request.path_vars` (`:id` syntax).
  - Query, header and cookie params map to their fields: required ones
    enabled, optional ones disabled, with the example or default as the
    value.
- **Bodies:**
  - The request body is generated from `example`, then `examples`, then a
    schema-based example generator (types, formats, enums, `allOf`/`oneOf`/
    `anyOf` with the first branch, required properties first).
  - Content type picks the body mode: JSON, form-urlencoded, multipart or
    raw XML.
- **Security schemes → Auth:** http basic and bearer, apiKey (header or
  query; cookie produces a warning), oauth2 (each flow maps to its grant,
  with URLs and scopes) and openIdConnect (a warning plus the auth-code
  grant).
- **Unmapped constructs** produce warnings, never silent loss.
- **Tests:** fixtures for Petstore 3.0, a 3.1 spec with webhooks (warned),
  Swagger 2.0, a cyclic schema and a multi-file `$ref`. Add a round trip
  through `save_collection` and `load_collection`.

## 3. `import-export`: HAR, Insomnia, Bruno and Postman environments in; Postman and HAR out
Owns: `rigel-import/src/{har,insomnia,bruno,postman_env}.rs`, a new
`rigel-import/src/export/` module (`postman.rs`, `har.rs`), their tests and
fixtures, registration lines in `lib.rs` (add only), and
`rigel-cli/src/cmd_export.rs`.
- **HAR 1.2:**
  - Each entry becomes a request: method, URL with params, headers minus
    pseudo and hop-by-hop headers, cookies, and postData (params or text).
  - Entries are grouped into folders by host.
  - Option to drop static assets (by mime type or extension).
- **Insomnia** v4 export (JSON or YAML): workspaces, request groups,
  requests, environments (base plus sub-environments), auth types, and
  `{{ _.var }}` converted to `{{var}}`. Template tags produce warnings.
- **Bruno:** a directory of `.bru` files (write a small parser for the
  `.bru` block format: meta, get/post/…, headers, body:json, auth:*, vars,
  script:pre-request, tests), plus `bruno.json` and `environments/*.bru`.
- **Postman environment** JSON becomes an `Environment`. Secret-type
  values are blanked and marked `secret`.
- **Export:**
  - `export::postman(&Collection) -> String` writes Postman v2.1. It
    must import back through our own Postman importer with nothing lost
    (round-trip test over the existing fixtures).
  - `export::har(&[(PreparedRequest, HttpResponse)])` is used for history
    export later.
- **CLI:** `rigel export <collection> --format postman|har -o file`.
- **Tests:** a fixture per format, a round trip for each, and warnings for
  anything dropped.

## 4. `mcp`: AI-native MCP server (see ARCHITECTURE "AI-native layer")
Owns: new crate `crates/rigel-mcp`, `rigel-cli/src/cmd_mcp.rs`, and
`docs/ai.md`.
- **Transport:** use the official Rust MCP SDK (`rmcp`), with stdio
  (`rigel mcp`) and streamable HTTP (`rigel mcp --http 127.0.0.1:PORT`,
  bearer-token protected).
- **Tools:**
  - `list_collections`, `list_requests` (tree with name, method, URL,
    path), `describe_request` (with secrets masked), `list_environments`.
  - `run_request` takes `path` or `name`, `env`, `vars` overrides and
    `timeout`. It returns a **compact result**: status, time, size,
    headers (the important subset), a **shape summary** of the body, the
    first N bytes when small, and a `response_id` handle.
    - For JSON, the shape summary gives keys, types, array lengths and
      one example per array, capped at about 1 KB.
    - For text and HTML, it gives a length and a short head.
  - `get_response` takes `response_id` plus one of: a `jsonpath`, a byte
    `range`, `headers`, or a `grep` pattern. This is how an agent pulls only
    what it needs. Responses are stored in `rigel-workspace`'s
    `ResponseCache`.
  - `run_collection` takes folder, env and iterations, and returns a
    summary with test results and failures only.
  - `history` returns the agent's last N calls.
- **Secret-blind:** resolved secrets and auth headers never appear in tool
  output (masked), and `describe_request` shows `{{var}}` references, not
  values.
- **Guardrails:** a policy file at `<collection>/.rigel/agent-policy.toml`
  and/or `~/.config/rigel/agent-policy.toml`:
  - allowed hosts (globs);
  - denied methods per environment (e.g. `prod = ["DELETE", "PUT", "PATCH", "POST"]`);
  - max response bytes returned;
  - a rate limit;
  - `confirm = [...]` rules, which use MCP elicitation when the client
    supports it and are refused otherwise.

  The default policy is permissive locally, but shows the methods
  that would be blocked.
- **Observability:** every tool call is appended as JSONL to the app-data
  history (`agent` = the MCP client name from `initialize`, plus tool,
  request, status, duration, bytes returned, policy decision). It is readable
  by the GUI later.
- **Token benchmark** (`crates/rigel-mcp/benches/` or an `#[ignore]` test,
  plus a `docs/ai.md` table):
  - For 5 scripted tasks against local fixture responses (a 2 MB JSON list,
    a paginated API, an auth'd API, an HTML page, an error-debug case),
    compare the bytes and approximate tokens (chars/4) an agent would
    ingest via raw `curl -i` versus via the Rigel tools.
  - Report the savings honestly, including tasks where they are small.
- **Tests:** an in-process MCP client session (rmcp client) exercising every
  tool, policy denials, the masking guarantees (no secret substring
  anywhere in any output), and the history log.

## 5. `kafka`: Kafka client
Owns: new crate `crates/rigel-stream` (Kafka module; design a
`trait StreamClient` other brokers will implement later), and
`rigel-cli/src/cmd_kafka.rs`.
- Use `rdkafka` with the `cmake-build` feature (cmake is installed), plus
  SSL and SASL (PLAIN, SCRAM, OAUTHBEARER). Note how AWS MSK IAM would plug
  in, and implement it if feasible.
- **Operations:**
  - **Cluster:** brokers and topics (partitions, replicas, configs),
    create and delete topic (destructive, so it needs a confirm flag).
  - **Consumer groups** and their lag per partition.
  - **Consume:**
    - Start from earliest, latest, an offset, or a timestamp.
    - Stop after N messages or a duration, never committing offsets
      unless asked.
    - Filters: key and header equality, JSONPath on the value, and
      substring.
    - Output is streaming JSON lines.
  - **Produce:** key, value (from text, a file or stdin), headers,
    partition, and N copies for load tests.
- **Schema Registry:** decode and encode Confluent wire-format (magic byte
  plus schema id) for Avro (`apache-avro`), Protobuf (`prost-reflect`) and
  JSON Schema, with schemas fetched and cached from the registry URL
  (basic auth and bearer).
- **CLI:** `rigel kafka topics|groups|consume|produce|describe --brokers … [--sasl …]`,
  plus a connection profile in collection files (`kafka/*.kafka.toml`)
  so connections are saved like requests.
- **Tests:**
  - Unit tests for filters and wire-format codecs (Schema Registry mocked
    with wiremock).
  - A docker integration test (Redpanda or `apache/kafka` image) for
    produce, consume (offset/timestamp), group lag, and Avro end to end.

## 6. `realtime`: WebSocket, SSE, Socket.IO, GraphQL subscriptions
Owns: new crate `crates/rigel-realtime`, and `rigel-cli/src/cmd_ws.rs`.
- **WebSocket** (`tokio-tungstenite`, rustls):
  - Connect with headers, subprotocols, auth (reuse `rigel-engine`
    header building where possible) and a TLS verify toggle.
  - Send text, JSON or binary (base64/hex input); receive into a
    bounded, time-stamped message log.
  - Ping/pong, close codes, and auto-reconnect as an option.
- **SSE:** a spec-compliant parser (`event`, `data` multi-line, `id`,
  `retry`, comments), with reconnect using `Last-Event-ID`.
- **Socket.IO v4** over Engine.IO v4 WebSocket transport (no polling
  fallback needed): connect to a namespace, emit with acks, and listen to
  events.
- **GraphQL subscriptions:** the graphql-transport-ws protocol (connection
  init, subscribe, next, complete).
- **Model:** saved messages and connections live as files, like requests
  (`*.ws.toml`). Design a minimal type in this crate; it moves to
  `rigel-model` later.
- **CLI:** `rigel ws <url> [-H …] [--send text]…`, `rigel sse <url>`.
- **Tests:** local in-process servers (tokio-tungstenite server, an axum SSE
  endpoint, a minimal Engine.IO handshake server, a graphql-ws mock) covering
  each protocol, reconnect and the parser edge cases.

## 7. `grpc`: gRPC client
Owns: new crate `crates/rigel-grpc`, and `rigel-cli/src/cmd_grpc.rs`.
- **Libraries:** `tonic` for transport; `prost-reflect` with dynamic
  messages; `protox` to compile `.proto` files in pure Rust (with
  import paths).
- **Schema sources:** server reflection (v1 and v1alpha) or local `.proto`
  files.
- **Calls:** list services and methods; unary, server-streaming,
  client-streaming and bidirectional calls, with JSON ↔ protobuf via
  prost-reflect's serde.
- **Connection options:** metadata, deadlines, TLS (custom CA, client cert)
  and plaintext h2c.
- **Status display:** gRPC status code, message and details.
- **Example messages:** generate an example request JSON from the message
  descriptor (for the editor).
- **CLI:** `rigel grpc list|describe|call <addr> <service/method> -d '{json}' [--proto f --import-path p]`.
- **Tests:** an in-process tonic server built from a test `.proto` (via
  `protox` at test time with a dynamic service, or a build.rs for the test
  only) covering all 4 call types, reflection, metadata and error status.

## 8. `net`: proxies, certificates, TLS, timing, OAuth 1.0 RSA
Owns: `crates/rigel-engine/src/http.rs` (client building and send),
`crates/rigel-engine/src/net/` (new), `auth/oauth1.rs` (RSA-SHA* only,
reusing `auth/pem.rs`), and new model types in `crates/rigel-model/src/lib.rs`
(add a `NetworkSettings` struct and field; do not change existing types).
- **Proxies:**
  - HTTP, HTTPS and SOCKS5, with auth.
  - `NO_PROXY` lists and system env proxies (`HTTP(S)_PROXY`,
    `ALL_PROXY`, `NO_PROXY`).
  - Per-collection settings.
  - PAC files are optional; if done, use a JS-free subset or the existing
    QuickJS engine, and say which.
- **Certificates:**
  - Custom CA bundles (PEM) added to or replacing the roots.
  - Client certificates (PEM cert+key or PKCS#12 with password) per host
    pattern (mTLS).
- **TLS and protocol:** minimum TLS version, HTTP/1.1-only and HTTP/2
  prior-knowledge options.
- **Timing breakdown:** DNS, TCP connect, TLS handshake, time to first
  byte, download. Implement with a custom hyper-util connector or resolver
  wrapper that records phases per request. Connections that were reused
  report 0 for the connect phases. Add the fields to `HttpResponse`
  (additive).
- **Client cache:** keyed by all settings that affect the client.
- **OAuth 1.0 RSA-SHA1/256/512** via `auth/pem.rs`. Test against the RFC 5849
  RSA example if available, else verify with the public key.
- **Tests:**
  - Local proxies: write a minimal CONNECT proxy, and use a SOCKS5 server
    crate or a minimal one.
  - mTLS: an in-process rustls server requiring client auth, with certs
    generated by `rcgen` at test time.
  - A custom CA with a self-signed server.
  - Timing phase presence and monotonicity.
  - Proxy auth.

## 9. `scripting-plus`: Postman sandbox parity
Owns: `crates/rigel-script/**`, plus the script-invocation section of
`crates/rigel-engine/src/runner.rs` for `pm.sendRequest` wiring (keep the
change minimal and documented).
- **`pm.sendRequest(req, cb)`** in both string and object forms (callback
  and promise style). It is implemented through a host callback
  (`trait ScriptHost` passed in the input context, or similar; design it).
  The runner executes the request with the engine (same cookies, TLS and
  proxy settings) under the script deadline. Limit sends per script (default
  20).
- **`require()`** for Postman's sandbox libraries: `lodash`, `moment`,
  `crypto-js`, `uuid`, `chai`, `ajv`, `tv4`, `xml2js`, `csv-parse/lib/sync`,
  `atob`, `btoa`, and `cheerio` if size allows.
  - Bundle the real MIT/BSD-licensed builds as vendored minified JS under
    `crates/rigel-script/vendor/`, with LICENSE files.
  - Compile each one to bytecode once per process and load it lazily
    on first `require`.
  - Report the binary size delta and the first-require cost.
  - Unknown modules throw "module not available".
- **Other `pm.*` APIs:**
  - `pm.cookies` (get, has, toObject, and the jar API backed by the
    engine's cookie jar through the host).
  - `pm.visualizer.set(template, data)`, carried in `ScriptOutput` for the
    GUI.
  - `pm.execution.skipRequest` and `pm.execution.setNextRequest` aliases.
  - `pm.iterationData`, `pm.info` (requestId, iterationCount).
  - `pm.request.url` object methods (`getQueryString`, `addQueryParams`),
    `pm.response.json()` caching, `pm.response.to.have.jsonSchema` (via ajv).
  - Keep the existing performance (≈0.4 ms per script, measured with the
    existing perf test) for scripts that don't require libraries.
- **Tests:** each API and library (a smoke call each), `sendRequest` against
  wiremock (including inside async tests), the send limit, the deadline,
  and isolation (a library's global mutations don't leak between runs).

## 10. `server-foundation`: self-hosted team server (enterprise tier 1 base)
Owns: new crate `crates/rigel-server` (lib + bin `rigel-server`),
`deploy/` (Dockerfile, docker-compose with Postgres) and `docs/server.md`.
- **Stack:** axum, sqlx (Postgres, compile-time-unchecked queries so CI
  doesn't need a DB, migrations embedded), tower-http (tracing,
  compression, CORS off by default), and argon2 for local passwords.
- **Domain:**
  - orgs → teams → users;
  - workspaces, owned by an org, optionally linked to a git remote (the
    server stores metadata only; content lives in git via `rigel-vcs`
    later);
  - roles: org owner, admin, member, viewer, plus workspace roles editor
    and viewer;
  - **RBAC** enforced in one middleware or extractor layer, with a
    policy table test.
- **Auth:**
  - Local accounts and sessions (secure, httpOnly, SameSite=strict cookies).
  - Personal API tokens: hashed at rest, scoped, with expiry.
  - **OIDC login** (`openidconnect` crate): discovery, PKCE, state and
    nonce, JIT provisioning, domain allow-list, and "enforce SSO" per org.
- **Audit log:** an append-only table, **hash-chained** (each row stores
  the hash of the previous one), recording every mutating API call and
  login. It has a verify endpoint and CSV/JSON export.
- **API:** REST under `/api/v1`, with an OpenAPI document served at
  `/api/v1/openapi.json` (utoipa) and health/ready endpoints.
- **Security:**
  - CSRF protection for cookie auth.
  - Rate limiting on login.
  - Secrets come from env or a file, never logged.
  - Structured JSON logs.
- **Tests:**
  - Unit tests for RBAC and audit chaining.
  - Docker-gated integration tests against Postgres
    (`RIGEL_DOCKER_TESTS=1`, `testcontainers` or a `docker run` helper)
    covering signup and login, token auth, RBAC denials, audit chain
    verify, and OIDC against a mock IdP (wiremock serving discovery, JWKS
    and token endpoints, with an RS256 id_token signed at test time).
