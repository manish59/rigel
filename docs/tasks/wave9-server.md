# Wave 9: team server and enterprise, all open source

Decided 2026-12-02: nothing is deferred. The server is optional: local use never needs it, and
the simplest architecture that meets each requirement wins (one server binary + Postgres, plus
runner binaries; no microservices, no required broker). Every `srv.*` and `ent.*` feature in
`docs/features.toml` is built, open source (Apache-2.0), self-hostable and able to run
air-gapped. These lanes run alongside wave 8, within the machine's limit of about 10 builders.

Same rules as `wave6.md` and `wave7.md`. In addition:
- Every server operation enforces authorization on the server, deny by default. Never trust a
  client-supplied org id, role, permission or policy.
- Each lane adds tenant-isolation tests for what it touches: one org must never read or change
  another org's data.
- Secrets never appear in logs, exports, audit entries or job results. Each lane adds leak tests.
- Postgres tests follow the crate's existing convention. External identity providers, GitHub and
  cloud secret managers are faked with wiremock. No network.
- Dependencies: prefer maintained pure-Rust crates. Each lane lists what it may add. Anything that
  needs a C library (e.g. xmlsec for SAML) must be reported before it is added.

| # | Lane | Features | Owns | Allowed deps |
|---|---|---|---|---|
| S1 | Sign-in + invitations (resumes the paused branch `worktree-agent-ab2d4baa4c6e12f42`) | srv.signin, srv.invitations, ent.domain | `crates/rigel-server/src/{auth,oidc,providers,orgs}.rs`, migrations | none |
| S2 | Identity | ent.saml, ent.scim, ent.groups, srv.service-accounts, ent.oidc gaps (Okta, Entra ID, Keycloak, generic) | `crates/rigel-server/src/identity/**` | a pure-Rust SAML crate if one is maintained, otherwise report |
| S3 | Authorization + tenancy | ent.resource-perms, ent.rbac gaps, ent.tenancy | `crates/rigel-server/src/rbac/**`, a cross-tenant test suite | none |
| S4 | Collaboration + desktop team client | srv.workspaces, srv.sync, srv.history, srv.review, srv.comments, srv.notify, gui.team-client | `crates/rigel-server/src/collab/**`, desktop sync client in `crates/rigel-sync` | none (websocket via existing `tokio-tungstenite`/axum) |
| S5 | Control plane + private runners | srv.jobs, srv.agents, srv.runner-security, srv.artifacts (heartbeats, deadlines, recovery, artifacts) | `crates/rigel-server/src/jobs/**`, new `crates/rigel-runner` (binary: registers, pulls jobs over mTLS, runs them with `rigel-engine`) | none |
| S6 | Secrets | ent.vault, ent.secret-rotation, ent.crypto (BYOK, FIPS mode through aws-lc-rs FIPS) | `crates/rigel-server/src/secrets/**`, shares providers with wave-8 lane V | none |
| S7 | Audit + compliance | ent.audit gaps, ent.siem, ent.retention, ent.secret-scan | `crates/rigel-server/src/audit/**` | none (syslog/HTTP/OTLP sinks hand-written) |
| S8 | Governance | ent.governance, ent.policies | new `crates/rigel-policy` (shared by server, runners, CLI and MCP) | none |
| S9 | Web UI | srv.web-ui, ent.catalog | new `apps/rigel-web` (decide the stack in an ADR first and ask the user; it must reuse server APIs and the same collection format) | per ADR |
| S10 | Admin + operations | ent.admin, ent.diagnostics, ent.mdm | `crates/rigel-server/src/admin/**`, desktop managed-config loader | none |
| S11 | Deployment | ent.deploy, ent.ops, ent.airgap | `deploy/**` (Compose, Kubernetes, Helm, offline bundle scripts, backup/restore) | none in the product |

Order: S1 first; it closes the account-takeover finding. Then S3 (authorization is the base for
everything else), S2, S5, S6, S7, S8, S4, S10, S11, S9. S9 needs a user decision on the web
stack before it starts.

Follow-up for the next server lane: OpenAPI (`#[utoipa::path]`) entries for the S2 identity routes
(SAML, SCIM, groups, service accounts, OIDC presets), and tests for OIDC/GitHub group-sync wiring.
