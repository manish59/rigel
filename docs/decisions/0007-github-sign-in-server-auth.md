# 0007. GitHub sign-in as the default server login

- **Status:** accepted, **paused** together with the server
  ([0006](0006-defer-server-and-enterprise.md))
- **Sources:** `docs/tasks/server-github-sso.md`

## Context

The batch-5 review of `rigel-server` found a cross-org account takeover. The root cause: any
org could configure its own OIDC identity provider, and the server trusted the email that
provider asserted across the whole instance.

## Decision

Logins come only from providers that the **server operator** configures once, with **GitHub
OAuth** as the default. Accounts are keyed by the provider's stable user id, never by email.
Team access can be mapped from GitHub orgs and teams.

Per-org OIDC stays behind `RIGEL_ENTERPRISE_ORG_SSO=false` (off by default; its routes return
404). It comes back later for enterprise, together with DNS-verified domains.

These fixes from the parked branch are kept:
- invitations that the invitee accepts;
- API tokens created only from a session;
- an outbound-request guard (https only; no private, loopback or link-local addresses after
  DNS resolution);
- audit-log fixes;
- an atomic login limiter;
- a least-privilege database role.

## Consequences

- This is the simplest secure default for open-source teams that already use GitHub: there is
  no identity provider to run.
- Air-gapped or non-GitHub deployments need the operator-level OIDC path, which is not yet
  designed.
- The implementation is unreviewed WIP on `worktree-agent-ab2d4baa4c6e12f42`. `main` still
  has the vulnerable per-org OIDC code.
