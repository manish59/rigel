# Suite F: Responses

Automated cases run with `scripts/qa/run.sh <ID>` (see [`../README.md`](../README.md)).
Unless stated, preconditions are a fresh QA run (temporary settings), the case's own
`testenv/api-server`, the test collection copied, trusted and opened, environment `local`.
Screenshots: `docs/qa/screens/<ID>/`.

## F1.1 Response views: Pretty, Tree, Raw, Headers, Cookies, Tests, Timeline

- **Preconditions:** Collection open, env `local`
- **Test data:** `14 Server sets cookies`
- **Steps:** Send; click Pretty, Tree, Raw, Headers, Cookies, Tests, Timeline.
- **Expected:** Each view renders.
- **Automated:** `--qa=F1.1` (`apps/rigel-desktop/src/qa/f.rs`)
- **Screenshots:** `01-pretty.png`, `02-tree.png`, `03-raw.png`, `04-headers.png`, `05-cookies.png`, `06-tests.png`, `07-timeline.png`

## F1.2 Status, time and size in the response bar

- **Preconditions:** Collection open, env `local`
- **Test data:** `10 Slow response`
- **Steps:** Send.
- **Expected:** Status 200, time ≥ 300 ms, size > 0.
- **Automated:** `--qa=F1.2` (`apps/rigel-desktop/src/qa/f.rs`)
- **Screenshots:** `01-timing.png`

## F2.1 Connection refused is shown as an error

- **Preconditions:** Collection open, env `local`
- **Test data:** new tab
- **Steps:** URL `http://127.0.0.1:9/`; Send; **Details**.
- **Expected:** An error card (connection refused), not a response.
- **Automated:** `--qa=F2.1` (`apps/rigel-desktop/src/qa/f.rs`)
- **Screenshots:** `01-refused.png`, `02-details.png`

## F2.2 Timeout is shown as an error

- **Preconditions:** Collection open, env `local`
- **Test data:** `{{base_url}}/delay/3000`
- **Steps:** Settings: timeout 400; Send.
- **Expected:** A timeout error.
- **Automated:** `--qa=F2.2` (`apps/rigel-desktop/src/qa/f.rs`)
- **Screenshots:** `01-timeout.png`

## F3.1 Find in the response

- **Preconditions:** Collection open, env `local`
- **Test data:** `02 Echo POST JSON`
- **Steps:** Send; Find in response; type `trace`; next; close.
- **Expected:** Matches highlighted; next moves; close hides the bar.
- **Automated:** `--qa=F3.1` (`apps/rigel-desktop/src/qa/f.rs`)
- **Screenshots:** `01-find.png`

## Manual checklist

Steps a script cannot or must not do (OS dialogs, the system browser, your clipboard,
the network). Run them by hand before a release.

| ID | What | Steps | Expected |
|---|---|---|---|
| F-M1 | Copy body / copy as cURL | Response ▸ Copy. | Clipboard holds the body (QA runs never write your clipboard). |
| F-M2 | Save response | Response ▸ Save… (OS dialog). | File written. |
| F-M3 | DNS failure | URL `http://nonexistent.invalid/`. | A DNS error card (uses your resolver: manual). |
