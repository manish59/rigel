# Test API server: every method, many kinds of auth

A small local HTTP server (`server.py`, Python 3 standard library only, nothing to install)
and a Rigel collection (`collection/`) that exercises it. Use it to test the desktop app and
the CLI by hand: HTTP methods, bodies, cookies, redirects, CRUD with ETags, and Basic,
Digest, Bearer, API key, JWT, OAuth 2.0 (client credentials, password, authorization code +
PKCE, refresh, implicit, device code), session cookies, HMAC signing and AWS SigV4.

Everything is local: the server binds `127.0.0.1` only, state is in memory, and the
credentials below are throwaway values for this server. Do not reuse them.

## Start the server

```sh
python3 -I testenv/api-server/server.py                # http://127.0.0.1:18080
python3 -I testenv/api-server/server.py --port 18081   # another port (0 = any free port)
```

It prints every endpoint and the credentials, then one line per request
(`time METHOD target -> status (ms, bytes in)`). Ctrl-C stops it. `POST /reset` clears all
state (items, tokens, sessions) and re-seeds two items; the collection does this before each
run. `GET /` lists the endpoints as JSON.

## Endpoints

Errors are JSON `{"error", "message", "status"}` (OAuth token errors use RFC 6749's
`{"error", "error_description"}`). Every 401 carries a `WWW-Authenticate` header, and the
message says what was expected.

| Endpoint | What it does |
|---|---|
| `GET /health` | `{"status": "ok"}` |
| `ANY /echo`, `ANY /echo/...` | Any method (also `PURGE`, `OPTIONS`, ...): method, path, query, headers, cookies, body, parsed JSON / form / multipart (file names, sizes, sha256) |
| `GET /status/{code}` | That status (200-599); `?location=/x` adds a Location for 3xx |
| `GET /delay/{ms}` | Answers after `ms` (max 10000) |
| `GET /headers` | The request headers |
| `GET /redirect/{n}` | `n` redirects, then 200; `?status=301\|302\|303\|307\|308` |
| `GET /cookies/set?k=v`, `GET /cookies`, `GET /cookies/delete?k` | Set, read, expire cookies |
| `POST /upload` | multipart/form-data (415 otherwise, 422 with no file) |
| `POST /form` | application/x-www-form-urlencoded (415 otherwise) |
| `GET/POST /items` | List (`?q=`, `?limit=` 1-100, `?offset=`) / create (201, `Location`, `ETag`) |
| `GET/PUT/PATCH/DELETE /items/{id}` | `ETag`; `If-None-Match` gives 304; `If-Match` mismatch gives 412; 400 bad id or JSON, 404, 409 duplicate name, 415, 422 field errors |
| `GET /auth/basic/me` | Basic |
| `GET /auth/digest/me` | Digest, RFC 7616, MD5, `qop=auth` |
| `GET /auth/bearer/me` | Static bearer token |
| `GET /auth/apikey/me` | `X-API-Key` header or `?api_key=` |
| `POST /auth/jwt/login`, `POST /auth/jwt/refresh`, `GET /auth/jwt/me` | HS256 JWT: 5-minute access token, single-use refresh token; `/me` checks signature, `alg` (HS256 only) and `exp` |
| `POST /oauth/token` | `client_credentials`, `password`, `authorization_code` (PKCE S256), `refresh_token`, device code |
| `GET /oauth/authorize` | Auto-approves as alice and redirects to `redirect_uri` (loopback only) with `code` + `state` (or the token in the fragment for `response_type=token`); `?deny=1` returns `access_denied` |
| `POST /oauth/device_authorization`, `GET /oauth/device?user_code=` | Device flow; opening the verification link approves |
| `GET /oauth/callback` | A redirect target that shows the `code` / `state` it received |
| `GET /.well-known/oauth-authorization-server` | RFC 8414 metadata |
| `GET /auth/oauth/me`, `GET /auth/oauth/admin` | OAuth access token; `admin` needs scope `write` (403 `insufficient_scope` otherwise) |
| `POST /auth/session/login`, `GET /auth/session/me`, `POST /auth/session/logout` | HttpOnly `session` cookie |
| `ANY /auth/hmac/me` | `X-Signature: hex(hmac_sha256(key, METHOD + "\n" + PATH + "\n" + BODY))` (path without query) and `X-Timestamp` (unix seconds, within 5 min). A 401 shows the exact string the server signed |
| `ANY /auth/sigv4/me` | AWS Signature V4 (any region and service). A 401 shows the server's canonical request |
| `GET /openapi.yaml` | OpenAPI 3 description (`openapi.yaml`), with `servers` set to the running port |
| `POST /reset` | Clear state |

## Credentials

| What | Value |
|---|---|
| User (Basic, Digest, JWT login, OAuth password grant, session) | `alice` / `wonderland` |
| Bearer token | `test-token-123` |
| API key | `key-abc` in header `X-API-Key` or query `api_key` |
| JWT secret (HS256) | `rigel-test-secret` |
| OAuth 2.0 confidential client | `rigel-client` / `rigel-secret` (every grant) |
| OAuth 2.0 public client | `rigel-public`, no secret (authorization code with PKCE required, refresh, device code) |
| OAuth 2.0 scopes | `read`, `write` (default: both) |
| HMAC key | `rigel-hmac-key` |
| AWS SigV4 | access key `AKIDRIGELTEST`, secret key `rigel-sigv4-secret`, any region / service |

Token endpoint: Basic header or `client_id` / `client_secret` in the form body. Access tokens
last 1 hour; OAuth refresh tokens are not rotated (the same one keeps working until
`/reset`); JWT refresh tokens are single-use.

## Run the collection from the CLI

```sh
cargo build -p rigel-cli
python3 -I testenv/api-server/server.py &
target/debug/rigel run testenv/api-server/collection -e local --trust
```

Expected: `requests 63, failed 0` and `tests 139, failed 0`. The scripts (chaining, JWT,
PKCE, HMAC) only run in a trusted collection: pass `--trust` for one run, or trust it once
with `rigel trust testenv/api-server/collection`. On another port add
`--env-var base_url=http://127.0.0.1:18081`.

See the 401s for wrong credentials by overriding one variable:

```sh
rigel run testenv/api-server/collection -e local --trust --folder 03-auth --env-var password=nope
```

| Override | Requests that fail, and how |
|---|---|
| `password` | Basic and Digest 401; JWT login 401 (so 07-09 fail too); OAuth password grant: token endpoint `400 invalid_grant`; session login 401 |
| `bearer_token` | 03 Bearer 401 |
| `api_key` | 04 and 05 API key 401 |
| `jwt_secret` | 10 JWT signed by Rigel: 401 "signature does not match" |
| `oauth_client_secret` | 11-13 OAuth: token endpoint `401 invalid_client`, reported as an auth error before the request is sent |
| `oauth_public_client_id` | 14 authorize 400 `invalid_client`; 15 refresh `401 invalid_client` |
| `hmac_key` | 20 HMAC 401 `invalid_signature` |
| `aws_secret_key` / `aws_access_key` | 21 SigV4 401 `invalid_signature` / `invalid_access_key` |

`03-auth/19` and everything in `04-errors` expect a 401/403/404/... and pass when they get it.

## The collection

| Folder | What it covers |
|---|---|
| `01-public` | GET, POST JSON, PUT form, PATCH text, DELETE, OPTIONS, HEAD, a custom method (PURGE), query params, headers, status codes, delay + timeout, redirects (followed and not), cookies (set then sent back by the jar), multipart upload (`data/hello.txt`), urlencoded form, the OpenAPI document |
| `02-crud` | Create (pre-request script picks a unique name, tests save `item_id` and `item_etag`), read, conditional GET 304, PUT with `If-Match`, PATCH, search, DELETE 204, 404 afterwards |
| `03-auth` | One request per auth kind (table below) |
| `04-errors` | 401 Basic wrong password, 401 no token, 401 JWT wrong secret, 401 expired JWT, 403 insufficient scope, 401 `invalid_client`, 401 bad HMAC, 404, 422, 409, 400 bad JSON, 412 stale `If-Match`, 405 with `Allow`, 415, 404 unknown route |

Environment `local` (`environments/local.toml`) holds `base_url` and every credential;
secrets are `secret = true`, so they are masked. Rigel never writes secret values to disk:
if you save the environment in the desktop app, the file's secret values are blanked and the
values go to the OS keychain (`git checkout testenv/api-server/collection/environments`
restores the file).

### Which auth Rigel does natively and which needs a script

| Kind | Request | How |
|---|---|---|
| Basic | `03-auth/01` | Auth type **Basic** |
| Digest | `03-auth/02` | Auth type **Digest** (Rigel answers the 401 challenge) |
| Bearer | `03-auth/03` | Auth type **Bearer** |
| API key (header / query) | `03-auth/04`, `05` | Auth type **API Key**, Add to Header / Query |
| JWT login, then reuse | `03-auth/06`-`09` | Tests script saves `access_token` / `refresh_token` (`pm.environment.set`), later requests use **Bearer** `{{jwt_access_token}}` |
| JWT signed by Rigel | `03-auth/10` | Auth type **JWT** (HS256, secret, payload); a pre-request script computes `exp` |
| OAuth 2.0 client credentials | `03-auth/11`, `12` | Auth type **OAuth 2.0**, Basic header and Body client authentication |
| OAuth 2.0 password | `03-auth/13` | Auth type **OAuth 2.0**, grant Password |
| OAuth 2.0 authorization code + PKCE | `03-auth/14`, `15` | 14 does the flow by script (verifier + S256 challenge with CryptoJS, follow the redirect, exchange the code with `pm.sendRequest`) and saves the refresh token; 15 uses auth type **OAuth 2.0**, grant Authorization code, which refreshes with it without a browser |
| Session cookie | `03-auth/16`-`19` | No auth type: Rigel's cookie jar carries the `session` cookie |
| HMAC signing | `03-auth/20` | Pre-request script (CryptoJS `HmacSHA256`) fills `{{hmac_signature}}` / `{{hmac_timestamp}}` headers |
| AWS SigV4 | `03-auth/21` | Auth type **AWS SigV4** |
| OAuth 2.0 implicit, device code | none (interactive) | Auth type **OAuth 2.0**, by hand (checklist below) |

## Open it in the desktop app

1. Start the server (above).
2. Open `testenv/api-server/collection` (welcome screen Open, or
   `cargo run -p rigel-desktop --release -- testenv/api-server/collection`).
3. Click **Trust this collection** in the banner (scripts do not run otherwise).
4. Pick the environment **local**.
5. Send requests one by one, or run everything with the Runner (Cmd-Alt-R). Only a run
   executes the collection setup that calls `POST /reset`; single sends do not need it.

## Manual checklist: the desktop Auth tab

For each row: open the request, check that the Auth tab shows these values (or fill them in
on a new request), Send, compare with the expected result, then break one value and Send
again. `{{...}}` values come from the `local` environment.

| Auth type in the UI | Request | Fill in | Expected | Break it |
|---|---|---|---|---|
| Basic | `03-auth/01` | Username `{{username}}`, Password `{{password}}` | 200, `"auth": "basic"`, `"user": "alice"` | Password `nope`: 401, `WWW-Authenticate: Basic realm="rigel-test"` |
| Digest | `03-auth/02` | Username `{{username}}`, Password `{{password}}` | 200, `"qop": "auth"`; the timeline shows the 401 challenge then the 200 | Password `nope`: 401 `invalid_credentials` |
| Bearer | `03-auth/03` | Token `{{bearer_token}}` | 200, `"auth": "bearer"` | Token `x`: 401 `invalid_token` |
| API Key (header) | `03-auth/04` | Key `X-API-Key`, Value `{{api_key}}`, Add to Header | 200, `"via": "header"` | Value `x`: 401 |
| API Key (query) | `03-auth/05` | Key `api_key`, Value `{{api_key}}`, Add to Query | 200, `"via": "query"`; the URL shows `?api_key=` | Value `x`: 401 |
| Bearer after a login | `03-auth/06`, then `07` | 06 has no auth; 07: Bearer `{{jwt_access_token}}` | 06: 200 and `jwt_access_token` set in the environment; 07: 200 `"auth": "jwt"` | Send 08 twice: the second is 401 "already used" |
| JWT | `03-auth/10` | Algorithm HS256, Secret `{{jwt_secret}}`, Payload `{"sub":"{{username}}","exp":{{jwt_exp}}}`, Header prefix Bearer, Add to Header | 200, `claims.sub` is `alice` | Secret `x`: 401 "signature does not match"; remove `exp`: 401 "no numeric exp claim" |
| OAuth 2.0, Client credentials | `03-auth/11` | Token URL `{{base_url}}/oauth/token`, Client ID `{{oauth_client_id}}`, Client secret `{{oauth_client_secret}}`, Scope `read write`, Client authentication Basic header | 200, `"grant": "client_credentials"` | Client secret `x`: send fails with `invalid_client` before the request goes out |
| OAuth 2.0, Client credentials, Body | `03-auth/12` | Same, Scope `write`, Client authentication Body | 200 on `/auth/oauth/admin` | Scope `read` (see `04-errors/05`): 403 `insufficient_scope` |
| OAuth 2.0, Password | `03-auth/13` | Grant Password, Username `{{username}}`, Password `{{password}}` + client fields | 200, `"user": "alice"` | Password `x`: `invalid_grant` |
| OAuth 2.0, Authorization code (PKCE) | `03-auth/15` (send `14` first) | Grant Authorization code, Authorization URL `{{base_url}}/oauth/authorize`, Token URL `{{base_url}}/oauth/token`, Client ID `{{oauth_public_client_id}}`, no secret, Scope `read write`, Refresh token `{{oauth_refresh_token}}` | 200, `"client_id": "rigel-public"` | Clear the Refresh token: Send fails "needs an interactive login" (see gaps) |
| OAuth 2.0, browser login | a new request to `/auth/oauth/me` | Authorization code as above with literal URLs (`http://127.0.0.1:18080/...`), Redirect URI empty, then **Get new token** | The browser opens, the server approves at once and redirects to Rigel's loopback; the token appears under the button | `Authorization URL` with `&deny=1` appended: `access_denied` |
| OAuth 2.0, Implicit | new request | Grant Implicit, Authorization URL `http://127.0.0.1:18080/oauth/authorize`, Client ID `rigel-public`, Get new token | Token shown | none |
| OAuth 2.0, Device code | new request | Grant Device code, Device authorization URL `http://127.0.0.1:18080/oauth/device_authorization`, Token URL `http://127.0.0.1:18080/oauth/token`, Client ID `rigel-public`, Get new token | Browser opens the verification link (that approves), the token appears | none |
| AWS SigV4 | `03-auth/21` | Access key `{{aws_access_key}}`, Secret key `{{aws_secret_key}}`, Region `us-east-1`, Service `execute-api` | 200, `"auth": "aws_sigv4"` | Secret `x`: 401, body has the server's canonical request |
| None (cookie session) | `03-auth/16`-`19` | Auth Inherit; nothing to fill | 16 sets the `session` cookie (Cookies view), 17 is 200, 18 logs out, 19 is 401 | Delete the cookie in the Cookies view, send 17: 401 |
| Inherit (HMAC script) | `03-auth/20` | Nothing in Auth; see the pre-request script and the `X-Signature` / `X-Timestamp` headers | 200, `"auth": "hmac"` | Change `hmac_key` in the environment: 401 `invalid_signature`, the body shows `string_to_sign` |

## Import the OpenAPI description

```sh
rigel import testenv/api-server/openapi.yaml /tmp/rigel-test-api   # or Import in the desktop app
```

It imports 46 requests. The importer warns that it cannot map Digest
(`http` scheme `digest`), an API key in a cookie, or more than one OAuth flow per scheme (it
keeps client credentials).

## Known gaps in Rigel found with this server

- Desktop: **Send** runs auth non-interactively, so OAuth 2.0 authorization code, implicit
  and device code only work on Send with a refresh token; **Get new token** runs the browser
  flow but its token is not used by Send ("not stored"), and it reads the form values as
  typed, so `{{base_url}}` in the URLs is not resolved (use literal URLs there).
- No auth type for a custom HMAC signature; it needs a pre-request script.
- The CLI masks a word of 8+ characters after "bearer", "basic", "digest" or "token" in its
  output, so test titles such as "token accepted" or messages such as "token endpoint" print
  as `token [REDACTED]`.
- Over HTTP/1.1 Rigel sends header names in lower case (`x-client`, not `X-Client`). That is
  valid HTTP, but a header shows on the server differently from how it was typed.
