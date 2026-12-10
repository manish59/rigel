# Fake services and a fake identity provider

A full-stack app talks to services you do not want to set up on day one: an email provider, an
SMS gateway, webhook senders, an identity provider (Google, Microsoft, GitHub) and other teams'
APIs. Rigel runs local stand-ins for all of them, so you build and test the whole app in
development. Later, going live is a configuration change only: the same environment variables
point somewhere else.

| Service | Default address | Stands in for |
|---|---|---|
| Mail | `127.0.0.1:1025` (SMTP) | SendGrid, SES, Mailgun, any SMTP server |
| SMS | `127.0.0.1:8025` (HTTP) | Twilio, AWS SNS, FCM push |
| Webhooks | `127.0.0.1:8025/hooks` | Anything that calls your app back |
| OAuth / OIDC | `127.0.0.1:4030` | Google, Microsoft Entra ID, GitHub, Auth0, Okta, Keycloak, Cognito |
| Mock servers | `127.0.0.1:4010` | An API you depend on, served from saved examples |

Everything binds to `127.0.0.1`. Nothing is relayed to the real providers.

## In the app: the Test services panel

Open **Test services** from the command palette. Each service has a switch, its status and
port, and the variables to set in your app, each with a **Copy** button. **Copy .env block**
copies them all. **Start** brings the enabled set up; flipping a switch while it runs restarts
the set. Mail, SMS and webhooks land in the [Capture inbox](capture.md); the mock server is in
the Mocks window.

![The Test services panel](../images/test-services-panel.png)

## On the command line and in CI

```sh
rigel services init              # write services/services.toml and services/oidc.toml
rigel services up                # start the enabled set in the background, print the .env block
rigel services up --only mail,oidc
rigel services status
rigel run . --capture            # attaches to the running set
rigel services down
```

## Settings: `services/services.toml`

The panel and `rigel services up` read the same file, so CI starts exactly what you run locally.
It lives in the project and belongs in git.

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
preset = "google"      # google, entra, github, auth0, okta, keycloak, cognito, generic

[mock]
enabled = false
port = 4010
collection = "collections/payments-api"
```

## The fake identity provider

One server speaks OpenID Connect and OAuth 2 in the shape of several providers, each under its
own issuer path, for example `http://127.0.0.1:4030/google`. It supports the authorization code
flow with PKCE, refresh tokens, client credentials, token revocation and introspection.

The authorization page lists your test users. Define them and the OAuth clients in
`services/oidc.toml`:

```toml
[[clients]]
id = "rigel-dev-client"
secret = "rigel-dev-secret"      # a fixed dev secret; protects nothing
redirect_uris = ["http://localhost:3000/api/auth/callback/google"]

[[users]]
id = "alice"
email = "alice@example.test"
name = "Alice Admin"
roles = ["admin"]
```

**Dev now, real provider later.** In development, copy the panel's `.env` block:

```sh
# .env.development
OIDC_ISSUER=http://127.0.0.1:4030/google
OIDC_CLIENT_ID=rigel-dev-client
OIDC_CLIENT_SECRET=rigel-dev-secret      # a dev secret, not a real credential
SMTP_HOST=127.0.0.1
SMTP_PORT=1025
```

When you go live, change only the environment: `OIDC_ISSUER=https://accounts.google.com` and
your real client id and secret. The claim names and endpoint shapes are the provider's, so no
code changes. Things the fake does not check that the real provider will: real consent screens,
verified domains and app review, HTTPS-only redirect URIs, and rate limits.

### Log in from a test

```js
const t = await pm.oauth.login("alice", { preset: "google" });
pm.expect(t.claims.email).to.eql("alice@example.test");
```

`pm.oauth.login` sets the run values `oauth_access_token`, `oauth_id_token` and
`oauth_refresh_token`, so a request can send `Authorization: Bearer {{oauth_access_token}}`.

### Break it on purpose

```js
await pm.oauth.fault("expired_token");                       // the next tokens are already expired
await pm.oauth.fault("slow_token", { times: 0, delayMs: 5000 });
await pm.oauth.clearFaults();
```

Faults: `expired_token`, `bad_signature`, `wrong_audience`, `wrong_issuer`, `missing_email`,
`revoked_refresh_token`, `consent_denied`, `slow_token` and `token_error`.

## Security

Everything is loopback only. The signing key is per project and per user, stored outside the
project, so a cloned repository cannot mint tokens that your machine's app trusts. The dev client
secret is fixed and labelled: never reuse it. Full details are in the
[test services reference](https://github.com/manish59/rigel/blob/main/docs/test-services.md).
