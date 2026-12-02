# Task: OAuth 2.0 (client credentials + password grant) with token cache

## You own
- `crates/rigel-engine/src/auth/oauth2.rs` (implementation + unit tests)
- You may add `crates/rigel-engine/tests/auth_oauth2.rs` (integration tests with `wiremock`)

Do not edit any other file. No new dependencies (use `serde_json`, `url`,
`base64`, and the crate's own `HttpClient`).

## Contract (do not change signatures)

```rust
pub async fn apply(cfg: &OAuth2Auth, req: &mut PreparedRequest, ctx: &AuthContext<'_>)
    -> Result<(), AuthError>;
pub async fn challenge(cfg: &OAuth2Auth, req: &PreparedRequest, ctx: &AuthContext<'_>)
    -> Result<Option<PreparedRequest>, AuthError>;
```

`AuthContext { http: &HttpClient, tokens: &TokenCache }` (see `auth/mod.rs`).
`cfg` is already variable-resolved.

## Behaviour

### `apply`
1. If `req` already has an `Authorization` header (case-insensitive), do nothing.
2. Cache key: join of `token_url`, `client_id`, grant, `scope`, `audience`,
   `username` (so different identities never share tokens).
3. If `ctx.tokens.get(key)` has a token, use it. Otherwise fetch one (below)
   and `put` it with expiry `now + expires_in − 30 s` (floor at 0; no
   `expires_in` → no expiry).
4. Add `Authorization: Bearer <access_token>`. If the token response has
   `token_type` other than `bearer` (case-insensitive), still use
   `Bearer` (servers commonly mislabel this) — but if it is `mac` or `dpop`
   return `AuthError::Token("unsupported token_type …")`.

### Token request
- `POST cfg.token_url`, `Content-Type: application/x-www-form-urlencoded`,
  `Accept: application/json`, sent with `ctx.http.send(&PreparedRequest, &RequestSettings::default())`.
- Form: `grant_type=client_credentials` or `grant_type=password` +
  `username` + `password` (both required for password grant → else
  `AuthError::Config`). Add `scope` and `audience` when set.
- Client auth: `BasicHeader` → `Authorization: Basic base64(urlencode(id):urlencode(secret))`
  per RFC 6749 §2.3.1; `Body` → `client_id` and `client_secret` form fields
  (omit `client_secret` when empty).
- Non-2xx → `AuthError::Token` including the HTTP status and, when the body
  is the RFC 6749 §5.2 JSON, `error` and `error_description`.
- 2xx but no `access_token` or non-JSON → `AuthError::Token` with a short
  body excerpt (≤ 200 chars). Never include `client_secret` or `password` in
  error messages.
- Empty `token_url` → `AuthError::Config`.

### `challenge` (on 401)
Invalidate the cached token, fetch a fresh one, and return `Some(req clone)`
with `Authorization` replaced. If the request's `Authorization` header was not
one we set (i.e. it doesn't equal `Bearer <cached token>`), return `None`.

## Required tests (wiremock; no real network)
1. Client credentials with Basic header: assert the exact `Authorization`
   header and form body (`grant_type`, `scope`, `audience`) the token endpoint received.
2. Client credentials with `Body` client auth.
3. Password grant; missing username → `Config` error.
4. **Caching**: two `apply` calls → token endpoint hit exactly once
   (`Mock::expect(1)`). Different `scope` → separate fetch.
5. Expiry: `expires_in: 0` (or ≤ 30) → refetched on next `apply`.
6. Error mapping: 400 with `{"error":"invalid_client","error_description":"bad"}`
   → message contains `invalid_client` and `bad` and not the secret.
7. Existing `Authorization` header is left untouched.
8. `challenge`: after a 401, a fresh token is fetched and returned.
9. End to end through `rigel_engine::Runner`: API mock requires
   `Bearer tok-1`; token mock returns `tok-1`; collection with `Auth::OAuth2`
   at the collection level and two requests → both 200, token fetched once.

## Done when
Quality gates in `/CLAUDE.md` pass. Report: what you built, test count, any
spec ambiguities or contract problems.
