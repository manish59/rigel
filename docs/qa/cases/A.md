# Suite A: First run and app shell

Automated cases run with `scripts/qa/run.sh <ID>` (see [`../README.md`](../README.md)).
Unless stated, preconditions are a fresh QA run (temporary settings), the case's own
`testenv/api-server`, the test collection copied, trusted and opened, environment `local`.
Screenshots: `docs/qa/screens/<ID>/`.

## A1.1 Welcome screen on first run

- **Preconditions:** First run (no collection)
- **Test data:** none
- **Steps:** Launch the app.
- **Expected:** Welcome screen; actions New collection, Just start, Start from a template, Open folder, Import Postman, Import cURL, Import OpenAPI/HAR, Clone are shown.
- **Automated:** `--qa=A1.1` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-welcome.png`

## A1.2 Just start: a scratch request sends

- **Preconditions:** First run (no collection)
- **Test data:** api-server `/health`
- **Steps:** Click **Just start**; click the URL field, type `<server>/health`; click **Send**.
- **Expected:** A scratch request tab opens; 200 with `"status": "ok"`.
- **Automated:** `--qa=A1.2` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-scratch-tab.png`, `02-scratch-sent.png`

## A1.3 New collection: create and open

- **Preconditions:** First run (no collection)
- **Test data:** name `QA Shop`, location = the case's temp folder (set in the dialog's field; the Choose… button is an OS dialog, see manual)
- **Steps:** Click **New collection…**; type the name; click **Create**.
- **Expected:** rigel.toml written; the collection opens with one blank request tab.
- **Automated:** `--qa=A1.3` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-dialog.png`, `02-created.png`

## A1.4 New collection: empty name is refused

- **Preconditions:** First run (no collection)
- **Test data:** empty name
- **Steps:** Click **New collection…**; clear the name; click **Create**; click **Cancel**.
- **Expected:** Error under the name: "Give the collection a name."; nothing created; Cancel closes the dialog.
- **Automated:** `--qa=A1.4` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-empty-name.png`

## A1.5 Templates picker: every template creates and opens

- **Preconditions:** First run (no collection)
- **Test data:** the 12 starter templates
- **Steps:** For each template: click **Start from a template…**, click the template card, name it, click **Create**, then close the collection tab.
- **Expected:** Each card selects its template; each created collection has its requests.
- **Automated:** `--qa=A1.5` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-picker.png`, `02-first-template.png`

## A1.6 Open recent from the welcome screen

- **Preconditions:** A collection was opened and closed
- **Test data:** `testenv/api-server/collection`
- **Steps:** Close the collection tab (×) to get the welcome screen; scroll down to **Recent workspaces**; click the first entry.
- **Expected:** The collection is listed and reopens.
- **Automated:** `--qa=A1.6` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-recent.png`, `02-reopened.png`

## A2.1 Open folder: one collection

- **Preconditions:** First run (no collection)
- **Test data:** `testenv/api-server/collection`
- **Steps:** Open the folder (setup: the OS folder dialog is manual).
- **Expected:** Sidebar shows the 4 folders; environment `local` can be picked.
- **Automated:** `--qa=A2.1` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-opened.png`

## A2.2 Open folder: several collections show a chooser

- **Preconditions:** First run (no collection)
- **Test data:** a folder holding 3 collections
- **Steps:** Open the parent folder; click the second collection in the chooser.
- **Expected:** Chooser lists 3 collections; the picked one opens.
- **Automated:** `--qa=A2.2` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-chooser.png`, `02-picked.png`

## A2.5 Workspace view: open all as workspace, switch from a request

- **Preconditions:** First run (no collection)
- **Test data:** a folder holding 3 copies of the test collection
- **Steps:** Open the parent folder; click **Open all 3 as workspace**; collapse the first collection, expand the second, click one of its requests (opening its folder first).
- **Expected:** One sidebar with the 3 collections as nodes and the Workspace | Collection toggle; the request opens in the second collection without a prompt, the view stays Workspace, both collections have a title-bar tab, the environment picker lists the second collection's environments.
- **Automated:** `--qa=A2.5` (`apps/rigel-desktop/src/qa/ws.rs`)
- **Screenshots:** `01-workspace.png`, `02-collapsed.png`, `03-expanded.png`, `04-switched.png`

## A2.6 Workspace view: large-workspace banner and the view toggle

- **Preconditions:** First run (no collection)
- **Test data:** a folder holding 16 one-request collections
- **Steps:** Open it as a workspace; click **Keep workspace view**; click **Collection** in the toggle; click **Workspace**.
- **Expected:** The banner "This workspace is large. Switch to Collection view for a focused sidebar?" with Switch, Keep workspace view and Don't ask again; Keep hides it and keeps the view; the toggle switches views and the banner is not shown again.
- **Automated:** `--qa=A2.6` (`apps/rigel-desktop/src/qa/ws.rs`)
- **Screenshots:** `01-banner.png`, `02-collection-view.png`, `03-toggle.png`

## A2.3 Open folder: empty folder says so

- **Preconditions:** First run (no collection)
- **Test data:** an empty folder
- **Steps:** Open it; click **Create a collection here**.
- **Expected:** "No collection in this folder" with a create button; it creates one.
- **Automated:** `--qa=A2.3` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-no-collection.png`

## A2.4 Open folder: missing folder shows an error

- **Preconditions:** First run (no collection)
- **Test data:** a path that does not exist
- **Steps:** Open it; click **Dismiss**.
- **Expected:** An error card naming the path; Dismiss returns to welcome.
- **Automated:** `--qa=A2.4` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-missing.png`

## A3.1 Collection tabs: open three, switch, drafts survive, close

- **Preconditions:** First run (no collection)
- **Test data:** 3 collections (temp)
- **Steps:** Open all three; click each collection tab; edit a URL in one, switch away and back; click × on the middle tab.
- **Expected:** Tabs switch the sidebar; the unsaved draft survives switching; closing leaves two.
- **Automated:** `--qa=A3.1` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-three-tabs.png`, `02-switched.png`, `03-draft-kept.png`, `04-closed-one.png`

## A3.2 Collection tabs: the + menu

- **Preconditions:** 3 collections open
- **Test data:** -
- **Steps:** Click **+** in the title bar; press Escape.
- **Expected:** Menu with Open folder, New collection, recent collections; Escape closes it.
- **Automated:** `--qa=A3.2` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-plus-menu.png`

## A3.3 Collection tabs: restart restores them

- **Preconditions:** 3 collections open, request open in the 2nd
- **Test data:** -
- **Steps:** Quit (the case relaunches the app with the same settings).
- **Expected:** Three tabs come back, the 2nd active, its request tab reopened.
- **Automated:** `--qa=A3.3` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-before-quit.png`, `51-restored.png`

## A3.4 Collection tabs: next/previous by keyboard, palette and tooltip

- **Preconditions:** 3 collections open (`orders`, `payments`, `users`), `users` active
- **Test data:** -
- **Steps:** Press ⌃⌘] twice, ⌃⌘[ twice (Ctrl+Alt+] / Ctrl+Alt+[ on Windows and Linux); click the sidebar filter and press ⌃⌘]; ⌘K, type `collection`; hover a collection tab.
- **Expected:** ⌃⌘] goes to the next tab and wraps (users → orders → payments), ⌃⌘[ goes back (→ orders → users); the shortcut also works from a text field; the palette shows the keys next to "Next collection" / "Previous collection"; the tab tooltip names both shortcuts.
- **Automated:** `--qa=A3.4` (`apps/rigel-desktop/src/qa/a.rs`), `coll_tabs::tests::shortcuts_step_through_collections`
- **Screenshots:** `01-switched-by-keys.png`, `02-palette-keys.png`, `03-tab-tooltip.png`

## A4.1 Title bar: environment picker, theme, layout, palette (wide)

- **Preconditions:** Collection open, env `local`
- **Test data:** -
- **Steps:** Click the environment button, pick **No environment**, pick `local`; click the theme button; click the layout button twice; click search.
- **Expected:** Picker opens; selection applies; theme changes; split flips; palette opens.
- **Automated:** `--qa=A4.1` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-title-bar.png`, `02-env-picker.png`, `03-theme-cycled.png`, `04-layout-toggled.png`, `05-search.png`

## A4.2 Title bar at a narrow width

- **Preconditions:** Collection open, env `local`
- **Test data:** window 800x600
- **Steps:** Resize; click the environment button.
- **Expected:** Every title-bar control stays inside the window and works.
- **Automated:** `--qa=A4.2` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-narrow.png`, `02-narrow-env-picker.png`

## A5.1 Command palette: filter and run a command

- **Preconditions:** Collection open, env `local`
- **Test data:** -
- **Steps:** Press ⌘K; type `theme`; press Enter; press ⌘K, Escape.
- **Expected:** Palette filters; Enter runs the command; Escape closes.
- **Automated:** `--qa=A5.1` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-filtered.png`

## A5.2 Shortcuts: send, save, new tab, close tab, next/prev tab

- **Preconditions:** Collection open, env `local`
- **Test data:** -
- **Steps:** ⌘↵ (send), ⌘N (new request), ⌃Tab / ⌃⇧Tab (next/prev tab), ⌘S (save), ⌘W (close tab).
- **Expected:** Each shortcut does its action.
- **Automated:** `--qa=A5.2` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-new-request-picker.png`, `02-after-shortcuts.png`

## A6.1 Theme light/dark and zoom, persisted

- **Preconditions:** Collection open, env `local`
- **Test data:** -
- **Steps:** Theme button to dark and back; ⌘= ⌘= ⌘- ⌘0 (editor zoom); ⌘⇧= / ⌘⇧- (UI zoom).
- **Expected:** Theme and zoom change and are written to settings.toml.
- **Automated:** `--qa=A6.1` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-dark.png`, `02-light.png`, `03-editor-zoomed.png`, `04-ui-larger.png`

## A7.1 About window

- **Preconditions:** Collection open, env `local`
- **Test data:** -
- **Steps:** Menu **Rigel ▸ About Rigel** (OS menu bar: dispatched as its action); click Close.
- **Expected:** Version and GitHub links; Close dismisses.
- **Automated:** `--qa=A7.1` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-about.png`

## A7.2 App settings: every section

- **Preconditions:** Collection open, env `local`
- **Test data:** -
- **Steps:** Press ⌘,; click each section in the left navigation.
- **Expected:** Every section renders (General, Editor, Network/Proxy, Certificates, Updates, …).
- **Automated:** `--qa=A7.2` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-section-appearance.png`, `02-section-network.png`, `03-section-security.png`, `04-section-requests.png`, `05-section-scripting.png`, `06-section-updates.png`

## A8.1 Report a problem: scrubbed preview

- **Preconditions:** Collection open, env `local`
- **Test data:** -
- **Steps:** Menu **Help ▸ Report a problem** (OS menu: dispatched); review the preview; click Cancel.
- **Expected:** The preview is scrubbed (no secrets, no home path); Cancel closes. No browser opens (dry run).
- **Automated:** `--qa=A8.1` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `01-report.png`

## A8.2 Crash banner on the next launch

- **Preconditions:** A crash report seeded in the data dir
- **Test data:** -
- **Steps:** Launch; click **Dismiss** on the banner.
- **Expected:** Crash banner on the next launch; dismiss removes it.
- **Automated:** `--qa=A8.2` (`apps/rigel-desktop/src/qa/a.rs`)
- **Screenshots:** `51-crash-banner.png`

## Manual checklist

Steps a script cannot or must not do (OS dialogs, the system browser, your clipboard,
the network). Run them by hand before a release.

| ID | What | Steps | Expected |
|---|---|---|---|
| A-M1 | Open folder… uses the OS folder dialog | Welcome ▸ Open folder… ▸ pick `testenv/api-server/collection` ▸ Open. | The collection opens (as A2.1). |
| A-M2 | New collection ▸ Choose… location | Welcome ▸ New collection… ▸ Choose… ▸ pick a folder. | The location field shows the folder. |
| A-M3 | OS menu bar items | Rigel ▸ About Rigel; Help ▸ Report a problem; Rigel ▸ Settings… | Each opens its window (A7.1, A8.1, A7.2). |
| A-M4 | Report a problem opens the browser | Without RIGEL_REPORT_DRY_RUN: Help ▸ Report a problem ▸ Open issue. | The browser opens a prefilled GitHub issue; nothing secret in it. |
| A-M5 | Import cURL from the clipboard | Copy `curl http://127.0.0.1:18080/health`; Welcome ▸ Import cURL. | A collection with that request (the QA run never touches your clipboard). |
| A-M6 | Clone from GitHub | Welcome ▸ paste a public repo URL ▸ Clone. | Network: manual only. |
| A-M7 | Updates | Settings ▸ Updates ▸ Check now. | Network: manual only. |
