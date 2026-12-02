# Task: JWT bearer auth (HS256 / HS384 / HS512)

## You own
- `crates/rigel-engine/src/auth/jwt.rs` (implementation + unit tests)

Do not edit any other file. Allowed deps (already present): `hmac` 0.13,
`sha2` 0.11, `base64`, `serde_json` (with `preserve_order`), `url`.
No JWT crates.

## Contract (do not change signatures)

```rust
pub fn apply(cfg: &JwtAuth, req: &mut PreparedRequest) -> Result<(), AuthError>;
pub fn encode(cfg: &JwtAuth) -> Result<String, AuthError>;
```

`cfg` is already variable-resolved.

## Behaviour

### `encode`
- JOSE header: exactly `{"alg":"<HS256|HS384|HS512>","typ":"JWT"}` (this key order).
- Payload: `cfg.payload` parsed as JSON; it must be an object (else
  `AuthError::Config`). Empty/whitespace payload → `{}`. Serialize compactly
  **preserving the user's key order** (`serde_json` has `preserve_order`
  enabled in this crate).
- Segments base64url **without padding**; signature = HMAC-SHA{256,384,512}
  over `header.payload` with `cfg.secret` bytes.
- Empty secret → `AuthError::Config`.

### `apply`
- `location = header` (default): set `Authorization` to
  `"<prefix> <token>"` where prefix = `header_prefix` or `Bearer` when unset;
  an empty-string prefix sends the bare token. **Do not** overwrite an
  existing `Authorization` header (case-insensitive) — leave the request
  unchanged.
- `location = query`: append `<query_param or "token">=<token>` to the URL
  query (properly encoded, keeping existing params and any `#fragment`
  position correct).

## Required tests

1. **jwt.io canonical vector**: HS256, payload
   `{"sub":"1234567890","name":"John Doe","iat":1516239022}`, secret
   `your-256-bit-secret` →
   `eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c`
   (also with the payload pretty-printed over several lines → same token).
2. HS384 and HS512: verify by recomputing the HMAC over the first two
   segments in the test and comparing; check header `alg` value.
3. Non-object payload (`[1]`, `"x"`, invalid JSON) → `Config`.
4. Header placement with default prefix, custom prefix `JWT`, empty prefix;
   existing Authorization untouched.
5. Query placement with and without existing query string, custom param name.

## Done when
Quality gates in `/CLAUDE.md` pass. Report: what you built, test count, any
spec ambiguities or contract problems.
