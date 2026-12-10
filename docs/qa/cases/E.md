# Suite E: Variables and environments

Automated cases run with `scripts/qa/run.sh <ID>` (see [`../README.md`](../README.md)).
Unless stated, preconditions are a fresh QA run (temporary settings), the case's own
`testenv/api-server`, the test collection copied, trusted and opened, environment `local`.
Screenshots: `docs/qa/screens/<ID>/`.

## E1.1 Switch environment: always one picked, local resolves

- **Preconditions:** Project open, env `local`
- **Test data:** `01 Health`
- **Steps:** Environment button (the picker has no "No environment" row, ADR 0030); pick `local`; Send.
- **Expected:** `local` is the one picked; `{{base_url}}` resolves and the request answers 200.
- **Automated:** `--qa=E1.1` (`apps/rigel-desktop/src/qa/e.rs`)
- **Screenshots:** `01-picker.png`, `02-local.png`

## E1.2 Environment editor opens from the title bar

- **Preconditions:** Collection open, env `local`
- **Test data:** -
- **Steps:** Environment button; **Edit environments…** in the picker.
- **Expected:** The editor shows the environment grid: a column per environment (`local`) and its variables.
- **Automated:** `--qa=E1.2` (`apps/rigel-desktop/src/qa/e.rs`)
- **Screenshots:** `01-picker.png`, `02-editor.png`

## E2.1 Unresolved variable is reported before sending

- **Preconditions:** Collection open, env `local`
- **Test data:** new tab
- **Steps:** URL `{{nope_host}}/x`; Send.
- **Expected:** The error names `nope_host`.
- **Automated:** `--qa=E2.1` (`apps/rigel-desktop/src/qa/e.rs`)
- **Screenshots:** `01-unresolved.png`

## E2.2 Resolved value preview under the URL

- **Preconditions:** Collection open, env `local`
- **Test data:** `01 Health`
- **Steps:** Look under the URL; click the `{{base_url}}` chip.
- **Expected:** The resolved value is shown; the chip opens the variable popover.
- **Automated:** `--qa=E2.2` (`apps/rigel-desktop/src/qa/e.rs`)
- **Screenshots:** `01-var-popover.png`

## E3.1 Dynamic variables ($guid, $randomInt, $timestamp)

- **Preconditions:** Collection open, env `local`
- **Test data:** new tab
- **Steps:** URL `{{base_url}}/echo?id={{$guid}}&n={{$randomInt}}&t={{$timestamp}}`; Send.
- **Expected:** A UUID, a number, a timestamp arrive.
- **Automated:** `--qa=E3.1` (`apps/rigel-desktop/src/qa/e.rs`)
- **Screenshots:** `01-dynamic.png`

## Manual checklist

Steps a script cannot or must not do (OS dialogs, the system browser, your clipboard,
the network). Run them by hand before a release.

| ID | What | Steps | Expected |
|---|---|---|---|
| E-M1 | Secret references (Vault/AWS/Azure/GCP) | Settings ▸ secret reference ▸ Test. | Needs those services: manual. |
