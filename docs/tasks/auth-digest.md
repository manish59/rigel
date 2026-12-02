# Task: HTTP Digest authentication

## You own
- `crates/rigel-engine/src/auth/digest.rs` (implementation + `#[cfg(test)]` unit tests)
- You may add `crates/rigel-engine/tests/auth_digest.rs` (integration test with `wiremock`)

Do not edit any other file. Allowed deps (already in `rigel-engine`): `md-5`, `sha2`, `hex`, `uuid`.

## Contract (do not change the signature)

```rust
pub fn challenge(cfg: &DigestAuth, req: &PreparedRequest, resp: &HttpResponse)
    -> Result<Option<PreparedRequest>, AuthError>;
```

The runner calls this when a response is `401`. Return `Ok(Some(retry))` — a clone
of `req` with an `Authorization: Digest …` header (replacing any existing
`Authorization` header, case-insensitive) — or `Ok(None)` if no
`WWW-Authenticate` header offers the `Digest` scheme. `cfg` is already
variable-resolved. Return `AuthError::Config` for malformed challenges you
cannot answer (e.g. unsupported `qop` only `auth-int`, unknown algorithm).

## Behaviour

- Parse `WWW-Authenticate` (there may be several headers, and one header may
  hold several challenges, e.g. `Basic realm="x", Digest realm="y", ...`).
  Params: `realm`, `nonce`, `opaque`, `qop` (comma list), `algorithm`,
  `stale`, `userhash`. Values may be quoted (with `\"` escapes) or tokens.
  Scheme and param names are case-insensitive.
- Prefer, when several Digest challenges are offered: `SHA-256` over `MD5`.
- Algorithms: `MD5`, `MD5-sess`, `SHA-256`, `SHA-256-sess`. (Default `MD5`.)
- `qop`: prefer `auth`; if absent use the RFC 2069 form (no `qop`/`nc`/`cnonce`).
  `auth-int` only → `AuthError::Config("qop auth-int not supported")`.
- `uri` = path + query of `req.url` (e.g. `/dir/index.html?x=1`); `/` if empty.
- `nc` = `00000001`; `cnonce` = 32 random hex chars (use `uuid`).
- Echo `opaque` and `algorithm` when present. Quote values per RFC 7616 §3.4
  (`qop`, `nc`, `algorithm` unquoted).
- `userhash=true` → hash the username per RFC 7616 §3.4.4.

Expose a pure, testable helper used by `challenge`, for example:

```rust
pub fn authorization(cfg: &DigestAuth, method: &str, uri: &str, challenge: &Challenge,
                     cnonce: &str, nc: u32) -> Result<String, AuthError>;
```

## Required tests (test vectors from the RFCs)

1. **RFC 2617 §3.5**: user `Mufasa`, password `Circle Of Life`, realm
   `testrealm@host.com`, nonce `dcd98b7102dd2f0e8b11d0f600bfb0c093`, opaque
   `5ccc069c403ebaf9f0171e9517f40e41`, qop `auth`, nc `00000001`, cnonce
   `0a4f113b`, GET `/dir/index.html` → `response="6629fae49393a05397450978507c4ef1"`.
2. **RFC 7616 §3.9.1** (SHA-256 and MD5): user `Mufasa`, password
   `Circle of Life`, realm `http-auth@example.org`, nonce
   `7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v`, opaque
   `FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS`, qop `auth`, nc `00000001`,
   cnonce `f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ`, GET `/dir/index.html`.
   Expected `response`: SHA-256 `753927fa0e85d155564e2e272a28d1802ca10daf4496794697cf8db5856cb6c1`,
   MD5 `8ca523f5e9506fed4657c9700eebdbec`.
   If your computation disagrees with a vector, re-check the RFC; **report it
   instead of editing the vector**.
3. Header parsing: multiple challenges in one header; quoted strings with
   commas and escaped quotes; case-insensitive names; no Digest → `None`.
4. Integration (`wiremock`): server returns 401 + Digest challenge when no
   `Authorization`, 200 when one is present → run a one-request collection
   through `rigel_engine::Runner` with `Auth::Digest` and assert status 200.
   (Build the collection in memory or on a `tempfile` dir.)

## Done when
Quality gates in `/CLAUDE.md` pass. Report: what you built, test count, any
spec ambiguities or contract problems.
