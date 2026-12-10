# Suite D: Authorization

Automated cases run with `scripts/qa/run.sh <ID>` (see [`../README.md`](../README.md)).
Unless stated, preconditions are a fresh QA run (temporary settings), the case's own
`testenv/api-server`, the test collection copied, trusted and opened, environment `local`.
Screenshots: `docs/qa/screens/<ID>/`.

## D1.1 Inherit from the collection (01 Health)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `01-public/01-health.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. Auth = Inherit.
- **Automated:** `--qa=D1.1` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## D1.2 Every auth type can be picked from the menu

- **Preconditions:** Collection open, env `local`
- **Test data:** new tab
- **Steps:** Auth tab; open the type menu; pick each of the 14 types.
- **Expected:** Each type is picked and its form shown.
- **Automated:** `--qa=D1.2` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-menu.png`, `02-kind-0.png`, `03-kind-1.png`, `04-kind-2.png`, `05-kind-3.png`, `06-kind-4.png`, `07-kind-5.png`, `08-kind-6.png`, `09-kind-7.png`, `10-kind-8.png`, `11-kind-9.png`, `12-kind-10.png`, `13-kind-11.png`, `14-kind-12.png`, `15-kind-13.png`

## D2.1 Basic: success

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `03-auth/01-basic.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. Basic success.
- **Automated:** `--qa=D2.1` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## D2.2 Basic: wrong password

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `04-errors/01-basic-wrong-password.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 401; every script test green. Wrong credential.
- **Automated:** `--qa=D2.2` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## D2.3 Bearer: success

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `03-auth/03-bearer.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. Bearer success.
- **Automated:** `--qa=D2.3` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## D2.4 Bearer: missing token

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `04-errors/02-bearer-missing.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 401; every script test green. Missing credential.
- **Automated:** `--qa=D2.4` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## D2.5 API key in a header: success

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `03-auth/04-api-key-header.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. Header API key.
- **Automated:** `--qa=D2.5` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## D2.6 API key in the query: success

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `03-auth/05-api-key-query.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. Query API key.
- **Automated:** `--qa=D2.6` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## D2.7 Basic typed in the Auth tab: right, wrong, missing

- **Preconditions:** Collection open, env `local`
- **Test data:** `{{base_url}}/auth/basic/me`
- **Steps:** Auth ▸ Basic; type `{{username}}`/`{{password}}`, Send; `alice`/`not-the-password`, Send; empty, Send.
- **Expected:** 200 / 401 / 401.
- **Automated:** `--qa=D2.7` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-basic-right.png`, `02-basic-wrong.png`, `03-basic-missing.png`

## D2.8 Bearer typed in the Auth tab: right, wrong, missing

- **Preconditions:** Collection open, env `local`
- **Test data:** `{{base_url}}/auth/bearer/me`
- **Steps:** Auth ▸ Bearer; `{{bearer_token}}`, `wrong-token`, empty; Send each.
- **Expected:** 200 / 401 / 401.
- **Automated:** `--qa=D2.8` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-bearer-right.png`, `02-bearer-wrong.png`, `03-bearer-missing.png`

## D2.9 API key typed in the Auth tab: right, wrong, missing

- **Preconditions:** Collection open, env `local`
- **Test data:** `{{base_url}}/auth/apikey/me`
- **Steps:** Auth ▸ API Key; key `X-API-Key`, value `{{api_key}}` / `nope` / empty; Send each.
- **Expected:** 200 / 401 / 401.
- **Automated:** `--qa=D2.9` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-apikey-right.png`, `02-apikey-wrong.png`, `03-apikey-missing.png`

## D3.1 OAuth2 client credentials (Basic header)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `03-auth/11-oauth2-client-credentials.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. Token fetched with Get new token on Send.
- **Automated:** `--qa=D3.1` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## D3.2 OAuth2 client credentials (body), write scope

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `03-auth/12-oauth2-client-credentials-body.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. Client credentials in the body; write scope.
- **Automated:** `--qa=D3.2` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## D3.3 OAuth2 password grant

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `03-auth/13-oauth2-password.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. Password grant.
- **Automated:** `--qa=D3.3` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## D3.4 OAuth2 auth code + PKCE by script

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `03-auth/14-oauth2-pkce-by-script.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. PKCE done by a script.
- **Automated:** `--qa=D3.4` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## D3.5 OAuth2 authorization code + PKCE (auth type, refresh token from 14)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `03-auth/15-oauth2-auth-code.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. Send 03-auth/14 first (its script saves `oauth_refresh_token`), then 15: the Authorization code type gets its token with that refresh token. The interactive browser sign-in is in the manual checklist.
- **Automated:** `--qa=D3.5` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-auth-code.png`

## D3.6 OAuth2: token without the write scope (403)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `04-errors/05-oauth-insufficient-scope.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 403; every script test green. Wrong scope.
- **Automated:** `--qa=D3.6` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## D3.7 OAuth2: wrong client secret (401)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `04-errors/06-oauth-wrong-client-secret.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 401; every script test green. Wrong client secret.
- **Automated:** `--qa=D3.7` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## D3.8 JWT login chain: login, use, refresh, use again

- **Preconditions:** Collection open, env `local`
- **Test data:** `03-auth/06..09`
- **Steps:** Send JWT login, me, refresh, me again.
- **Expected:** All 200; tokens saved by scripts are used. They are held in memory only, as run values ("From earlier steps"): no file of the project changes, and the Scripts tab says "Variables scripts set last for this session; they are never saved to files."
- **Automated:** `--qa=D3.8` (`apps/rigel-desktop/src/qa/d.rs`), `e2e_tests::http::http_script_variables_are_never_written_to_files`
- **Screenshots:** `01-refreshed.png`, `02-scripts-note.png`

## D3.9 Session cookie chain: login, me, logout, refused

- **Preconditions:** Collection open, env `local`
- **Test data:** `03-auth/16..19`
- **Steps:** Send session login, me, logout, me.
- **Expected:** 200, 200, 200, 401.
- **Automated:** `--qa=D3.9` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-after-logout.png`

## D5.1 Digest (MD5, qop=auth)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `03-auth/02-digest.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. Digest MD5 qop=auth.
- **Automated:** `--qa=D5.1` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## D5.2 JWT signed by Rigel (JWT auth type)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `03-auth/10-jwt-signed-by-rigel.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. JWT auth type HS256.
- **Automated:** `--qa=D5.2` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## D5.3 JWT signed with the wrong secret (401)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `04-errors/03-jwt-wrong-secret.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 401; every script test green. Wrong secret.
- **Automated:** `--qa=D5.3` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## D5.4 Expired JWT (401)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `04-errors/04-jwt-expired.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 401; every script test green. Expired.
- **Automated:** `--qa=D5.4` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## D5.5 AWS Signature V4

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `03-auth/21-aws-sigv4.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. SigV4.
- **Automated:** `--qa=D5.5` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## D5.6 HMAC signing by script

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `03-auth/20-hmac.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. HMAC by script.
- **Automated:** `--qa=D5.6` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## D5.7 HMAC with a bad signature (401)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `04-errors/07-hmac-bad-signature.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 401; every script test green. Bad signature.
- **Automated:** `--qa=D5.7` (`apps/rigel-desktop/src/qa/d.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## Manual checklist

Steps a script cannot or must not do (OS dialogs, the system browser, your clipboard,
the network). Run them by hand before a release.

| ID | What | Steps | Expected |
|---|---|---|---|
| D-M1 | OAuth2 auth code in the real browser | 15 OAuth2 authorization code ▸ Get new token. | The system browser opens the local sign-in; approve; token arrives. |
| D-M2 | Implicit and device flows, OAuth 1.0, NTLM, Hawk, Akamai, ASAP | Auth ▸ each type against a server that supports it. | testenv/api-server does not serve these: engine tests cover the signing. |
| D-M3 | Secrets in the OS keychain | Real (non-QA) run: set a secret in an environment; quit; inspect the TOML. | Value only in the keychain; TOML has no value (QA runs keep secrets in memory). |
