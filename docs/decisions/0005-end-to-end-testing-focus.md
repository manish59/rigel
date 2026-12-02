# 0005. Product focus: end-to-end testing of full-stack apps

- **Status:** accepted (2026-12-02)
- **Sources:** `REQUIREMENTS.md` ("Product focus"), `docs/tasks/wave8.md` (lanes P, Q, R, N,
  S, T, U)

## Context

By wave 7 Rigel had broad Postman parity: HTTP, every auth scheme, gRPC, realtime protocols,
Kafka, importers, codegen and MCP. Parity alone competes head-on with mature, free clients
(Bruno, Hoppscotch, Yaak, Insomnia). Teams testing full-stack apps today glue together an API
client, a SQL client, a mail catcher (Mailpit), a webhook catcher, Testcontainers, Playwright
and custom scripts, and end up with several reports.

## Decision

Rigel is **one tool for end-to-end testing of full-stack applications**. One collection can:
1. seed data;
2. call the API;
3. wait for asynchronous effects;
4. assert on the database, queues, mail, webhooks, SMS, file storage, logs and traces;
5. clean up, and produce one report in the app, the CLI and CI.

Features are judged by the rules in `REQUIREMENTS.md`: testing first; integrate, don't
rebuild; capture what the app sends out; fast and native; safe by default; fully open source;
two ways to write tests (visual and code-first) on one engine.

## Consequences

- Priorities change (`docs/tasks/wave8.md` launch order). First come the test core (hooks,
  `pm.eventually`, fixtures, isolation, flaky handling), the capture servers
  (`crates/rigel-capture`, merged), database drivers and assertions, the unified report and
  the plugin system. Desktop polish, API design and the AI assistant move later.
- Database support exists for tests (query, assert, fixtures). It is not a full admin tool.
- Browser steps run Playwright as a subprocess instead of a built-in browser.
- New security surface: local listeners, database credentials, writes to real systems. See
  the threat model in `SECURITY.md`.
