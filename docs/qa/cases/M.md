# Suite M: Import, export and code snippets

Automated cases run with `scripts/qa/run.sh <ID>` (see [`../README.md`](../README.md)).
Unless stated, preconditions are a fresh QA run (temporary settings), the case's own
`testenv/api-server`, the test collection copied, trusted and opened, environment `local`.
Fixtures are synthetic and live in [`../data/import/`](../data/import/) (`RIGEL_QA_DATA`
points the app at `docs/qa/data`). Screenshots are written to `$OUT/<ID>/` (not committed).

The Import dialog's **Choose file…** / **Choose folder…** buttons and the Export dialog's
**Save…** open OS dialogs, which cannot be driven. The cases hand the chosen path to the same
code the dialog result goes to (`ImportView::drop_paths`, `ExportView::write`), and the
import target folder is set to the case's scratch folder (with no collection open the dialog
would write next to the open collection or into `~/Documents`). The dialogs themselves are in
the manual checklist at the end.

## M1 Import

### M1.1 Paste cURL with a collection open: added as requests

- **Preconditions:** test collection open
- **Test data:** `curl https://api.example.test/users?page=2 -H 'Accept: application/json'`, then `curl -X POST https://api.example.test/orders -H 'Content-Type: application/json' -d '{"sku":"A-1"}'`
- **Steps:** ⇧⌘I; click the paste box and type the first command; wait for the preview; click **Add request**. Repeat with the second command.
- **Expected:** Detected as cURL; the button says **Add request**; each request is saved into the open collection (2 new `.req.toml` files) and stays open as a tab (GET, POST); the collection stays open.
- **Automated:** `--qa=M1.1` (`apps/rigel-desktop/src/qa/m.rs`); also `e2e_tests::import_curl::two_pasted_curls_both_stay_open_in_the_collection`
- **Screenshots:** `01-paste-1.png`, `02-paste-2.png`, `03-added.png`

### M1.2 Paste cURL with no collection: a new collection

- **Preconditions:** welcome screen (no collection)
- **Test data:** `curl <server>/echo?from=curl -H 'X-QA: 1'`
- **Steps:** ⇧⌘I; type the command; wait for the preview; click **Import**.
- **Expected:** Preview: cURL, 1 request, 0 folders; the button says **Import**; the "Import into a project" dialog suggests a new project in the collections folder; **Create project and import** writes it (with `local`) and opens it.
- **Automated:** `--qa=M1.2`
- **Screenshots:** `01-dialog.png`, `02-preview.png`, `03-imported.png`

### M1.3 – M1.13 Import each file format

- **Preconditions:** test collection open
- **Steps (each):** **Import…** on the welcome screen; choose the file (path handed to the dialog, see above); check the preview counts; click **Import**; **Create project and import**.
- **Expected (each):** the format is detected; preview counts as below (an import with collection variables and no environment gets a `local` one: ADR 0030); a new project is written and opened, restricted ("Restricted mode" banner); the request names on disk match; the project has `max(environments, 1)` environments.

| Case | File (`data/import/`) | Format | Requests, folders, environments | Also checked |
|---|---|---|---|---|
| M1.3 | `postman-v21.postman_collection.json` | postman | 4, 1, 1 | bearer auth, `pm.test` script kept |
| M1.4 | `postman-v20.postman_collection.json` | postman | 3, 1, 0 | basic auth |
| M1.5 | `openapi3.yaml` | openapi | 4, 2, 1 | folders from tags |
| M1.6 | `openapi-split/openapi.yaml` | openapi | 1, 1, 1 | body from `schemas/user.yaml` (relative `$ref`) contains `Ada` |
| M1.7 | `swagger2.json` | openapi | 3, 1, 1 | |
| M1.8 | `session.har` | har | 3, 1, 0 | |
| M1.9 | `insomnia-v4.json` | insomnia | 3, 1, 1 | |
| M1.10 | `bruno-shop/` (folder) | bruno | 3, 1, 1 | warning about Bruno scripts |
| M1.11 | `qa.postman_environment.json` | postman-env | 0, 0, 1 | env "QA staging"; `token` marked secret, empty on disk |
| M1.12 | `calculator.wsdl` | wsdl | 2, 2, 0 | folders are service/port |
| M1.13 | `shop.graphql` | graphql | 3, 2, 1 | subscriptions skipped with a warning |

- **Automated:** `--qa=M1.3` … `--qa=M1.13`
- **Screenshots:** `01-dialog.png`, `02-preview.png`, `03-imported.png` (each case: `dialog`, `preview`, `imported`)

### M1.14 Undetected format: error, then Import as Postman

- **Test data:** `postman-no-schema.json` (a Postman collection without `info.schema`)
- **Steps:** ⇧⌘I; choose the file; read the error; click the first **Import as** chip (Postman); click **Import**.
- **Expected:** "unrecognized" error with the Import as chips; after Import as Postman the preview shows 2 requests (Ping, Echo); the import succeeds.
- **Automated:** `--qa=M1.14`
- **Screenshots:** `01-undetected.png`, `02-as-postman.png`, `03-imported.png`

### M1.15 A folder that is already a Rigel collection opens

- **Steps:** ⇧⌘I; choose a folder that holds a `rigel.toml`.
- **Expected:** The status says "Already a Rigel collection"; clicking the dialog's main button opens the folder itself (no copy is made).
- **Automated:** `--qa=M1.15`
- **Screenshots:** `01-existing.png`, `02-opened.png`

### M1.16 Unreadable paste: error, Import disabled, Cancel

- **Test data:** `hello world`
- **Steps:** ⇧⌘I; type the text; click **Import** (disabled); click **Cancel**; open again and close with ✕.
- **Expected:** An error under the box; **Import** does nothing; Cancel and ✕ close the dialog; nothing written.
- **Automated:** `--qa=M1.16`
- **Screenshots:** `01-error.png`, `02-closed.png`

### M1.17 Same file twice: a second folder, nothing overwritten

- **Steps:** Import `postman-v21.postman_collection.json` (new project); press ⇧⌘I again (no click first) and import it again.
- **Expected:** The second import goes into the open project's `collections/<name>-2`; the first is unchanged. The shortcut works right after an import.
- **Automated:** `--qa=M1.17`; regression `e2e_tests::import_export::shortcuts_work_after_an_import`
- **Screenshots:** `01-dialog.png`, `02-preview.png`, `03-imported.png`, `04-dialog.png`, `05-preview.png`, `06-imported.png`

### M1.18 Drop a file and a Bruno folder on the welcome window

- **Preconditions:** welcome screen
- **Steps:** Drop `openapi-split/openapi.yaml` on the window; **Create project and import**; close the project; drop `bruno-shop/`; **Create project and import**.
- **Expected:** Each becomes a new project in the collections folder (`~/Documents/Rigel`, `RIGEL_COLLECTIONS_DIR` in a QA run) and opens; the split spec's body is resolved from `schemas/user.yaml`; the Bruno folder gives 3 requests (not an empty collection).
- **Automated:** `--qa=M1.18` (the drop is fed to `import_dropped`, the code the window's drop handler calls)
- **Screenshots:** `01-dropped-spec.png`, `02-dropped-bruno.png`

### M1.19 Import from the sidebar

- **Steps:** Click the sidebar's Import button; Escape. Collapse the project node; right-click the empty part of the sidebar; click **Import…**.
- **Expected:** Both open the Import dialog; Escape closes it.
- **Automated:** `--qa=M1.19`
- **Screenshots:** `01-sidebar-button.png`, `02-dialog.png`, `03-preview.png`, `04-imported.png`, `05-menu.png`, `06-from-menu.png`

### M1.20 Postman environment with a collection open

- **Preconditions:** Collection open, env `local`
- **Test data:** `data/import/qa.postman_environment.json` ("QA staging", a secret `token`)
- **Steps:** ⇧⌘I; Choose file… the environment; **Add environment**; do it again.
- **Expected:** The preview says 1 environment and the button is **Add environment** (to the open collection). The first import adds `environments/qa-staging.toml` to the open collection (no new collection) and the toast says "Added environment “QA staging” to …". The second is saved as `QA staging-2` (`qa-staging-2.toml`), the toast says "“QA staging” already exists, saved as “QA staging-2”", and the first file is unchanged. `local` stays active; the secret is blank on disk; both show in the environment picker.
- **Automated:** `--qa=M1.20`, `e2e_tests::import_export::postman_environment_joins_the_open_collection`, `import::logic::tests::environments_are_added_without_overwriting`
- **Screenshots:** `01-preview-1.png`, `02-added-1.png`, `03-preview-2.png`, `04-added-2.png`, `05-env-picker.png`

### M1.21 No project open: one place for imports

- **Preconditions:** welcome screen (no collection open)
- **Test data:** `postman-v21.postman_collection.json`, `openapi3.yaml`
- **Steps:** Click **Import…**; Choose file… the Postman collection; **Import**; look at the dialog's folder; **Create project and import**. Close the project; drop `openapi3.yaml` on the window.
- **Expected:** The dialog says "A project: you pick one, or create one, next" (no **Change…**); its folder is the collections folder (`~/Documents/Rigel`, where **New project** puts projects; `RIGEL_COLLECTIONS_DIR` in a QA run). Both imports become their own new project under it and open; nothing goes to the app's data folder. cURL from the clipboard goes there too (`e2e_tests`: the QA run does not touch the system clipboard).
- **Automated:** `--qa=M1.21`, `e2e_tests::import_export::imports_with_no_collection_go_to_the_collections_folder`, `welcome::tests::imports_get_a_fresh_folder_under_the_base`
- **Screenshots:** `01-dialog.png`, `02-imported.png`, `03-dropped.png`

### M1.22 Bulk Postman import: an Export data folder becomes a workspace

- **Preconditions:** welcome screen (no collection open)
- **Test data:** `postman-export/` (Postman "Export data": 3 collections, v2.0 and v2.1; environments "Shop local" and "Staging"; globals `tenant`)
- **Steps:** Click **Import…**; Choose folder… `postman-export`; check the preview; **Import**.
- **Expected:** A preview lists the 3 collections with their request counts and where the environments go (the project's one `environments/` folder, shared by every folder; globals copied into every environment). Import makes the target a project, writes one folder per collection under `collections/` (never overwriting: `name-2`) and opens it; the toast says what was done. Zip archives are not read: extract them first. Also `rigel import postman-export --into <dir>`.
- **Automated:** `--qa=M1.22` (`apps/rigel-desktop/src/qa/ws.rs`), `e2e_tests::workspace_view::bulk_postman_import_opens_a_workspace`, `rigel-cli` `import_paths::postman_export_into_a_workspace`
- **Screenshots:** `01-preview.png`, `02-workspace.png`

## M2 Export

Each case opens Export (⇧⌘E), clicks the format card, saves into the case's scratch folder
(the Save… dialog is manual), then imports the result back with `rigel_import::import_path`
(and, where stated, through the Import dialog).

### M2.1 Postman v2.1: export and import it back

- **Expected:** "Saved to …" note; re-import through the dialog previews and imports every request (same names). Close and Save stay inside the window after saving.
- **Automated:** `--qa=M2.1`; regression `e2e_tests::import_export::export_buttons_stay_in_view_with_warnings`
- **Screenshots:** `01-dialog.png`, `02-saved.png`, `03-reimport-preview.png`, `04-reimported.png`

### M2.2 Insomnia v4: round trip

- **Expected:** All requests back by name.
- **Automated:** `--qa=M2.2`
- **Screenshots:** `01-saved.png`

### M2.3 Bruno folder: export and import it back in the app

- **Expected:** A folder of `.bru` files with warnings for what Bruno cannot hold (setup hooks, `pm.*` scripts, custom methods, JWT auth); the dialog's buttons stay visible; re-import through the dialog brings the requests back.
- **Automated:** `--qa=M2.3`
- **Screenshots:** `01-saved.png`, `02-reimport-preview.png`

### M2.4 cURL: keep variables or resolve with an environment

- **Steps:** cURL card; save with no environment; click the `local` chip; save again.
- **Expected:** The first file keeps `{{base_url}}`; the second has the resolved host; both pass `bash -n`.
- **Automated:** `--qa=M2.4`
- **Screenshots:** `01-curl-options.png`, `02-saved-keep.png`, `03-saved-resolved.png`

### M2.5 OpenAPI JSON and YAML: round trip

- **Expected:** Both files import back as OpenAPI with one request per method + path.
- **Automated:** `--qa=M2.5`
- **Screenshots:** `01-saved-json.png`, `02-saved-yaml.png`

### M2.6 HAR: round trip

- **Expected:** Every request comes back (HAR has no request names: compared by count and methods, PURGE included).
- **Automated:** `--qa=M2.6`
- **Screenshots:** `01-saved.png`

### M2.7 Postman environments: secrets blank, round trip

- **Expected:** One file per environment; secret values are empty; each imports back as a Postman environment.
- **Automated:** `--qa=M2.7`
- **Screenshots:** `01-saved.png`

### M2.8 Export workspace and Export request…: no credentials

- **Preconditions:** a workspace of Alpha and Beta; Alpha's "Login" has Basic auth `qa-alice` / `qa-s3cr3t`
- **Steps:** Click the workspace export button in the sidebar header; Export… into a folder. Right-click "Login" → **Export request…**; pick Postman Collection v2.1; Export….
- **Expected:** A folder with one export per collection plus `workspace.postman_dump.json`, which the bulk import reads back; the request export is a one-request Postman collection. No file holds the username or the password (every export blanks credentials, keeps `{{variables}}` and warns "secrets are left blank").
- **Automated:** `--qa=M2.8` (`apps/rigel-desktop/src/qa/ws.rs`), `ws_export::tests`, `e2e_tests::workspace_view::workspace_and_request_exports`
- **Screenshots:** `01-workspace-dialog.png`, `02-request-menu.png`, `03-request-dialog.png`

## M3 Code snippets

### M3.1 Every language

- **Preconditions:** `01-public/02-echo-post-json.req.toml` open
- **Steps:** ⇧⌘C; click each language in the list.
- **Expected:** Each snippet has the resolved host and port, the method (or a body for cURL/wget, which imply POST), and no unresolved `{{base_url}}`. The snippets for cURL, Python (http.client, requests), Node (https, fetch), Ruby, Java (java.net.http) and Swift are executed against a local echo server in `crates/rigel-codegen/tests/exec.rs`; the others are checked against snapshots (`crates/rigel-codegen/tests/snapshots`; Go, PHP, Kotlin, C# and PowerShell toolchains are not installed here).
- **Automated:** `--qa=M3.1`
- **Screenshots:** `01-curl.png` … `22-powershell-restmethod.png` (22 files) (one per language)

### M3.2 Snippet follows edits, with the environment's host

- **Steps:** ⇧⌘C; close; change the URL; ⇧⌘C.
- **Expected:** The snippet shows the edited URL and the host `local` gives `{{base_url}}` (a project always has an environment picked; there is no "No environment").
- **Automated:** `--qa=M3.2`
- **Screenshots:** `01-default.png`, `02-edited.png`

## Manual checklist

- [ ] M-man.1 Import dialog **Choose file…**: the OS open dialog opens; picking `postman-v21.postman_collection.json` previews it.
- [ ] M-man.2 Import dialog **Choose folder…**: pick `bruno-shop/`; it previews 3 requests.
- [ ] M-man.3 Drag a Postman file from Finder / Explorer onto the window, onto the welcome screen and onto the Import dialog.
- [ ] M-man.4 Welcome **Import cURL from clipboard**: copy a `curl` command first.
- [ ] M-man.5 Import from a GitHub URL (needs the network): `https://github.com/<owner>/<repo>/blob/main/openapi.yaml`.
- [ ] M-man.6 Export **Save…**: the OS save dialog opens in the collection's parent folder; the file is written where chosen. Sidebar folder menu **Export folder…** opens it too.
- [ ] M-man.7 Code snippet **Copy**: paste into a terminal and run it against the api-server.
