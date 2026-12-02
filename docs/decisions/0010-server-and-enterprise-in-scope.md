# 0010. Server and enterprise in scope; desktop-first, lean baseline

- **Status:** accepted (2026-12-02)
- **Supersedes:** [0006](0006-defer-server-and-enterprise.md)
- **Sources:** `REQUIREMENTS.md` ("Product focus"), `docs/tasks/wave9-server.md`,
  `docs/tasks/wave8.md` (lanes Y and E+)

## Context

Decision 0006 deferred the team server and enterprise features. The same day the user reversed
it ("dont defer anything"). They also set the direction: a desktop-first, Rust-powered testing
platform that stays lean for individual developers and still supports large enterprise setups.

## Decision

- Every `srv.*` and `ent.*` feature is built, open source under Apache-2.0, self-hostable and
  able to run air-gapped. There are no paid gates.
- The server is optional. Local use never needs a server, account, telemetry, background
  service, database or container.
- Simplest architecture: one server binary plus Postgres, plus runner binaries. No
  microservices and no required message broker.
- Optional client capabilities (databases, messaging, capture, browser, perf, enterprise
  client) are modules behind cargo features or plugins. Heavy runtimes are provisioned on
  first use. Size, startup and memory budgets are enforced in CI.

## Consequences

- Wave 9 (11 server lanes) runs alongside wave 8. S1 (sign-in, closing the account takeover)
  goes first, then S3 (authorization and tenancy).
- Lane Y adds feature flags and budgets before more protocol and driver crates bloat the
  default build. The MQTT/AMQP/NATS lane alone added 3.4 MB to `rigel`.
- Until S1 merges, the server on `main` must not be deployed.
