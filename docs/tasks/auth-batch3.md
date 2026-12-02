# Task group: the remaining Postman auth types

The contract is already in place:
- the types are in `crates/rigel-model/src/lib.rs` (`OAuth1Auth`, `NtlmAuth`, `HawkAuth`, `AkamaiAuth`, `AsapAuth`, the new `OAuth2Grant` variants, and asymmetric `JwtAlgorithm`s);
- dispatch is in `crates/rigel-engine/src/auth/mod.rs`;
- stub files return `AuthError::Unimplemented`.

Variables are already resolved before your code runs (`auth::resolve`).
`AuthContext.interactive` says whether a flow that needs a person may run.

General rules:
- Sign the **final** `PreparedRequest`: the URL and query exactly as they go on the wire, and the body bytes. See `sigv4.rs` for the pattern.
- Make timestamps and nonces injectable through the config fields, so tests are deterministic.
- Test against **published test vectors** wherever they exist.
- Never log secrets.

Each sub-task lists the files it owns. Do not edit anything else, except the
shared files under "Dependencies" below.

## A. `auth-oauth2-interactive`
Files: `auth/oauth2.rs`, a new `auth/oauth2_flow.rs`, and `tests/auth_oauth2_flow.rs`.
- **Refresh token:** if `refresh_token` is set, or a refresh token was cached from an earlier exchange, use `grant_type=refresh_token` first, without any browser. Cache new access and refresh tokens in `TokenCache`.
- **Authorization code + PKCE (RFC 7636, S256, on unless `disable_pkce`):**
  - Open the system browser on `auth_url` with `response_type=code`, `client_id`, `redirect_uri`, `scope`, `state`, `code_challenge`, and `extra_params`.
  - Receive the redirect on a loopback listener (RFC 8252): `127.0.0.1` with an ephemeral port, unless `redirect_uri` names a loopback port.
  - Verify `state`, then exchange the code at `token_url`.
  - Time out after 5 minutes.
  - If `!ctx.interactive`, return `AuthError::Config("…needs an interactive login; run with --interactive or set refresh_token")`.
- **Implicit:** the same browser flow, but the token comes back in the URL fragment. The loopback page serves a tiny HTML page whose script posts `location.hash` back to the listener.
- **Device code (RFC 8628):**
  - POST to `device_auth_url`.
  - Print `verification_uri` and `user_code` to stderr, and open the browser if `verification_uri_complete` is present.
  - Poll `token_url` and honour `interval`, `slow_down`, `authorization_pending` and `expired_token`.
- **Opening the browser:** put it behind a function pointer or trait in `oauth2_flow.rs`, so tests replace it with a fake "browser" that does an HTTP GET to the auth URL on wiremock and follows the redirect to the loopback.
- **Dependency:** the `open` crate (to open the browser) is allowed.
- **Tests:** all grants against wiremock; state mismatch rejected; PKCE verifier/challenge checked with the RFC 7636 Appendix B vector; device flow with `authorization_pending` then success, and with `slow_down`; non-interactive error.

## B. `auth-asymmetric`
Files: `auth/jwt.rs`, `auth/asap.rs`, and a new `auth/pem.rs` for shared key loading and signing.
- **JWT algorithms:** RS256/384/512 (PKCS#1 v1.5), PS256/384/512 (PSS) and ES256/ES384. ECDSA signatures use JOSE `r||s` encoding, not DER.
- **Keys:** read from PEM in PKCS#8 or PKCS#1 (`BEGIN RSA PRIVATE KEY`). For EC, also accept `BEGIN EC PRIVATE KEY`.
- **`JwtAuth.header`:** extra header JSON merged into `{"alg","typ"}`; `kid` and so on are passed through.
- **ASAP:**
  - Claims: `iss`, `sub` (defaults to `iss`), `aud`, `jti` (a random UUID), `iat`, `exp` (`iat` + expiry, default 3600) and `nbf`, merged with `claims`.
  - The header carries `kid`.
  - Send it as `Authorization: Bearer <token>`.
- **Dependencies:** `rsa` (with the `sha2` feature), `p256` and `p384` (with `ecdsa`), and `pkcs8`, using the RustCrypto versions compatible with the existing `sha2 0.11`/`hmac 0.13` (digest 0.11). If no published `rsa` release is compatible, use what is and explain why in your report.
- **Tests:**
  - The RFC 7515 Appendix A.2 (RS256) and A.3 (ES256) vectors. Verify ES256 rather than comparing bytes, because ECDSA is randomized.
  - A sign-and-verify round trip for every algorithm.
  - Bad PEM is reported as a Config error.
  - ASAP claims are as specified.

## C. `auth-signatures`
Files: `auth/oauth1.rs`, `auth/hawk.rs`, `auth/akamai.rs`, and tests `tests/auth_signatures.rs`.
- **OAuth 1.0a (RFC 5849):**
  - Build the signature base string with RFC 3986 encoding and normalized parameters (query + `application/x-www-form-urlencoded` body + oauth params).
  - Support HMAC-SHA1/256/512 and PLAINTEXT.
  - Place the parameters in the header, query or body.
  - Support `oauth_body_hash` and `realm`.
  - RSA-SHA*: return `AuthError::Unimplemented("OAuth 1.0 RSA")` for now. It will reuse `pem.rs` from task B later.
  - Test with the RFC 5849 §3.4.1 example and with Twitter's published HMAC-SHA1 example.
- **Hawk:**
  - Build the header MAC from the normalized string `hawk.1.header\n…`, using SHA-256 or SHA-1.
  - Include a payload hash when enabled.
  - Support `ext`, `app` and `dlg`.
  - Test with the vectors from the hapijs/hawk README and its tests.
- **Akamai EdgeGrid:**
  - Use `EG1-HMAC-SHA256`: the signing key is `HMAC(client_secret, timestamp)`, and the data to sign covers method, scheme, host, path+query, canonicalized headers and the content hash of POST bodies (truncated to `max_body`, default 131072).
  - Use the timestamp format `yyyyMMddTHH:mm:ss+0000`.
  - Test with the vectors from akamai/AkamaiOPEN-edgegrid-python `testdata.json`, reproduced in your test file.
- **Dependency:** `sha1` is allowed.

## D. `auth-ntlm`
Files: `auth/ntlm.rs`, and tests `tests/auth_ntlm.rs`.
- **Handshake:**
  - `apply` adds `Authorization: NTLM <type1>`.
  - `challenge` parses `WWW-Authenticate: NTLM <type2>` and returns the request with `NTLM <type3>`, using NTLMv2 (NTProofStr, blob with the timestamp and target info, and `MIC` when `MsvAvTimestamp` is present).
  - Support Unicode and OEM negotiation, and the domain/workstation fields.
- **Connection reuse:** NTLM needs both legs on the same keep-alive connection. reqwest reuses pooled connections to the same host, so document this assumption.
- **Dependencies:** `md4` (and `md-5` and `hmac`, which are already present).
- **Tests:**
  - The MS-NLMP §4.2.4 NTLMv2 test vectors: ResponseKeyNT, NTProofStr and the full Type 3 for fixed inputs.
  - A wiremock handshake that serves a 401 with a type 2 challenge, then 200 when a type 3 header arrives.

## E. `import-auth`
Files: `crates/rigel-import/src/postman.rs`, and its tests and fixtures.
- **Postman → Rigel mapping:** `oauth1`, `hawk`, `ntlm`, `edgegrid`, `asap`, `jwt` with RS/PS/ES algorithms (plus the `header` JSON), and `oauth2` with `grant_type` set to `authorization_code` or `authorization_code_with_pkce`, `implicit` or `device`. The `oauth2` fields to map are `authUrl`, `redirect_uri`, `refreshToken` and `refreshTokenUrl` (warn when the refresh URL differs from `token_url`).
- **Unsupported values:** anything still unsupported produces a warning, never a silent loss.
- **Tests:** a fixture covering every type.

## Dependencies (shared files)
Tasks A–D may **add** lines to `crates/rigel-engine/Cargo.toml` and the root
`[workspace.dependencies]`. Add only; never edit existing lines. The lead
resolves merge conflicts.

## Done when
The quality gates in `/CLAUDE.md` pass. Report the vectors used, the test count,
and any deviation from this spec.
