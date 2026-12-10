# Suite H: Collection runner

Automated cases run with `scripts/qa/run.sh <ID>` (see [`../README.md`](../README.md)).
Unless stated, preconditions are a fresh QA run (temporary settings), the case's own
`testenv/api-server`, the test collection copied, trusted and opened, environment `local`.
Screenshots: `docs/qa/screens/<ID>/`.

## H1.1 Run one folder: every request passes

- **Preconditions:** Collection open, env `local`
- **Test data:** folder `01-public`
- **Steps:** ⌥⌘R; open the Folder dropdown and click `01-public`; **Run**.
- **Expected:** 18 results, all passing.
- **Automated:** `--qa=H1.1` (`apps/rigel-desktop/src/qa/h.rs`)
- **Screenshots:** `01-runner.png`, `02-finished.png`

## H1.2 Run the whole collection

- **Preconditions:** Collection open, env `local`
- **Test data:** whole collection
- **Steps:** ⌥⌘R; Folder = all; **Run**.
- **Expected:** Every request runs (order-dependent chains noted). A `{{name}}` written only in a request's docs is not reported as an unset value before the run.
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

## H1.5 Run folder / Run collection from the sidebar; the Folder dropdown

- **Preconditions:** Collection open, env `local`; a nested folder `02-crud/qa-nested` with one request (written by the case)
- **Test data:** -
- **Steps:** Right-click `QA nested` ▸ **Run folder…**; **Run**; open the Folder dropdown; click `01-public`; **Run**; close the runner (⌥⌘R); collapse the folders; right-click the empty sidebar ▸ **Run project…**.
- **Expected:** The runner opens on the right-clicked folder and runs its one request; the dropdown lists "Whole project" first, then the top-level folder and every folder, each one level deeper than its parent (ADR 0035); picking `01-public` runs its 18 requests; Run project… opens the runner on the whole project.
- **Automated:** `--qa=H1.5` (`apps/rigel-desktop/src/qa/h.rs`), `e2e_tests::runner::run_folder_from_the_sidebar_menu`
- **Screenshots:** `01-folder-menu.png`, `02-runner-on-folder.png`, `03-folder-dropdown.png`, `04-collection-menu.png`, `05-runner-on-collection.png`

## Manual checklist

Steps a script cannot or must not do (OS dialogs, the system browser, your clipboard,
the network). Run them by hand before a release.

| ID | What | Steps | Expected |
|---|---|---|---|
| H-M1 | Data file (CSV/JSON) | Runner ▸ Data… (OS dialog) ▸ pick a CSV. | One iteration per row. |
| H-M2 | Export JUnit / JSON | After a run ▸ Export JUnit (OS save dialog). | File written. |
