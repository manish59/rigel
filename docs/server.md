# Rigel team server

`rigel-server` is the self-hosted team server (axum + Postgres). It stores
org/team/workspace **metadata, identities and the audit log**; collection
content lives in git. This is the Tier 1 enterprise base: SSO, RBAC, tokens,
audit, Docker deployment.

## Run it

```sh
cp deploy/.env.example deploy/.env      # fill POSTGRES_PASSWORD and RIGEL_SECRET_KEY
docker compose -f deploy/docker-compose.yml --env-file deploy/.env up --build
curl localhost:8080/readyz
```

The server binds `127.0.0.1:${RIGEL_HOST_PORT:-8080}` in compose. Terminate TLS in a reverse proxy
and set `RIGEL_PUBLIC_URL` to the https URL (this turns on `Secure` and the
`__Host-` cookie prefix). Migrations run automatically at start.

First steps against a fresh server (the first signup is always allowed):

```sh
curl -c jar -X POST :8080/api/v1/auth/signup -H 'content-type: application/json' \
  -d '{"email":"you@corp.com","password":"at-least-12-chars","name":"You"}'
curl -c jar -X POST :8080/api/v1/auth/login  -H 'content-type: application/json' \
  -d '{"email":"you@corp.com","password":"at-least-12-chars"}'   # returns csrf_token
# Mutating calls with the cookie need  -b jar -H 'x-csrf-token: <csrf_token>'
curl -b jar -X POST :8080/api/v1/tokens -H 'x-csrf-token: ...' -H 'content-type: application/json' \
  -d '{"name":"ci","scope":"write","expires_in_days":30}'         # secret shown once
curl -H 'authorization: Bearer rgl_...' :8080/api/v1/orgs        # tokens need no CSRF
```

## Configuration (environment; each also accepts `NAME_FILE=/path`)

| Variable | Default | Meaning |
|---|---|---|
| `RIGEL_DATABASE_URL` | required | Postgres URL (secret) |
| `RIGEL_SECRET_KEY` | required | base64 of 32 bytes; encrypts stored IdP client secrets (AES-256-GCM) |
| `RIGEL_PUBLIC_URL` | `http://localhost:8080` | External URL; builds the OIDC redirect URI; https enables `Secure` cookies |
| `RIGEL_BIND` | `0.0.0.0:8080` | Listen address |
| `RIGEL_COOKIE_SECURE` | derived from URL | Force the `Secure` flag |
| `RIGEL_ALLOW_SIGNUP` | `false` | Open self-service signup (first user always allowed) |
| `RIGEL_SESSION_TTL_SECS` / `RIGEL_SESSION_IDLE_SECS` | 28800 / 7200 | Absolute / idle session lifetime |
| `RIGEL_CORS_ORIGINS` | empty (CORS off) | Comma-separated allowed origins |
| `RIGEL_TRUST_PROXY` | `false` | Use the last `X-Forwarded-For` hop as client IP. **Set `true` behind a reverse proxy**: otherwise every client shares the proxy's address and the per-IP login limiter becomes a global lockout (the server logs a warning when it sees the header with this off) |
| `RIGEL_ALLOW_INSECURE_IDP` | `false` | Development only: allow an `http` loopback IdP |
| `RIGEL_MIGRATE_DATABASE_URL` | unset | Optional owner-role URL used only for migrations, so `RIGEL_DATABASE_URL` can be the least-privilege `rigel_app` role (see `deploy/postgres-init`) |
| `RIGEL_LOGIN_MAX_ATTEMPTS` / `RIGEL_LOGIN_WINDOW_SECS` | 5 / 900 | Failed-login lockout (per IP and per account) |
| `RIGEL_LOG` | `info` | `tracing` filter; logs are JSON |

## Roles and the RBAC policy

Org roles: `owner > admin > member > viewer`. Workspace roles (grants to a user
or a team; highest wins): `editor > viewer`. The policy is one pure function
(`rbac::allowed`) with an exhaustive table test, applied by the single gate
`AuthCtx::authorize`, which every org-scoped handler calls first.

| Action | viewer | member | admin | owner |
|---|---|---|---|---|
| Read org, members, teams | yes | yes | yes | yes |
| Update org settings, configure SSO / enforce SSO | | | | yes |
| Add/change/remove members (granting or touching `owner` needs owner) | | | yes | yes |
| Create/delete teams, edit team membership | | | yes | yes |
| Create workspace (creator becomes its editor) | | yes | yes | yes |
| Read workspace | all | granted only | all | all |
| Write workspace (description) | | editor grant | yes | yes |
| Manage workspace (rename, git remote, delete, grants) | | | yes | yes |
| Read / verify / export audit log | | | yes | yes |

Further rules: non-members get 404 for org ids (no probing); unreadable
workspaces return 404; an org always keeps at least one owner; workspace grants
only go to org members and teams of the same org; every query is scoped by org.

API tokens carry a scope ceiling (`read`, `write`, `admin`) on top of the
user's role: `read` = read actions, `write` = + workspace create/write,
`admin` = everything the user may do. Token management itself needs `admin`.

## Authentication

- **Sessions**: 256-bit random id in an `HttpOnly; SameSite=Strict; Path=/`
  cookie (`Secure` + `__Host-` prefix when https). Only the SHA-256 is stored.
  New session per login (no fixation); absolute + idle expiry; logout deletes it.
- **CSRF**: cookie-authenticated mutating requests must send `X-CSRF-Token`
  (returned by login and `/auth/me`; compared in constant time) and, if an
  `Origin` header is present, it must be this server's origin. Bearer-token
  requests are exempt (not ambient credentials). A bad bearer never falls back
  to the cookie.
- **Passwords**: Argon2id (12-256 chars), hashed on the blocking pool. Unknown
  and wrong-password logins are indistinguishable (a dummy hash is verified).
  Failed logins are limited per IP and per account (in-memory, per process).
- **API tokens**: `rgl_` + 256 random bits, SHA-256 at rest, shown once,
  1-365 day expiry (default 90), revocable, `last_used_at` tracked. Tokens can
  only be created from a login session (never from another token) and record
  how that session authenticated (`auth_method`, OIDC issuer).
- **Membership needs consent.** `POST orgs/{org}/members` creates an
  *invitation* (hashed single-use `rgi_` token, 7-day expiry, role) and returns
  the same response whether or not the email has an account. The invitee
  accepts with `POST invitations/accept {token}` from a login session whose
  email matches; only then does membership exist. Also: `GET invitations`
  (mine), `POST invitations/{id}/decline`, `GET orgs/{org}/invitations`,
  `DELETE orgs/{org}/invitations/{id}`, `POST orgs/{org}/leave` (last owner
  cannot leave). There is no mailer: the inviter delivers the token (invite
  link) out of band.
- **Verified domains.** `POST orgs/{org}/domains {domain}` returns a TXT
  challenge for `_rigel-challenge.<domain>`; `POST .../domains/{d}/verify`
  checks DNS (behind the `DnsResolver` trait; the shipped
  `UnconfiguredResolver` always fails until a real resolver is wired in via
  `build_state_with`). Only verified domains may enter `allowed_domains`, drive
  JIT provisioning, or cause password login to be refused for an SSO-enforcing
  org.
- **OIDC SSO** (per org, owner-configured): discovery (issuer must match),
  authorization code + **PKCE S256**, random **state** (single use, stored
  hashed, 10 min) bound to the browser by an HttpOnly cookie (login CSRF), random
  **nonce**. The ID token is validated by `openidconnect`: signature against
  the JWKS (RS256 only), issuer, audience, expiry, nonce; we also check
  `at_hash`. We require `email_verified=true` and enforce the org's domain
  allow-list. An org's IdP is controlled by the org, so the callback **never
  links an existing account by email**: an existing account gets an SSO identity
  only via `POST auth/oidc/{org_slug}/connect` while logged in (connect before
  enforcing SSO). JIT provisioning (default role `viewer`, never `owner`)
  requires a verified domain. Sessions and tokens record the issuer; for an
  `enforce_sso` org `authorize` accepts only credentials minted by that org's
  issuer, and enabling enforcement flags pre-existing tokens unusable for that
  org. Password login is never blocked globally: only per org (in `authorize`)
  or for emails on a domain the enforcing org has verified. IdP traffic is
  guarded: https only, endpoints resolving to private/loopback/link-local
  addresses are refused before any request (DNS-rebinding between check and
  connect is a residual risk; use egress filtering), discovery documents are
  cached 10 min, `/login` is rate-limited per IP and live flows are capped per
  org. IdP client secrets are encrypted with `RIGEL_SECRET_KEY`, bound to the
  org id as AAD, and never returned. Register
  `${RIGEL_PUBLIC_URL}/api/v1/auth/oidc/callback` at the IdP; start login at
  `GET /api/v1/auth/oidc/{org_slug}/login`.

## Audit log

Append-only table, **one hash chain per org** (plus a platform chain for
events outside any org, such as failed logins). Each record's SHA-256 covers a
domain tag, the previous hash and every field (length-prefixed). Appends to a
chain are serialised with a Postgres advisory lock. Recorded: every mutating
API call (including denied ones, with status), successful and failed logins
(password and OIDC), and audit exports. Detail fields never contain secrets.
Database triggers reject UPDATE/DELETE/TRUNCATE; `GET .../audit/verify`
recomputes the whole chain and returns `first_bad_seq` plus the head hash.
Only members write into an org chain; records for anonymous or failed requests
are rate-limited (20 per actor per minute, clipped) and the handler plus its
audit write run in one detached task. If the audit write fails the response
becomes a 500 (the mutation itself is already committed; logins hand out no
cookie). The chain is unkeyed: anchor the head hash externally.
Export as JSON or CSV (CSV cells are formula-injection-neutralised).

## Endpoints (`/api/v1`, OpenAPI at `/api/v1/openapi.json`)

`/healthz`, `/readyz` (root). Auth: `POST auth/signup|login|logout`,
`GET auth/me`, `GET auth/oidc/{org_slug}/login`, `POST auth/oidc/{org_slug}/connect`,
`GET auth/oidc/callback`; invitations and domains as described above.
Tokens: `GET|POST tokens`, `DELETE tokens/{id}`. Orgs: `GET|POST orgs`,
`GET|PATCH orgs/{org}`, `GET|PUT|DELETE orgs/{org}/oidc`. Members, teams,
workspaces (+ user/team grants) and audit (`audit`, `audit/verify`,
`audit/export?format=csv|json`) are nested under `orgs/{org}`.

## Known limits

No break-glass login when SSO is enforced (recover through the database); no
SCIM/SAML/MFA; the login limiter is per process (use proxy limits when scaling
out); audit tail truncation is only detectable if you record the head hash
externally; invitations are not emailed (the token is returned to the inviter);
no HMAC-keyed audit chain (use the least-privilege DB role and external anchoring).

## Tests

Unit tests run everywhere. Postgres integration tests (including OIDC against
a wiremock IdP, which needs the `openssl` CLI to mint throwaway RSA keys) run
with `RIGEL_DOCKER_TESTS=1 cargo test -p rigel-server`; they start a
`postgres:16-alpine` container and remove it afterwards.
