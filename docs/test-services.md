# Test services: plug-and-play stand-ins for the outside world

A full-stack app talks to services you do not want to set up on day one: an e-mail
provider, an SMS gateway, webhook senders, an identity provider (Google, Microsoft,
GitHub, ...) and other teams' APIs. Rigel runs local stand-ins for all of them, so you
build and test the whole app in development. Later, switching to the real provider is a
configuration change only: the same environment variables point somewhere else.

| Service | Default address | Stands in for |
|---|---|---|
| Mail | `127.0.0.1:1025` (SMTP) | SendGrid, SES, Mailgun, any SMTP server ([capture.md](capture.md)) |
| SMS | `127.0.0.1:8025` (HTTP) | Twilio, AWS SNS, FCM push ([capture.md](capture.md#sms-and-push)) |
| Webhooks | `127.0.0.1:8025/hooks` | Anything that calls your app back, and anything your app calls back |
| OAuth / OIDC | `127.0.0.1:4030` | Google, Microsoft Entra ID, GitHub, Auth0, Okta, Keycloak, Cognito, any OIDC provider |
| Mock servers | `127.0.0.1:4010` | An API you depend on, served from a collection's saved examples |

Everything binds to `127.0.0.1`. Nothing is relayed to the real providers.

## Desktop: the Test services panel

Click **Test services** (the cloud icon) on the left rail. Each service has a switch, its
status and port, and the variables to set in your app, each with a Copy button. **Copy
.env block** copies them all. **Start** brings the enabled set up; flipping a switch
while it runs restarts the set. Mail, SMS and webhooks land in the Capture inbox; the
mock server is the Mocks window's.

## Command line and CI

```sh
rigel services init              # write services/services.toml and services/oidc.toml
rigel services up                # start the enabled set in the background, print the .env block
rigel services up --only mail,oidc
rigel services status [--json]   # what runs where, and the .env block
rigel run ./collections/api --capture   # attaches to the running set: rigel.mail, rigel.oauth, ...
rigel services down
```

Without a running set, `rigel run --capture --oidc` (and `rigel capture serve --oidc`)
starts the identity provider for that run only, with the built-in users or
`--oidc-config services/oidc.toml`, and a fresh in-memory key.

`rigel services up --foreground` stays in the terminal until Ctrl-C. While a set runs,
`.rigel/services.json` (git-ignored, owner-only) holds its addresses and a local control
endpoint; `rigel run --capture` uses it so scripts see the same inbox and identity
provider as the app under test.

## Settings: `services/services.toml`

The desktop panel and `rigel services up` read the same file, so CI starts exactly what
you run locally. It lives in the project and belongs in git.

```toml
[mail]
enabled = true
port = 1025

[sms]
enabled = true

[webhooks]
enabled = true

[http]          # shared by SMS and webhooks
port = 8025

[oidc]
enabled = true
port = 4030
preset = "google"            # what the .env block shows: google, entra, github, auth0, okta, keycloak, cognito, generic
# client = "rigel-dev-client"

[mock]
enabled = false
port = 4010
collection = "collections/payments-api"   # relative to the project
```

## The fake identity provider

One server speaks OpenID Connect and OAuth 2 in the shape of several providers at once,
each under its own issuer path:

| Preset | Issuer (`OIDC_ISSUER`) | Shape |
|---|---|---|
| Google | `http://127.0.0.1:4030/google` | `/o/oauth2/v2/auth`, `/token`, `/v1/userinfo`, `/oauth2/v3/certs`, `/revoke`; claims `sub, email, email_verified, name, given_name, family_name, picture, hd, locale, azp`; opaque `ya29.` access tokens |
| Microsoft Entra ID | `http://127.0.0.1:4030/entra/<tenant>/v2.0` | `/oauth2/v2.0/authorize`, `/token`, `/logout`, `/discovery/v2.0/keys`; claims `tid, oid, preferred_username, roles, name, ver` |
| GitHub (OAuth 2, no OIDC) | base `http://127.0.0.1:4030/github` | `/login/oauth/authorize`, `/login/oauth/access_token` (form answer unless `Accept: application/json`, errors as 200), API `/user`, `/user/emails` (also under `/api/v3`); `gho_` tokens |
| Auth0 | `http://127.0.0.1:4030/auth0/` | `/authorize`, `/oauth/token`, `/userinfo`, `/.well-known/jwks.json`, `/oauth/revoke`, `/oidc/logout`; `sub = auth0|<id>`, `nickname` |
| Okta | `http://127.0.0.1:4030/okta/oauth2/default` | `/v1/authorize`, `/v1/token`, `/v1/userinfo`, `/v1/keys`, `/v1/revoke`, `/v1/introspect`, `/v1/logout`; access token `aud = api://default`, `cid`, `scp`, `groups` |
| Keycloak | `http://127.0.0.1:4030/keycloak/realms/rigel` | `/protocol/openid-connect/{auth,token,userinfo,certs,revoke,logout,token/introspect}`; `realm_access.roles`, `resource_access`, `groups`, `preferred_username` |
| Amazon Cognito | `http://127.0.0.1:4030/cognito/us-east-1_RigelTest` | `/oauth2/{authorize,token,userInfo,revoke}`, `/logout`; `cognito:username`, `cognito:groups`, `token_use` |
| Generic | `http://127.0.0.1:4030/generic` | `/authorize`, `/token`, `/userinfo`, `/jwks`, `/revoke`, `/introspect`, `/logout` |

Each OIDC preset publishes `/.well-known/openid-configuration` under its issuer. Supported:

* authorization code with PKCE (`S256`, `plain`; required for public clients),
  `response_mode` query, fragment or `form_post`; the implicit flow only with
  `allow_implicit = true`;
* grants `authorization_code`, `refresh_token`, `client_credentials`, and `password` only
  with `allow_password_grant = true`;
* client authentication `client_secret_basic`, `client_secret_post` or none (public);
* ID tokens and JWT access tokens signed RS256 with the project's key; `/revoke`
  (RFC 7009), introspection (RFC 7662), RP-initiated logout (`post_logout_redirect_uri`,
  Auth0 `returnTo`, Cognito `logout_uri`).

### The login page

The authorization endpoint shows **Rigel test login (Google-compatible)** (or the
preset's name): a plain page, no provider logos or branding, listing the test users and
a **Deny consent** button. Unknown clients and unregistered redirect URIs get an error
page, never a redirect.

### Test users and clients: `services/oidc.toml`

```toml
[settings]
allow_implicit = false
allow_password_grant = false
access_token_ttl = 3600
# hosted_domain = "example.test"          # Google `hd`
# public_url = "http://host.docker.internal:4030"   # when the app runs in Docker

[[clients]]
id = "rigel-dev-client"
secret = "rigel-dev-secret"      # a fixed dev secret, labelled as such; protects nothing
redirect_uris = ["http://localhost:3000/api/auth/callback/google"]   # empty = any loopback URI
post_logout_redirect_uris = []
public = false                   # true for SPAs / mobile: no secret, PKCE required

[[clients]]                      # private_key_jwt and the JWT bearer grant (RFC 7523)
id = "key-app"
public_key = """
-----BEGIN CERTIFICATE-----
...the app's certificate or public key (PEM); never its private key...
-----END CERTIFICATE-----
"""

[[users]]
id = "alice"
email = "alice@example.test"
name = "Alice Admin"
given_name = "Alice"
family_name = "Admin"
roles = ["admin"]
groups = ["staff"]
# password = "pw"                # for the password grant; any password when unset
[users.claims]                   # extra claims in ID tokens and UserInfo
"https://example.test/plan" = "pro"
```

Never put a real provider's client secret in this file: it is meant for git.

A client with a `public_key` authenticates with a signed assertion
(`client_assertion_type=urn:ietf:params:oauth:client-assertion-type:jwt-bearer`) or uses
the JWT bearer grant (`grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer`). The
server checks the signature (RS256, PS256 or ES256), `aud` (the token endpoint or the
issuer), `exp` (at most one hour ahead), a single-use `jti` and, with a certificate, the
`x5t` / `x5t#S256` header, as Entra ID does. A JWT bearer assertion whose `sub` is a test
user issues a token for that user, as Google domain-wide delegation does. Rigel's own
OAuth 2.0 `private_key_jwt` and `jwt_bearer` settings work against it offline.

### The signing key

Each project gets its own 2048-bit RSA key, created on first start and stored in the
per-user app config folder (`<config>/oidc-keys/<project id>.der`, owner-only), never in
the project or its repository. Tokens therefore stay valid across restarts, and a cloned
repository cannot mint tokens your machine's app trusts.

### Faults on demand

| Fault | Effect |
|---|---|
| `expired_token` | Issued ID and access tokens are already expired |
| `bad_signature` | JWTs carry a signature that does not verify against the JWKS |
| `wrong_audience` | `aud` is not your client |
| `wrong_issuer` | `iss` is not the issuer |
| `missing_email` | No `email` / `email_verified` in tokens and UserInfo |
| `revoked_refresh_token` | The refresh grant answers `invalid_grant` |
| `consent_denied` | The authorization endpoint redirects with `error=access_denied` |
| `slow_token` | The token endpoint waits `delayMs` (default 3000) |
| `token_error` | The token endpoint answers `503 temporarily_unavailable` |

A fault applies to the next matching request (`times`, default 1; `0` = until cleared),
optionally only for one `client`. Set them from scripts or the local API:

```js
await rigel.oauth.fault("expired_token");
await rigel.oauth.fault("slow_token", { client: "web", times: 0, delayMs: 5000 });
await rigel.oauth.clearFaults();
```

```sh
curl -X POST http://127.0.0.1:4030/_rigel/faults -d '{"kind":"missing_email"}'
curl -X DELETE http://127.0.0.1:4030/_rigel/faults
```

### Logging in from a test

`rigel.oauth.login` returns the same tokens the browser flow gives (faults included) and sets
the run values `oauth_access_token`, `oauth_id_token` and `oauth_refresh_token`, so a
request can send `Authorization: Bearer {{oauth_access_token}}`.

```js
const t = await rigel.oauth.login("alice", { preset: "google" });   // or login("alice", "google")
rigel.expect(t.claims.email).to.eql("alice@example.test");
await rigel.oauth.issuer("okta");      // "http://127.0.0.1:4030/okta/oauth2/default"
await rigel.oauth.users();             // [{id, email, name, roles}]
```

```python
t = rigel.oauth.login("alice", preset="entra")
rigel.oauth.fault("expired_token", times=1)
```

Without scripts: `POST /_rigel/login {"user": "alice", "preset": "google"}` returns the
tokens.

## Dev now, real provider later: Google example

In development, with `[oidc] preset = "google"`, copy the panel's `.env` block:

```sh
# .env.development
OIDC_ISSUER=http://127.0.0.1:4030/google
OIDC_CLIENT_ID=rigel-dev-client
OIDC_CLIENT_SECRET=rigel-dev-secret      # dev secret, not a real credential
SMTP_HOST=127.0.0.1
SMTP_PORT=1025
```

The app discovers everything else from `OIDC_ISSUER` (any OIDC library does: NextAuth /
Auth.js with `issuer`, `openid-client`, Spring Security `issuer-uri`, ASP.NET
`Authority`, Django `mozilla-django-oidc` with the discovery URL, ...). Register your
app's callback in `services/oidc.toml` (`redirect_uris`), or leave the list empty to
accept any localhost callback.

When you go live, create an OAuth client in the Google Cloud console and change only the
environment:

```sh
# .env.production (from your secret store, never from git)
OIDC_ISSUER=https://accounts.google.com
OIDC_CLIENT_ID=1234567890-abc.apps.googleusercontent.com
OIDC_CLIENT_SECRET=<from your secret manager>
SMTP_HOST=smtp.sendgrid.net
SMTP_PORT=587
```

No code changes: the claim names (`sub`, `email`, `email_verified`, `name`, `picture`,
`hd`, ...) and endpoint shapes are the provider's. The same applies to the other presets
(`https://login.microsoftonline.com/<tenant>/v2.0`, `https://<domain>.okta.com/oauth2/default`,
`https://<your>.auth0.com/`, a Keycloak realm, a Cognito pool), and to GitHub with
`GITHUB_OAUTH_BASE_URL=https://github.com` and `GITHUB_API_URL=https://api.github.com`.

Things the fake does not check that the real provider will: real consent screens,
verified domains and app review, HTTPS-only redirect URIs, and rate limits. Test those
against the real provider before launch.

## Security

* Loopback only. The servers accept anything from anyone who can reach them, so they are
  never bound to another interface from the panel or `rigel services`.
* The login page escapes every value, sends a Content-Security-Policy without scripts
  (the `form_post` page allows exactly one inline script by hash), and refuses framing.
* Redirect URIs are matched exactly when registered; with an empty list only loopback
  URIs are accepted, so the server cannot be used as an open redirect to other hosts.
* The signing key is per project and per user, outside the project. The dev client
  secret is fixed and labelled; it protects nothing and must never be reused.
* The control endpoint of `rigel services up` (`.rigel/services.json`) listens on
  `127.0.0.1:0` and needs the random token in that owner-only file.
