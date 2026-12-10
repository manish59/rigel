# Suite G: Scripts and tests

Automated cases run with `scripts/qa/run.sh <ID>` (see [`../README.md`](../README.md)).
Unless stated, preconditions are a fresh QA run (temporary settings), the case's own
`testenv/api-server`, the test collection copied, trusted and opened, environment `local`.
Screenshots: `docs/qa/screens/<ID>/`.

## G1.1 Pre-request script sets a variable the URL uses

- **Preconditions:** Collection open, env `local`
- **Test data:** new tab `{{base_url}}/echo?who={{qa_who}}`
- **Steps:** Scripts ▸ Pre-request; type `pm.variables.set("qa_who", "from-script")`; Send.
- **Expected:** The URL used `from-script`.
- **Automated:** `--qa=G1.1` (`apps/rigel-desktop/src/qa/g.rs`)
- **Screenshots:** `01-pre-script.png`

## G1.2 console.log shows in the Console

- **Preconditions:** Collection open, env `local`
- **Test data:** new tab
- **Steps:** Pre-request `console.log("qa-hello-console")`; Send; ⌥⌘C.
- **Expected:** The Console opens with the line.
- **Automated:** `--qa=G1.2` (`apps/rigel-desktop/src/qa/g.rs`)
- **Screenshots:** `01-console.png`

## G2.1 Passing and failing tests in the Tests view

- **Preconditions:** Collection open, env `local`
- **Test data:** new tab
- **Steps:** Post-response, language JavaScript (new scripts start in Python, the default script language setting): one passing and one failing `pm.test`; Send; Tests view.
- **Expected:** 1 passed, 1 failed with its message.
- **Automated:** `--qa=G2.1` (`apps/rigel-desktop/src/qa/g.rs`)
- **Screenshots:** `01-tests-script.png`, `02-tests-view.png`

## G2.2 A script error is reported, the request still runs

- **Preconditions:** Collection open, env `local`
- **Test data:** new tab
- **Steps:** Post-response `this is not javascript (`; Send.
- **Expected:** The response is shown; the script error is reported.
- **Automated:** `--qa=G2.2` (`apps/rigel-desktop/src/qa/g.rs`)
- **Screenshots:** `01-script-error.png`

## G6.1 An endless loop is stopped by the sandbox

- **Preconditions:** Collection open, env `local`
- **Test data:** new tab
- **Steps:** Pre-request `while (true) {}`; Send.
- **Expected:** The sandbox stops the script (time limit); the app stays responsive.
- **Automated:** `--qa=G6.1` (`apps/rigel-desktop/src/qa/g.rs`)
- **Screenshots:** `01-loop-stopped.png`

## G7.1 Untrusted collection runs no scripts until trusted

- **Preconditions:** A copy of the collection at an untrusted path
- **Test data:** `testenv/api-server/collection`
- **Steps:** Open it; open `01 Health`; Send; click **Trust this collection**; Send.
- **Expected:** Before: banner, no tests run. After: tests run and pass.
- **Automated:** `--qa=G7.1` (`apps/rigel-desktop/src/qa/g.rs`)
- **Screenshots:** `01-untrusted.png`, `02-trusted.png`

## Manual checklist

Steps a script cannot or must not do (OS dialogs, the system browser, your clipboard,
the network). Run them by hand before a release.

| ID | What | Steps | Expected |
|---|---|---|---|
| G-M1 | Python scripts (*_test.py) | Runner ▸ Tests mode. | Needs Python on PATH. |
