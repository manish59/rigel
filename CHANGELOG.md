# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed (breaking)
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
- Git and GitHub integration: clone, pull with request-level changes, push.
- MCP server for AI agents with policies, secret masking and an audit trail.
- Self-hosted team server: orgs, RBAC, API tokens, OIDC SSO and a hash-chained audit log.
- Desktop app (gpui) with light and dark themes, command palette and session restore.
