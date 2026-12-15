# Rigel team server

> **Paused; not part of 1.0; do not deploy.** Work on the team server stopped
> ([ADR 0019](decisions/0019-git-native-team-mode.md)). The code and its tests stay in the
> repository, but no release ships a server package or image, and `SECURITY.md` says the
> version on `main` is not safe to deploy. This page documents the code as it is, for
> contributors.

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
| `RIGEL_ENTERPRISE_ORG_SSO` | `false` | Enable per-org OIDC providers and DNS-verified domains (routes return 404 when off) |
| `RIGEL_OUTBOUND_ALLOW` | empty | Comma-separated exact hosts, IPs or CIDRs (min /8 or /16) exempt from the private-address outbound guard, e.g. a GitHub Enterprise Server on an internal address. Exact match only: wildcards and catch-all networks are rejected at startup; https is still required |
| `RIGEL_ALLOW_INSECURE_IDP` | `false` | Development only: allow an `http` loopback IdP |
| `RIGEL_MIGRATE_DATABASE_URL` | unset | Optional owner-role URL used only for migrations, so `RIGEL_DATABASE_URL` can be the least-privilege `rigel_app` role (see `deploy/postgres-init`) |
| `RIGEL_LOGIN_MAX_ATTEMPTS` / `RIGEL_LOGIN_WINDOW_SECS` | 5 / 900 | Failed-login lockout (per IP and per account) |
| `RIGEL_LOG` | `info` | `tracing` filter; logs are JSON |

## Roles, the permission matrix and resource grants

Org roles: `owner`, `admin`, `team_admin`, `developer`, `viewer`, `auditor`,
`service_account`. They are not a hierarchy; the single matrix in
`rbac/matrix.rs` (actions x roles, deny by default) is the only place a role is
mapped to permissions. **Rename note:** `developer` is the former `member` role.
The wire/database name stays `member` for API compatibility; `developer` is
accepted as an input alias. Existing rows need no rewrite (migration
`0030_rbac_roles_and_grants.sql` only widens the role CHECKs).

| Role | Summary |
|---|---|
| owner | everything, incl. org settings and SSO |
| admin | members, teams, workspaces, runners, grants, audit; cannot touch owners |
| team_admin | manages membership of *their own* teams; manages a workspace only where a team they belong to holds an explicit workspace `admin` grant; cannot delete workspaces |
| developer | creates workspaces; reads, writes and runs inside granted workspaces |
| viewer | reads everything (org-wide) but never edits or runs; no secret use |
| auditor | audit log and metadata only (no collection/environment content, no secret use) |
| service_account | API tokens only (a session is refused); only what the token scope allows; no member/team/audit access, no secret writes |

Workspace and resource roles: `viewer` (read), `editor` (read, write, run) and,
for team grants only, `admin`. Evaluation order in `rbac::authorize`: (1) org
membership from the **path** org id (else 404), SSO enforcement; (2) token
scope; (3) the matrix is the ceiling; (4) a workspace level derived from grants:
org-wide roles are fixed (viewer/auditor read, owner/admin admin), developers
and service accounts top out at editor, and only a team_admin honours a
team-held `admin` grant; (5) per-resource grants (collection, environment,
secret, runner) **only narrow**: once a resource has any grant it is
restricted, and everyone except owners, admins and auditors keeps the lesser of
their workspace level and their own grant (none = 404). A grant never lifts
anyone above the matrix, e.g. a viewer with an editor grant stays read-only.

### Calling the gate (lanes S4 to S6)

Every handler that touches org data calls, before any other work:

```rust
rbac::authorize(&st, &ctx, Action::CollectionWrite,
    &ResourceRef::Collection { org, ws, id }).await?;   // org, ws, id come from the URL path
```

- Never read an org or workspace id from a request body (a test fails if a
  `Deserialize` request struct has such a field).
- Actions exist for collections, environments, secrets (`SecretRead` = metadata,
  `SecretWrite`, `SecretUse` = resolve a value at run time) and runners
  (`RunnerRead`, `RunnerUse`, `RunnerManage`). Add new actions to the matrix, never inline checks.
- `authorize` verifies the workspace belongs to the org; the new resource table
  must still filter every query by `org_id` (and `workspace_id`).
- List endpoints must filter by what the caller can see: for workspace content,
  authorize `WorkspaceRead` first; for restricted runners/collections, exclude
  ids that have rows in `resource_grants` the caller does not hold (see
  `rbac/authorize.rs::resource_restriction` for the predicate).
- On delete of a resource call `rbac::grants::purge`.
- `tests/tenancy.rs` has a table that must list every `/orgs/{org_id}/...` route
  (it fails if one is missing); add the new routes there. The unit test
  `rbac::coverage` scans every `.route(...)` and fails if a handler neither
  calls `authorize` nor sits in the reviewed `PUBLIC`/`SELF` exemption lists.

API: `GET|PUT|DELETE /orgs/{org}/workspaces/{ws}/grants/{kind}/{resource}[/{user|team}/{id}]`
(`kind` = collection | environment | secret) and
`GET|PUT|DELETE /orgs/{org}/runners/{runner}/grants[/{user|team}/{id}]`;
managing grants needs `GrantManage` (workspace admin level; runners: org admin).
Only owners and admins may grant a team workspace `admin`; users are never
granted `admin`. Deleting a workspace needs org admin (`WorkspaceDelete`).

Other rules: non-members get 404 for org ids (no probing); unreadable
workspaces return 404; an org always keeps at least one owner; grants only go to
org members and teams of the same org (removing a member or deleting a team
deletes their resource grants).

API tokens carry a scope ceiling (`read`, `write`, `admin`) on top of the
user's role: `read` = read actions, `write` = + create/write/run/secret use,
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
- **Sign-in providers (operator-configured).** Logins come from providers the
  operator sets once; no org can bring its own identity provider unless
  `RIGEL_ENTERPRISE_ORG_SSO=true`. Settings: `RIGEL_GITHUB_CLIENT_ID/SECRET`
  (+ `RIGEL_GITHUB_URL` for GitHub Enterprise Server; its API is `<url>/api/v3`),
  `RIGEL_GOOGLE_CLIENT_ID/SECRET` (issuer fixed to accounts.google.com),
  `RIGEL_MICROSOFT_CLIENT_ID/SECRET` + `RIGEL_MICROSOFT_TENANT` (a specific
  tenant; issuer fixed per tenant), `RIGEL_PASSWORD_LOGIN` (default true only
  when no provider is set). Routes: `GET auth/providers`,
  `GET auth/{github|google|microsoft}/login|callback`,
  `POST auth/{provider}/connect`, `GET auth/identities`,
  `DELETE auth/identities/{id}`. GitHub uses the OAuth web flow with a
  single-use hashed `state`, PKCE S256 and scopes `read:user user:email
  read:org`; Google and Microsoft reuse the OIDC validation (PKCE, nonce, issuer,
  audience, RS256, `email_verified`).
- **Identities are keyed by the provider subject** (GitHub's numeric id, the OIDC
  `sub`), never by email. The first login with an unknown subject creates an
  account; if a user with that (verified) email already exists the login is
  refused with `account_exists_connect_first`: sign in with the existing method
  and use *Connect*. Unlinking is refused for the last way to sign in. When
  `RIGEL_ALLOW_SIGNUP=false`, new provider accounts are created only for the
  first user, for emails with a pending invitation, or (GitHub) once GitHub
  rules exist.
- **GitHub-mapped access.** An org owner adds rules
  (`POST orgs/{org}/github-rules {github_org, team?, role}`; roles never
  include owner; list/delete/`sync` alongside). Only an owner who signed in
  with GitHub *and* is an active admin of that GitHub org may create a rule
  (checked with the owner's own token). On each GitHub login (and on owner
  *Sync*) the server queries `GET /user/memberships/orgs` (and the team
  membership endpoint for team rules) with the user's own token and grants or
  revokes memberships marked `source = 'github_rule'`; highest matching role
  wins; manual memberships (invitations) are never touched. If GitHub rejects
  the token or is unavailable, memberships are left as they are. The token is
  stored AES-GCM encrypted (AAD = user id) so Sync can re-evaluate; unlinking
  GitHub deletes it.
- **Desktop / CLI sign-in (to be wired in the desktop app).** The desktop app
  already runs the GitHub device flow (`rigel_vcs::github_auth`); it then calls
  `POST auth/github/token {"access_token": "..."}`. The server verifies the
  token with `GET /user` on the configured GitHub URL, applies the same identity
  rules and returns a session cookie plus CSRF token (same body as password
  login). The token is verified with GitHub's check-token endpoint
  (`POST <api>/applications/{client_id}/token`, basic auth with the server's
  client id and secret), so only tokens issued to **this server's own OAuth
  app** and still valid are accepted (other apps' tokens and revoked tokens get
  401); the returned user id and login are used. The desktop device flow must
  therefore use the server's client id, which `GET auth/providers` returns as
  `github_client_id`.
- **Invite controls and domain capture (`ent.domain`).** `PATCH orgs/{org}`
  accepts `invite_by` (`admin` or `owner`) and `allowed_domains` (invitations to
  other domains are refused; without enterprise org SSO this is only an invite
  restriction, with it every domain must be DNS-verified). `domain_capture`
  (needs `RIGEL_ENTERPRISE_ORG_SSO=true` and a verified domain) makes provider
  sign-ins with a provider-verified email on that domain join as `viewer`.
- **Membership needs consent.** `POST orgs/{org}/members` creates an
  *invitation* (hashed single-use `rgi_` token, 7-day expiry, role) and returns
  the same response whether or not the email has an account. The invitee
  accepts with `POST invitations/accept {token}` from a login session whose
  email matches; only then does membership exist. Also: `GET invitations`
  (mine), `POST invitations/{id}/decline`, `GET orgs/{org}/invitations`,
  `DELETE orgs/{org}/invitations/{id}`, `POST orgs/{org}/leave` (last owner
  cannot leave). There is no mailer: the inviter delivers the token (invite
  link) out of band.
- **Verified domains (enterprise org SSO only).** `POST orgs/{org}/domains {domain}` returns a TXT
  challenge for `_rigel-challenge.<domain>`; `POST .../domains/{d}/verify`
  checks DNS (behind the `DnsResolver` trait; the shipped
  `UnconfiguredResolver` always fails until a real resolver is wired in via
  `build_state_with`). Only verified domains may enter `allowed_domains`, drive
  JIT provisioning, or cause password login to be refused for an SSO-enforcing
  org.
- **Per-org OIDC SSO** (enterprise; `RIGEL_ENTERPRISE_ORG_SSO=true`; owner-configured): discovery (issuer must match),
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

### Audit compliance (lane S7)

**Typed events.** Every record carries `event` (catalog name such as `team.create`),
`category` (`auth`, `membership`, `roles`, `tokens`, `sso_config`, `policy`, `secrets`,
`jobs`, `exports`, `admin`, `audit`), `outcome` (`success`, `denied`, `failure`), `target`,
`user_agent` and `request_id` (the `x-request-id` header is echoed; a hostile value is
replaced). The catalog is `src/audit/catalog.rs`; a test scans every `.route(` and fails when a
mutating route has no entry. **A lane that adds a mutating route adds its catalog entry** (or
lands under an existing `PREFIX_RULES` category). `GET .../audit/events` lists the catalog,
`GET .../audit/search` filters by category, event, outcome, actor, request id and time. Records
written before migration 0050 keep hash version 1 and still verify; new ones use version 2.

**Verify.** `GET .../audit/verify`, or offline:
`RIGEL_DATABASE_URL=... rigel-server audit verify [--org UUID] [--platform] [--expect SEQ:HASH]`
(exit 0 clean, 1 tampered or anchor mismatch, 2 error). Detail values are sanitised (secret
keys redacted, secret-looking strings replaced) before they are hashed or exported.

**Throttle.** Failure records (any status >= 400) are budgeted per org, then per actor inside the
org (20 per actor and 600 per org per minute; the platform chain has its own budget), so one tenant
cannot exhaust another's. Drops are counted in a bounded table and written to the org chain as
`audit.records_dropped` with the count.

**SIEM sinks** (`/orgs/{org}/siem/sinks`, owner to change, owner/admin/auditor to read): `syslog`
(RFC 5424, TCP+TLS, octet-counting, optional `ca_pem` for a private CA), `webhook`
(`x-rigel-signature: sha256=HMAC(key, "<x-rigel-timestamp>.<body>")`, 3 retries with backoff by
default), `splunk` (HEC), `otlp` (HTTP JSON logs, `<url>/v1/logs`) and `s3` (SigV4 PUT of one
NDJSON object per batch, path-style, credentials JSON `{access_key_id, secret_access_key,
session_token?}`). Credentials are AES-GCM encrypted and never returned. Destinations pass the
same outbound rules as OIDC and GitHub (https and public hosts unless `RIGEL_OUTBOUND_ALLOW` /
the dev flag). Delivery is from a transactional outbox written in the same transaction as the
audit record, so the request path never waits on a sink; delivery is at-least-once, de-duplicate
on `event_id` (`<org>:<seq>`). Failed batches back off (5 s doubling, capped at 1 h); after 8
attempts events go to `siem_dead_letter` (`GET .../siem/dead-letters`, `POST
.../siem/dead-letters/requeue`).

**Retention** (`/orgs/{org}/retention`): audit (minimum 30 days), run history and artifacts, an
optional export-before-purge (records are queued to the sinks in the purge transaction; with no
enabled sink nothing is deleted), and a **legal hold** (`PUT/DELETE .../retention/legal-hold`)
that blocks every deletion. A daily job (and `POST .../retention/purge`) deletes a prefix of
the chain, never the newest record, and stores an anchor so the rest still verifies. Other lanes
register run-history and artifact deletion with `audit::retention::register_target`.

**Secret scanning** (`rigel-secretscan`, also `rigel scan secrets <dir>`): AWS, GitHub, Slack,
Stripe, private keys, signed JWTs and high-entropy `Authorization` values, with file and line,
redacted. Per-org mode `off | warn | block` (`PUT .../secret-scan/policy`); `POST
.../secret-scan` is a dry run; upload and sync handlers call `audit::scanning::enforce`.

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

## Jobs, runners and artifacts (`srv.jobs`, `srv.agents`, `srv.runner-security`, `srv.artifacts`)

Code: `crates/rigel-server/src/jobs/**`, binary `crates/rigel-runner`, CLI `rigel run --remote`.

**Jobs.** A job is a content-addressed snapshot (a JSON bundle `{"files": {"rigel.toml": "...", ...}}`
uploaded to `POST orgs/{org}/workspaces/{ws}/job-snapshots`, at most 8 MB, text files only), an
environment name and options. States: `queued`, `claimed`, `running`, `succeeded`, `failed`,
`cancelled`, `timed_out`. The queue is the `jobs` table claimed with `FOR UPDATE SKIP LOCKED`.
Per-org concurrency (`PUT orgs/{org}/job-settings`), per-attempt deadlines, retries with
exponential backoff (`max_attempts`, `backoff_secs`; infrastructure errors always retry, failed
tests only with `options.retry_failed`), idempotency keys, cancellation and cron schedules
(`job-schedules`, UTC 5-field cron, polled by `jobs::maintenance::tick`, which `serve()` runs every
10 s and which also rides on runner polling) are server side. A schedule runs with its creator's
authority and disables itself when they lose access. Submitting needs `CollectionRun` and
`RunnerUse` on the workspace (plus `SecretUse` for secret refs); if matching runners exist but
runner grants exclude the caller, submission is refused.

**Runner identity (decision).** The server sits behind a TLS-terminating proxy, so a per-org mTLS
CA inside the server could not be enforced end to end. Runners instead use an opaque bearer token
(`rgr_...`, 256-bit, stored SHA-256 hashed) obtained by redeeming a one-time, org-scoped,
expiring registration token (`rgt_...`, `POST orgs/{org}/runner-tokens`, label-bound). The token
is checked against the database on every request, so revocation (`DELETE orgs/{org}/runners/{id}`)
takes effect on the next call and requeues the runner's jobs. Operators who want mTLS can require
it at the proxy for `/api/v1/runner/*`. Runner routes live outside the per-request audit layer
(polling would flood it); register, claim and finish are written to the org audit chain.

**Runner security.** The org always comes from the runner's row. A runner only claims jobs of its
org whose labels are covered by its own, can fetch only the snapshot of a job it holds, and every
report is fenced on the attempt number (a stale runner gets 409). Leases (60 s) are extended by
heartbeats and progress; expired leases requeue (or fail on the last attempt). Draining or disabled
runners get no work. Secrets (`PUT .../runner-secrets/{name}`, AES-GCM at rest, write-only) are
resolved at claim time and appear only in that claim response; the server scrubs logs, summaries
and artifacts against the job's secret values before storing and the runner redacts before
uploading. `jobs::secrets::set_resolver` lets the secrets lane (S6) replace the built-in store.
Runners run each job in a fresh temp dir with a fresh HTTP client and cookie jar, with
`Trust::Restricted` unless the workspace is marked trusted (`PUT .../runner-trust`, needs
workspace manage). The org policy (`policy_toml` in job settings) and `rigel-runner run --policy`
files are merged and evaluated with `Location::Runner(label)` before anything is sent, and enforced
on every send; confirmations are refused. OS-level sandboxing is not provided: run the runner in a
container or VM. Uploads are capped (artifact 8 MB, 10 per attempt, 20k log lines, 4 KB per line).

**Artifacts.** `report.json`, `junit.xml`, `report.html` per attempt, stored in Postgres or, with
`RIGEL_ARTIFACT_DIR`, as files; deleted after `artifact_retention_days` (default 30). Download needs
workspace read and is served as an attachment.

**CLI.** `rigel-runner register --url U --token rgt_... --labels a,b` then `rigel-runner run
[--policy file] [--once]`. `rigel run --remote U --org O --workspace W --server-token rgl_...
--runner-label x [--remote-secret NAME]` uploads the collection, streams the log and writes the
requested reports.
