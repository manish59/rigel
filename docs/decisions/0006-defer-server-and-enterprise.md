# 0006. Team server and enterprise features deferred

- **Status:** superseded by [0010](0010-server-and-enterprise-in-scope.md) (2026-12-02)
- **Sources:** `REQUIREMENTS.md` ("Out of scope for now"), `docs/tasks/wave8.md` (header),
  `docs/server.md`, `docs/features.toml` (`srv.*`, `ent.*`)

## Context

`crates/rigel-server` was built in batch 5: axum and Postgres, with orgs, RBAC, tokens, OIDC
SSO and a hash-chained audit log. Its review found serious defects, including a cross-org
account takeover through per-org OIDC providers. The catalog still lists open defects:
`srv.core` (5), `ent.oidc` (3), `ent.rbac` (4) and `ent.audit` (4). Fixing and finishing the
server competes with the end-to-end testing focus ([0005](0005-end-to-end-testing-focus.md)).

## Decision

Server and web (`srv.*`) and enterprise (`ent.*`) work is **out of scope until a separate
discussion**. The existing crate stays in the workspace. The security fixes and the GitHub
sign-in work are parked on branch `worktree-agent-ab2d4baa4c6e12f42` (unreviewed WIP).

## Consequences

- `rigel-server` on `main` must not be deployed: it has known, unfixed defects. `SECURITY.md`
  and `docs/PROJECT_AUDIT.md` say so.
- Its dependencies stay in `Cargo.lock`: `sqlx`, `openidconnect` → `oauth2` → `reqwest 0.12`,
  `rsa 0.9` and `chrono`. Two `cargo deny` advisory ignores (RUSTSEC-2023-0071,
  RUSTSEC-2026-0543) exist for them.
- When the work resumes, enterprise features must follow
  [0004](0004-apache-2-fully-open-source.md): self-hostable, able to run offline, no paid gate.
