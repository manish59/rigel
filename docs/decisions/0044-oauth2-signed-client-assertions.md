# 0044: OAuth 2.0 client authentication with a signed assertion (private_key_jwt, RFC 7523)

- Status: proposed
- Date: 2026-12-16

## Context

Rigel's OAuth 2.0 auth (`crates/rigel-engine/src/auth/oauth2.rs`, model `OAuth2Auth`) fetches
and caches tokens for the `client_credentials`, `password`, `authorization_code`, `implicit`
and `device_code` grants. The client proves itself to the token endpoint only with a **client
secret** (`OAuth2ClientAuth::BasicHeader` or `Body`). `extra_params` can carry a
`client_assertion`, but a pre-made assertion expires within minutes, so that is not a way to run
unattended.

Many identity providers expect, and regulated organisations often require, a **certificate or
private key** instead of a shared secret: secrets leak, need rotating and cannot be bound to
hardware. The standard for this is RFC 7521/7523: the client signs a short-lived JWT with its
private key and sends it to the token endpoint. Users who need it:

- **Microsoft Entra ID** certificate credentials: Microsoft Graph, Azure Resource Manager,
  Power BI and Fabric admin APIs, any API behind Entra.
- **Google** service accounts (the JWT bearer grant, RFC 7523 §2.1).
- **Salesforce** JWT bearer flow; **Okta**, **Auth0** and **Keycloak** `private_key_jwt`.

Without this, an unattended run against these systems (CI, a scheduled validation protocol)
needs a client secret, or a person signing in.

## Decision

1. **New client authentication `private_key_jwt`** (RFC 7523 §2.2), next to `basic_header` and
   `body`. For each token request Rigel builds and signs a fresh assertion:
   `iss` = `sub` = `client_id`, `aud` = the token URL (overridable with `assertion_audience`),
   a random `jti`, `iat`/`nbf` now, `exp` at most 5 minutes later. Algorithms: RS256 (default),
   PS256, ES256. When a certificate is given, the header carries `x5t#S256` (and `x5t` for
   Entra ID) computed from it.
2. **New grant `jwt_bearer`** (RFC 7523 §2.1) for providers where the assertion *is* the grant
   (Google service accounts, Salesforce), with `subject` for impersonation where the provider
   allows it.
3. **Key material is never in a file.** Items name it: `client_key_var` (a PEM private key or a
   PKCS#12 bundle) and optional `client_key_password_var`, resolved like every secret (keychain
   or vault, `RIGEL_SECRET_<NAME>`). Rigel already loads PKCS#12 for mTLS
   (`crates/rigel-engine/src/net/tls.rs`), and signs with the crypto provider it already ships
   (aws-lc-rs, ADR 0008). No new dependency is expected.
4. **Token cache:** the cache key includes a hash of the key (as it does for secrets today) and
   the scope, so one key serves several resources (for example Graph and Power BI scopes from
   one Entra app) without tokens crossing.
5. **Evidence records the identity, never the key:** run results and protocol evidence show
   `client_id`, the key thumbprint and the scope of each token used, so a reviewer can see which
   identity read production.

```toml
[auth]
type = "oauth2"
grant = "client_credentials"
token_url = "https://login.microsoftonline.com/{{tenant_id}}/oauth2/v2.0/token"
client_id = "{{client_id}}"
client_auth = "private_key_jwt"
client_key_var = "ENTRA_APP_CERT"          # PKCS#12 or PEM, from the keychain or vault
client_key_password_var = "ENTRA_APP_CERT_PASSWORD"
scope = "https://graph.microsoft.com/.default"
```

## Agent support (MCP)

- `create_item` and `create_test_case` accept the new keys. `validate` checks that
  `client_key_var` names a secret variable. The secret scanner refuses a literal PEM or base64
  key in any file (extend it if it does not already).
- `validation_guide` and `rigel://docs/file-format` show the example above, and the provider
  differences (Entra `x5t`, Google `jwt_bearer`).
- The agent never sees key material. Run results show the token identity (client id and
  thumbprint), not the token.

## Consequences

- Rigel's fake identity provider (ADR 0034, `crates/rigel-capture/src/oidc`) learns to verify
  `private_key_jwt` and `jwt_bearer`, so the feature is tested offline and users can test their
  own apps' handling of it.
- The desktop OAuth 2.0 editor gains a "Private key / certificate" client-authentication choice.
- A policy may later require `private_key_jwt` over client secrets in production environments.
  That is a separate, optional decision.
