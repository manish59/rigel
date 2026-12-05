# Suite H: Collection runner

Automated cases run with `scripts/qa/run.sh <ID>` (see [`../README.md`](../README.md)).
Unless stated, preconditions are a fresh QA run (temporary settings), the case's own
`testenv/api-server`, the test collection copied, trusted and opened, environment `local`.
Screenshots: `docs/qa/screens/<ID>/`.

## H1.1 Run one folder: every request passes

- **Preconditions:** Collection open, env `local`
- **Test data:** folder `01-public`
- **Steps:** ⌥⌘R; click the Folder chip until `01-public`; **Run**.
- **Expected:** 18 results, all passing.
- **Automated:** `--qa=H1.1` (`apps/rigel-desktop/src/qa/h.rs`)
- **Screenshots:** `01-runner.png`, `02-finished.png`

## H1.2 Run the whole collection

- **Preconditions:** Collection open, env `local`
- **Test data:** whole collection
- **Steps:** ⌥⌘R; Folder = all; **Run**.
- **Expected:** Every request runs (order-dependent chains noted).
- **Automated:** `--qa=H1.2` (`apps/rigel-desktop/src/qa/h.rs`)
- **Screenshots:** `01-collection.png`

## H1.3 Iterations: 2 runs every request twice

- **Preconditions:** Collection open, env `local`
- **Test data:** `01-public`
- **Steps:** ⌥⌘R; **+** iterations (2); Run.
- **Expected:** 36 results.
- **Automated:** `--qa=H1.3` (`apps/rigel-desktop/src/qa/h.rs`)
- **Screenshots:** `01-two-iterations.png`

## H1.4 Stop on first failure (bail)

- **Preconditions:** A temp folder `05-qa-bail` with ok / failing / ok requests
- **Test data:** -
- **Steps:** ⌥⌘R; folder 05-qa-bail; Run; turn on **Stop on first failure**; Run.
- **Expected:** 3 results, then 2 (stops after the failure).
- **Automated:** `--qa=H1.4` (`apps/rigel-desktop/src/qa/h.rs`)
- **Screenshots:** `01-bailed.png`

## H2.1 Failures: drill into a failed request, Failed only

- **Preconditions:** As H1.4
- **Test data:** -
- **Steps:** Run; click the failed row; **Failed only**.
- **Expected:** Failure details shown; the list filters to failures.
- **Automated:** `--qa=H2.1` (`apps/rigel-desktop/src/qa/h.rs`)
- **Screenshots:** `01-failure-detail.png`, `02-failed-only.png`

## Manual checklist

Steps a script cannot or must not do (OS dialogs, the system browser, your clipboard,
the network). Run them by hand before a release.

| ID | What | Steps | Expected |
|---|---|---|---|
| H-M1 | Data file (CSV/JSON) | Runner ▸ Data… (OS dialog) ▸ pick a CSV. | One iteration per row. |
| H-M2 | Export JUnit / JSON | After a run ▸ Export JUnit (OS save dialog). | File written. |
