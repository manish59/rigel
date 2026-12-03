# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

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
