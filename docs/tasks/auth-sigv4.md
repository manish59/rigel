# Task: AWS Signature Version 4

## You own
- `crates/rigel-engine/src/auth/sigv4.rs` (implementation + unit tests)

Do not edit any other file. Allowed deps (already present): `hmac` 0.13,
`sha2` 0.11, `hex`, `url`. No AWS SDK crates.

## Contract (do not change signatures)

```rust
pub fn apply(cfg: &AwsSigV4Auth, req: &mut PreparedRequest) -> Result<(), AuthError>; // signs with SystemTime::now()
pub fn sign(cfg: &AwsSigV4Auth, req: &mut PreparedRequest, now: SystemTime) -> Result<(), AuthError>;
```

`cfg` is already variable-resolved. Empty `access_key`, `secret_key`,
`region` or `service` → `AuthError::Config`.

## Behaviour (per the AWS SigV4 spec, "Create a signed AWS API request")

- Add `X-Amz-Date: YYYYMMDDTHHMMSSZ` (UTC from `now`), `Host` (from the URL,
  including a non-default port), and `X-Amz-Security-Token` when
  `session_token` is set. Replace existing headers of the same name.
- Payload hash = hex SHA-256 of the body bytes (`PreparedBody::Bytes`; empty
  for `None`). For `PreparedBody::Multipart` use `UNSIGNED-PAYLOAD`.
- For service `s3` only, also add `X-Amz-Content-Sha256: <payload hash>`.
- Canonical request:
  - method (uppercase);
  - canonical URI: path segments URI-encoded per RFC 3986 (unreserved
    `A-Z a-z 0-9 - _ . ~` kept, everything else `%XX` uppercase). Encode each
    segment twice for every service **except `s3`** (once). Do not decode
    first; empty path → `/`. Do not normalize `.`/`..` for `s3`; for other
    services remove dot segments and collapse duplicate slashes.
  - canonical query: decode then re-encode keys and values with the same
    RFC 3986 rule (`+` → `%20`? no: a literal `+` in the URL is encoded
    `%2B`; space is `%20`), sort by key then value, join `k=v` with `&`;
    keys without `=` get `k=`.
  - canonical headers: lowercase names, trim values and collapse internal
    runs of spaces to one, sort by name, combine duplicates with `,`.
    Sign **all** headers present on the request plus the ones you add.
  - signed headers list; payload hash.
- String to sign: `AWS4-HMAC-SHA256\n<amz-date>\n<date>/<region>/<service>/aws4_request\n<hex sha256(canonical request)>`.
- Signing key: HMAC chain `"AWS4"+secret` → date → region → service → `aws4_request`.
- Header: `Authorization: AWS4-HMAC-SHA256 Credential=<access_key>/<scope>, SignedHeaders=<list>, Signature=<hex>`.

Keep canonical-request and string-to-sign construction in separate `pub(crate)`
functions so the tests can check intermediate values.

## Required tests (official vectors — AWS SigV4 test suite)

Common: access key `AKIDEXAMPLE`, secret `wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY`,
region `us-east-1`, service `service`, time `2015-08-30T12:36:00Z`
(`20150830T123600Z`).

1. **get-vanilla**: `GET https://example.amazonaws.com/`, no extra headers →
   `Authorization: AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-date, Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31`
2. **get-vanilla-query-order-key-case**: `GET https://example.amazonaws.com/?Param2=value2&Param1=value1`
   → signature `b97d918cfa904a5beff61c982a1b6f458b799221646efd99d3219ec94cdf2500`.
3. **post-vanilla**: `POST https://example.amazonaws.com/`, no body →
   signature `5da7c1a2acd57cee7505fc6676e4e544621c30862966e37dddb68e92efbe5d6b`.
4. **IAM docs example**: `GET https://iam.amazonaws.com/?Action=ListUsers&Version=2010-05-08`
   with header `Content-Type: application/x-www-form-urlencoded; charset=utf-8`,
   service `iam`, region `us-east-1`, same keys and time →
   signature `5d672d79c15b13162d9279b0855cfba6789a8edb4c82c400e06b5924a6f2b5d7`.
5. Session token adds and signs `x-amz-security-token`; `s3` adds
   `x-amz-content-sha256`; URI encoding of a path with spaces and unicode;
   multipart → `UNSIGNED-PAYLOAD`; missing region → `Config`.

If a vector fails, check your canonical request against the AWS docs and
report rather than edit the vector.

## Done when
Quality gates in `/CLAUDE.md` pass. Report: what you built, test count, any
spec ambiguities or contract problems.
