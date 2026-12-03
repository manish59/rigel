# Road to 1.0

Status on 2026-12-02: 197 done, 33 partial, 70 to build (of 300 in `docs/features.toml`).
Nothing is deferred. Waves run as builder lanes, at most ~5 at once on the dev machine.
AI/MCP rows (`ai.author`, `ai.assistant`, `ai.mcp-tests`, `gui.agents`) are paused by the
owner and resume when the pause is lifted.

## Wave 1: foundation (in flight)

| Lane | Scope |
|---|---|
| Bugs | The 5 bugs found by the E2E suite (`docs/tasks/wave8.md`). |
| Services | Docker real-service suite: Kafka, Postgres, MySQL, Redis, RabbitMQ, MQTT, NATS. |
| Platforms | Linux build/test in Docker, Windows static review, native window controls, Ctrl shortcuts, CI on 3 OSes. |

## Wave 2: desktop over existing engines

| Lane | Rows |
|---|---|
| Traffic | `gui.mock`, `gui.proxy`, `gui.interceptor`, `gui.netcheck`, `gui.capture-settings`, `test.mock-verify` |
| API design | `gui.spec-editor`, `gui.spec-lint`, `gui.spec-diff`, `api.breaking`, `test.contract`, `gui.contract`, `test.generate`, `gui.testgen`, `gui.docs-site` |
| Results | `gui.reports`, `gui.flaky-history`, `gui.runner-options`, `gui.tests-window`, `gui.assertion-builder`, `gui.fixtures` |
| Safety | `gui.policy`, `gui.trust-list`, `gui.secret-refs`, `gui.secret-scan`, `gui.plugins`, `gui.oauth-tokens`, `gui.script-helpers` |
| Git | `gui.merge`, `gui.git-diff`, `gui.pr-review` |

## Wave 3: full-stack testing

`test.browser` (Playwright step), `test.storage`, `test.observability`, `gui.trace`,
`test.debugger`, `run.dag`, `run.perf`, `run.monitors`, `gui.schedules`, `api.flows`, `http.http3`.

## Wave 4: team server and enterprise (`docs/tasks/wave9-server.md`)

`srv.web-ui`, `srv.sync`, `srv.comments`, `srv.notify`, `srv.history`, `srv.review`,
`gui.team-client`, `gui.server-account`, `gui.remote-runs`, `ent.*` (vault, MDM, admin, catalog,
crypto, ops, secret rotation, deploy, air-gap, diagnostics).

## Wave 5: release

`dist.update`, `dist.sbom`, `gui.updates`, `ext.capabilities`, `run.bench`, signed installers on
all three platforms, partial rows closed, UI audit of every screen, then tag 1.0.

## 1.0 bar

- CI green on Ubuntu, macOS and Windows.
- Every screen audited (no overlap, consistent design system), every engine feature reachable in the UI.
- Pass/fail E2E pair for every request type and option; Docker service suite green.
- Signed installers and auto-update; zero open high-severity defects.
