# Suite C: HTTP requests

Automated cases run with `scripts/qa/run.sh <ID>` (see [`../README.md`](../README.md)).
Unless stated, preconditions are a fresh QA run (temporary settings), the case's own
`testenv/api-server`, the test collection copied, trusted and opened, environment `local`.
Screenshots: `docs/qa/screens/<ID>/`.

## C1.1 GET (01 Health)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `01-public/01-health.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. GET.
- **Automated:** `--qa=C1.1` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## C1.2 POST JSON (02 Echo)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `01-public/02-echo-post-json.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. Two `tag` params, X-Trace-Id header, JSON body echoed.
- **Automated:** `--qa=C1.2` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## C1.3 PUT urlencoded (03 Echo)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `01-public/03-echo-put-form.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. Urlencoded, reserved characters survive.
- **Automated:** `--qa=C1.3` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## C1.4 PATCH raw text (04 Echo)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `01-public/04-echo-patch-text.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. Raw text body.
- **Automated:** `--qa=C1.4` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## C1.5 DELETE (05 Echo)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `01-public/05-echo-delete.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. DELETE.
- **Automated:** `--qa=C1.5` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## C1.6 OPTIONS (06 Echo)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `01-public/06-echo-options.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. OPTIONS.
- **Automated:** `--qa=C1.6` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## C1.7 HEAD (07 Echo)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `01-public/07-echo-head.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. Headers, no body.
- **Automated:** `--qa=C1.7` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## C1.8 Custom method PURGE (08 Echo)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `01-public/08-echo-custom-method.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. PURGE.
- **Automated:** `--qa=C1.8` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## C1.9 Any status code (09, 418)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `01-public/09-status-418.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 418; every script test green. Any status code.
- **Automated:** `--qa=C1.9` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## C1.10 Method dropdown: every method on a new tab

- **Preconditions:** Collection open, env `local`
- **Test data:** new tab, URL `{{base_url}}/echo`
- **Steps:** For each method: click the method button, click the method, click Send.
- **Expected:** The echo reports each method (HEAD: 200, no body).
- **Automated:** `--qa=C1.10` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-method-menu.png`, `02-options-sent.png`

## C1.11 Custom method typed in the dropdown

- **Preconditions:** Collection open, env `local`
- **Test data:** `{{base_url}}/echo`
- **Steps:** Click the method button; type `purge` in its field; Enter; Send.
- **Expected:** Method becomes PURGE; the server saw PURGE.
- **Automated:** `--qa=C1.11` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-purge.png`

## C1.12 CRUD chain (02-crud, in order)

- **Preconditions:** Collection open, env `local`
- **Test data:** `02-crud`
- **Steps:** Send 01 list … 09 gone in order.
- **Expected:** 200, 201, 200, 304, 200, 200, 200, 204, 404, all tests green.
- **Automated:** `--qa=C1.12` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-step-2.png`, `02-step-4.png`

## C2.1 Params: toggle a row, the URL follows

- **Preconditions:** Collection open, env `local`
- **Test data:** `02 Echo POST JSON`
- **Steps:** Params tab; click the checkbox of the second `tag`; Send.
- **Expected:** URL drops `tag=b`; server gets `tag=a` only.
- **Automated:** `--qa=C2.1` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-params.png`, `02-toggled.png`

## C2.2 Params: typing a query in the URL fills the table

- **Preconditions:** Collection open, env `local`
- **Test data:** new tab
- **Steps:** Type URL `{{base_url}}/echo?color=blue&size=10`; Params tab.
- **Expected:** Two rows color=blue, size=10; server gets them.
- **Automated:** `--qa=C2.2` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-from-url.png`

## C2.3 Params: add a row by typing

- **Preconditions:** Collection open, env `local`
- **Test data:** new tab
- **Steps:** Params tab; **+ Add parameter**; type key `lang`, value `en`; ✕ the row.
- **Expected:** URL shows `lang=en`; ✕ removes it.
- **Automated:** `--qa=C2.3` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-added.png`

## C3.1 Headers: add, toggle, sent or not

- **Preconditions:** Collection open, env `local`
- **Test data:** `{{base_url}}/headers`
- **Steps:** Headers tab; **+ Add header**; type `X-QA-Case: C3.1`; Send; untick it; Send.
- **Expected:** Sent when on, not sent when off.
- **Automated:** `--qa=C3.1` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-added.png`, `02-toggled-off.png`

## C3.2 Headers: presets and auto headers

- **Preconditions:** Collection open, env `local`
- **Test data:** `{{base_url}}/headers`
- **Steps:** Headers tab; **Presets ▾**; click the first preset; open the auto headers section.
- **Expected:** Preset adds headers; auto headers (User-Agent, …) are listed.
- **Automated:** `--qa=C3.2` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-presets.png`, `02-auto-headers.png`

## C3.3 Headers: bulk edit

- **Preconditions:** Collection open, env `local`
- **Test data:** `{{base_url}}/headers`
- **Steps:** Headers tab; **Bulk edit**; type `X-One: 1` / `X-Two: 2`; **Key-value edit**; Send.
- **Expected:** Two rows; both sent.
- **Automated:** `--qa=C3.3` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-bulk.png`

## C4.1 Body: none

- **Preconditions:** Collection open, env `local`
- **Test data:** POST `{{base_url}}/echo`
- **Steps:** Body tab; **none**; Send.
- **Expected:** No body sent.
- **Automated:** `--qa=C4.1` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-none.png`

## C4.2 Body: JSON typed in the editor, beautify

- **Preconditions:** Collection open, env `local`
- **Test data:** POST echo
- **Steps:** Body ▸ raw ▸ JSON; type `{"name":"Ada","tags":[1,2]}`; **Beautify**; Send.
- **Expected:** Formatted with 2-space indent; server parses JSON; Content-Type application/json.
- **Automated:** `--qa=C4.2` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-json.png`

## C4.3 Body: raw text, XML and HTML

- **Preconditions:** Collection open, env `local`
- **Test data:** POST echo
- **Steps:** Body ▸ raw; for Text, XML, HTML: pick the language, type a sample, Send.
- **Expected:** Body echoed exactly; Content-Type per language.
- **Automated:** `--qa=C4.3` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-xml.png`

## C4.4 Body: GraphQL query and variables

- **Preconditions:** Collection open, env `local`
- **Test data:** POST echo
- **Steps:** Body ▸ GraphQL; type `query { me { id } }`; Send.
- **Expected:** JSON body with the query.
- **Automated:** `--qa=C4.4` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-graphql.png`

## C4.5 Body: form-data and urlencoded rows typed

- **Preconditions:** Collection open, env `local`
- **Test data:** POST echo
- **Steps:** Body ▸ x-www-form-urlencoded; **+**; type `city` = `Zürich & Co`; Send; switch to form-data; Send.
- **Expected:** Value decoded exactly; multipart Content-Type.
- **Automated:** `--qa=C4.5` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-urlencoded.png`, `02-form-data.png`

## C4.6 Multipart with a file (16 Upload)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `01-public/16-upload.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. Multipart with a file: name, size, sha256 reported.
- **Automated:** `--qa=C4.6` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## C4.7 Urlencoded form (17 Form)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `01-public/17-form.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. Urlencoded form.
- **Automated:** `--qa=C4.7` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## C5.1 Redirects followed (12)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `01-public/12-redirect-follow.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. 3 redirects followed.
- **Automated:** `--qa=C5.1` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## C5.2 Redirects not followed (13)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `01-public/13-redirect-no-follow.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 302; every script test green. Redirect not followed.
- **Automated:** `--qa=C5.2` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## C5.3 Slow response within the timeout (10)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `01-public/10-delay.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. 300 ms delay inside a 5 s timeout.
- **Automated:** `--qa=C5.3` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## C5.4 Timeout shorter than the server delay fails

- **Preconditions:** Collection open, env `local`
- **Test data:** `{{base_url}}/delay/3000`
- **Steps:** Settings tab; timeout 500; Send.
- **Expected:** A timeout error.
- **Automated:** `--qa=C5.4` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-settings.png`, `02-timed-out.png`

## C5.5 Redirect setting toggled off

- **Preconditions:** Collection open, env `local`
- **Test data:** `12 Follow a redirect chain`
- **Steps:** Settings tab; turn **Follow redirects** off; Send.
- **Expected:** 302 shown (first hop).
- **Automated:** `--qa=C5.5` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-redirects-off.png`

## C5.6 Cookies set by one request go out with the next

- **Preconditions:** Collection open, env `local`
- **Test data:** 14, 15 cookies
- **Steps:** Send 14 (sets cookies); Cookies view; send 15.
- **Expected:** Cookies listed; 15 sends them back (tests green).
- **Automated:** `--qa=C5.6` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-cookies-set.png`, `02-cookies-read.png`

## C5.8 OpenAPI document (18)

- **Preconditions:** Collection open, env `local`
- **Test data:** `testenv/api-server/collection`: `01-public/18-openapi.req.toml`
- **Steps:** Click the request in the sidebar (expanding its folder, scrolling if needed); click **Send**; open **Tests** if it has tests.
- **Expected:** Status 200; every script test green. OpenAPI JSON.
- **Automated:** `--qa=C5.8` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-request.png`, `02-response.png`, `03-tests.png`

## C6.1 Find and replace in the body editor

- **Preconditions:** Collection open, env `local`
- **Test data:** POST echo, JSON body
- **Steps:** Type a JSON body; **Find** (⌘F); replace toggle; type `cat` / `dog`; **Replace all**.
- **Expected:** Every match replaced.
- **Automated:** `--qa=C6.1` (`apps/rigel-desktop/src/qa/c.rs`)
- **Screenshots:** `01-find-open.png`, `02-find-typed.png`

## Manual checklist

Steps a script cannot or must not do (OS dialogs, the system browser, your clipboard,
the network). Run them by hand before a release.

| ID | What | Steps | Expected |
|---|---|---|---|
| C-M1 | Binary body file | Body ▸ binary ▸ Choose file… (OS dialog) ▸ Send to /echo. | Bytes echoed; Content-Type suggestion applied. |
| C-M2 | Form-data file part | Body ▸ form-data ▸ row ⋯ ▸ choose a file. | Server reports name/size (C4.6 covers the saved request). |
| C-M3 | gzip/br/zstd, TLS verify off, custom CA, mTLS, proxy | Needs the testenv TLS/proxy targets (other lanes); see TESTING_STRATEGY. | Covered by e2e_tests::http (tls, redirect) where automated. |
