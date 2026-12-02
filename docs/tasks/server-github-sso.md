# Team server: GitHub sign-in and GitHub-mapped team access

Decided 2026-12-02. Replaces per-org identity providers as the default way to sign in to
`rigel-server`. Builds on the parked security-fix branch
`worktree-agent-ab2d4baa4c6e12f42` (commit `cd29b9e`), not on `main`'s server code.

## Why

The batch-5 review found a cross-org account takeover. Its root cause was that **any org could
configure its own OIDC identity provider**, and the server trusted the email that provider
asserted, across the whole instance. Logins now come only from providers the **server
operator** configures once, and accounts are keyed by the provider's stable user id, never by
email.

## Owned files

`crates/rigel-server/**` (src, migrations, tests), `deploy/**`, `docs/server.md`.
Allowed new dependency: none expected. GitHub OAuth is plain OAuth 2.0 plus the REST API over
the existing `reqwest`. If you find you need one, stop and report.

## Keep from the parked branch

Keep these as they are; they are independent of how people sign in:
- invitations that the invitee accepts (`POST orgs/{org}/members` creates an invitation, same
  response whether the account exists or not), accept/decline/list, `leave`;
- token creation only from a session; tokens and sessions record `auth_method` and issuer;
- outbound-request guard (https only, no private/loopback/link-local after resolution);
- audit fixes (org chain only after the membership check, throttled anonymous records,
  audit failure → 500, clipped fields);
- atomic login limiter, first-signup lock, least-privilege DB role, `_FILE` secrets,
  git-remote option guard.

## Remove or disable

- **Per-org OIDC** (`/auth/oidc/{org_slug}/login`, `/connect`, org `oidc` config, JIT by
  `allowed_domains`): keep the code behind a server setting
  `RIGEL_ENTERPRISE_ORG_SSO=false` (default **off**). When off, the routes return 404 and the
  org settings for OIDC are rejected. It comes back later for enterprise (Okta/Azure) together
  with DNS-verified domains.
- **Verified domains and the DNS resolver**: with org SSO off they are not needed. Keep the
  trait and code behind the same setting; do not add a DNS crate.

## Build

### 1. Platform login providers (operator-configured)

Config (env, `_FILE` variants for secrets), all optional:

| Setting | Meaning |
|---|---|
| `RIGEL_GITHUB_CLIENT_ID` / `RIGEL_GITHUB_CLIENT_SECRET` | GitHub OAuth app. Enables "Sign in with GitHub". |
| `RIGEL_GITHUB_URL` | Default `https://github.com`; set for GitHub Enterprise Server (API at `<url>/api/v3`). |
| `RIGEL_GOOGLE_CLIENT_ID` / `_SECRET` | Google sign-in via OIDC (issuer fixed to `https://accounts.google.com`). |
| `RIGEL_MICROSOFT_CLIENT_ID` / `_SECRET` / `RIGEL_MICROSOFT_TENANT` | Microsoft Entra ID via OIDC (issuer fixed per tenant). |
| `RIGEL_PASSWORD_LOGIN` | `true`/`false`, default `true` when no provider is set, else `false`. |

Routes: `GET /auth/{provider}/login` and `GET /auth/{provider}/callback` for
`provider ∈ {github, google, microsoft}`.
- GitHub: OAuth web flow with `state` (single-use, hashed, 10 min), PKCE S256, scopes
  `read:user user:email read:org`. Exchange the code at `<url>/login/oauth/access_token`,
  then `GET /user` and `GET /user/emails`.
- Google / Microsoft: reuse the existing OIDC validation code (PKCE, nonce, issuer, audience,
  RS256, `email_verified`) with the **fixed** issuers above. No discovery from user input.
- Also expose `GET /auth/providers` (which providers are enabled) for the web UI and the desktop
  app.

### 2. Identity model

New table `identities(user_id, provider, subject, login, email, email_verified, created_at)`,
unique `(provider, subject)`. `subject` is GitHub's numeric user id (never the login name,
which can change) or the OIDC `sub`.
- **First login** with an unknown `(provider, subject)`: create a user and identity. Store the
  provider's verified primary email for display and invitations only.
- **Never link by email.** If a user with that email already exists, refuse with
  `account_exists_connect_first` and tell them to sign in with their existing method and use
  **Connect**. `POST /auth/{provider}/connect` (session required)
  links a new identity to the current user.
- `DELETE /auth/identities/{id}` unlinks, refused if it is the last way to sign in.
- Migrate the parked branch's `users.oidc_*` columns into `identities`.

### 3. Team access mapped from GitHub

Per org, an owner may add **GitHub access rules**:
`POST /orgs/{org}/github-rules { github_org, team?: string, role }`.
- On each GitHub login (and when an owner clicks "Sync"), the server calls
  `GET /user/memberships/orgs` (and `GET /orgs/{org}/teams/{team}/memberships/{login}` for team
  rules) **with the user's own token**, and grants or revokes the org membership the rule
  describes. The highest matching role wins; rules never grant `owner`.
- Memberships created by a rule are marked `source = 'github_rule'`. Removing the rule or losing
  GitHub membership removes them at next login/sync. Manual memberships (invitations) are never
  touched by sync.
- Only an org owner who has **themselves** signed in with GitHub and is an **admin of that
  GitHub org** may create a rule for it (check `GET /user/memberships/orgs/{org}` → `role ==
  admin`). This stops an org claiming a GitHub org it does not control.
- Store the GitHub access token encrypted (existing AES-GCM helper) only long enough to sync; do
  not keep refresh tokens. If the OAuth app is configured with expiring tokens, re-sync at next
  login.

### 4. Desktop and CLI hook (for later, document only)

Document in `docs/server.md` how the desktop app (which already has GitHub device flow in
`rigel_vcs::github_auth`) will sign in to a team server: device flow → `POST /auth/github/token
{access_token}` exchanging a GitHub token for a Rigel session. Implement that endpoint (verify
the token by calling `GET /user` on the configured GitHub URL, then the same identity logic).

## Tests (wiremock for GitHub/Google/Microsoft; Postgres tests follow the crate's convention)

- GitHub web flow happy path creates user + identity; second login reuses it.
- **Takeover regression:** an existing password user `victim@corp.com`; a GitHub identity whose
  verified email is `victim@corp.com` logs in → refused with `account_exists_connect_first`,
  victim's account untouched.
- Connect links an identity only with a session; unlinking the last identity is refused.
- GitHub login name change keeps the same account (keyed by id).
- Rule sync: member of GitHub org → editor; removed from GitHub org → membership removed at
  next login; manual membership untouched; rule cannot grant owner.
- Rule creation refused unless the creator is a GitHub org admin.
- Per-org OIDC routes return 404 when `RIGEL_ENTERPRISE_ORG_SSO` is off.
- State/PKCE: reused state, wrong state, expired state are refused.
- GitHub Enterprise base URL is honoured.
- Every inverted PoC from the parked branch (F1–F4, F6) still passes.

## Gates

`cargo fmt --all`, `cargo clippy -p rigel-server --all-targets -- -D warnings`,
`cargo test -p rigel-server` (with Docker for Postgres). Commit as `server: ...`. Report:
API changes, migrations, tests with fail-before evidence for the takeover regression, gaps.
