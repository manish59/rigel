# Suite B: Collections, sidebar, tabs, saving

Automated cases run with `scripts/qa/run.sh <ID>` (see [`../README.md`](../README.md)).
Unless stated, preconditions are a fresh QA run (temporary settings), the case's own
`testenv/api-server`, the test collection copied, trusted and opened, environment `local`.
Screenshots: `docs/qa/screens/<ID>/`.

## B1.1 Sidebar: new request of every kind

- **Preconditions:** Collection open, env `local`
- **Test data:** -
- **Steps:** Click **New request** (sidebar header), pick each of the 15 kinds in the type picker.
- **Expected:** Each kind creates a saved item and opens its tab.
- **Automated:** `--qa=B1.1` (`apps/rigel-desktop/src/qa/b.rs`)
- **Screenshots:** `01-type-picker.png`, `02-kind-get.png`, `03-kind-post.png`, `04-kind-ws.png`, `05-kind-db.png`

## B1.2 Sidebar: new folder, nested three deep

- **Preconditions:** Collection open, env `local`
- **Test data:** -
- **Steps:** Click **New folder**, name it; right-click it ▸ New folder, twice more (3 deep); right-click the deepest ▸ New request.
- **Expected:** Folders nest 3 deep (renaming moves each directory to its name's slug, BUG-010); the new folder's name field is scrolled into view.
- **Automated:** `--qa=B1.2` (`apps/rigel-desktop/src/qa/b.rs`)
- **Screenshots:** `01-folder-menu.png`, `02-nested.png`

## B1.3 Sidebar: rename a request and a folder

- **Preconditions:** Collection open, env `local`
- **Test data:** -
- **Steps:** Right-click `01 Health` ▸ Rename, type `Health check`, Enter; same for folder `04-errors`; rename to an empty name; Rename then Escape.
- **Expected:** Name in the TOML and the file or directory moved to the name's slug (`health-check.req.toml`, `error-cases/`, BUG-010); empty name refused; Escape cancels.
- **Automated:** `--qa=B1.3` (`apps/rigel-desktop/src/qa/b.rs`)
- **Screenshots:** `01-row-menu.png`, `02-renaming.png`, `03-renamed.png`

## B1.4 Sidebar: duplicate and delete

- **Preconditions:** Collection open, env `local`
- **Test data:** -
- **Steps:** Right-click `09 Any status code` ▸ Duplicate; ▸ Delete ▸ Cancel; ▸ Delete ▸ Delete; delete a folder.
- **Expected:** A copy appears; Delete asks first; Cancel keeps; confirm deletes.
- **Automated:** `--qa=B1.4` (`apps/rigel-desktop/src/qa/b.rs`)
- **Screenshots:** `01-duplicated.png`, `02-confirm-delete.png`, `03-deleted.png`

## B1.5 Sidebar: drag to reorder and into a folder

- **Preconditions:** Collection open, env `local`
- **Test data:** -
- **Steps:** Drag a request onto another position; drag one into another folder.
- **Expected:** Order and folder change on disk.
- **Automated:** `--qa=B1.5` (`apps/rigel-desktop/src/qa/b.rs`)
- **Screenshots:** `01-reordered.png`

## B1.6 Sidebar: filter

- **Preconditions:** Collection open, env `local`
- **Test data:** -
- **Steps:** Type `oauth` in the filter; type `zzzz-nothing`; clear.
- **Expected:** Only matching rows; requests whose name or URL contains `oauth` first (tree order), then letter-by-letter matches such as "Digest (MD5, qop=auth)"; a no-match message; clearing restores.
- **Automated:** `--qa=B1.6` (`apps/rigel-desktop/src/qa/b.rs`)
- **Screenshots:** `01-filtered.png`, `02-no-match.png`

## B1.7 Workspace view: the filter searches every collection

- **Preconditions:** First run; a workspace of Alpha and Beta (both have "Ping", Beta has "List orders"), opened with **Open all as workspace**
- **Test data:** -
- **Steps:** Type `orders` in the filter; type `ping`; clear.
- **Expected:** `orders` shows only Beta with "List orders" (Beta is not the open collection); `ping` shows both collections; clearing restores the tree.
- **Automated:** `--qa=B1.7` (`apps/rigel-desktop/src/qa/ws.rs`)
- **Screenshots:** `01-filtered.png`

## B2.1 Tabs: open, pin, reorder, close others

- **Preconditions:** Collection open, env `local`
- **Test data:** 4 requests
- **Steps:** Open 4; right-click tab 3 ▸ Pin tab; drag tab 4 onto tab 2; right-click ▸ Close other tabs.
- **Expected:** Pinned tab moves first; drag reorders; close others keeps pinned + this.
- **Automated:** `--qa=B2.1` (`apps/rigel-desktop/src/qa/b.rs`)
- **Screenshots:** `01-four-tabs.png`, `02-tab-menu.png`, `03-pinned-reordered.png`, `04-closed-others.png`

## B2.2 Tabs: unsaved marker, save, save as

- **Preconditions:** Collection open, env `local`
- **Test data:** `11 Request headers`
- **Steps:** Edit the URL; ⌘S; ⌘⇧S, type `copies/Headers copy`, Save; ⌘⇧S `../evil`, Save.
- **Expected:** Dot marks unsaved; Save writes the file; Save as creates the copy and the tab follows it; a path outside the collection is refused.
- **Automated:** `--qa=B2.2` (`apps/rigel-desktop/src/qa/b.rs`)
- **Screenshots:** `01-unsaved-marker.png`, `02-save-as.png`, `03-saved-as.png`

## B2.3 Tabs: closing an unsaved tab asks first

- **Preconditions:** Collection open, env `local`
- **Test data:** -
- **Steps:** Edit a request; click its tab ×; Cancel.
- **Expected:** "Discard changes?" asks; Cancel keeps the tab.
- **Automated:** `--qa=B2.3` (`apps/rigel-desktop/src/qa/b.rs`)
- **Screenshots:** `01-confirm-close.png`

## B3.1 Session restore after quit: tabs, edits, project

- **Preconditions:** Project open, env `local`
- **Test data:** requests open, one edited
- **Steps:** Quit and relaunch (same settings).
- **Expected:** Tabs, the edit (saved by autosave after 2 s, or kept as a draft) and the project are restored.
- **Automated:** `--qa=B3.1` (`apps/rigel-desktop/src/qa/b.rs`)
- **Screenshots:** `01-before-quit.png`, `51-restored.png`

## B4.1 Top-level folder settings: every tab

- **Preconditions:** Project open, env `local`
- **Test data:** -
- **Steps:** Click the gear on the top-level folder node (the header gear is **Project settings**, a name dialog); click each tab (Overview, Auth, Scripts, Setup / teardown, Fixtures, Network).
- **Expected:** Every tab renders.
- **Automated:** `--qa=B4.1` (`apps/rigel-desktop/src/qa/b.rs`)
- **Screenshots:** `01-tab-overview.png`, `02-tab-auth.png`, `03-tab-variables.png`, `04-tab-scripts.png`, `05-tab-setupteardown.png`, `06-tab-fixtures.png`, `07-tab-network.png`

## B4.2 Folder settings

- **Preconditions:** Collection open, env `local`
- **Test data:** -
- **Steps:** Right-click folder `03-auth` ▸ Settings…; click its second tab.
- **Expected:** Folder settings open for that folder.
- **Automated:** `--qa=B4.2` (`apps/rigel-desktop/src/qa/b.rs`)
- **Screenshots:** `01-folder-auth.png`

## B5.1 Request docs (Markdown)

- **Preconditions:** Collection open, env `local`
- **Test data:** `02 Echo POST JSON`
- **Steps:** Docs tab; click **Edit**; click the editor; go to the end; type Markdown; ⌘S.
- **Expected:** Docs open in Preview; Edit shows the text; typed docs are saved in the request file.
- **Automated:** `--qa=B5.1` (`apps/rigel-desktop/src/qa/b.rs`)
- **Screenshots:** `01-docs-empty.png`, `02-docs.png`

## Manual checklist

Steps a script cannot or must not do (OS dialogs, the system browser, your clipboard,
the network). Run them by hand before a release.

| ID | What | Steps | Expected |
|---|---|---|---|
| B-M1 | Reveal in file manager | Right-click a request ▸ Reveal in file manager. | Finder/Explorer opens at the file. |
| B-M2 | Export folder | Right-click a folder ▸ Export folder… | OS save dialog; file written. |
