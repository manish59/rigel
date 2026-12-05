# 0029: Workspace view, bulk Postman import, and exports without credentials

Date: 2026-12-05. Status: accepted. Builds on [0025](0025-open-folder-never-walks-unbounded.md)
(the open-folder chooser) and [0026](0026-collection-tabs-in-the-title-bar.md) (one open
path, drafts parked).

## Context

People who move from Postman export their whole account ("Export data") and expect every
collection to show in one place. Rigel opened one collection per window, with title-bar tabs
for others. They also export collections to share them, and the existing exporters wrote
literal credentials (Basic passwords, OAuth client secrets, secret variable values).

## Decision

**Workspace = a folder of collection folders.** It is not a new on-disk format; it is only a
remembered folder (`settings.workspaces`, at most 32, each with its view, its large-prompt
answer, hidden members and the last active collection).

- **Two sidebar views**, toggled in the sidebar header and remembered per workspace folder:
  *Workspace* (the default for a workspace: every collection is a top-level node with its
  request count) and *Collection* (today's sidebar).
- **One live collection.** Only the open collection is a `Workspace`; the others show from
  their own `TreeIndex`, read in the background (`spawn_blocking`, at most 4 at once, from the
  index cache). Clicking a request of another collection goes through the existing switch
  (`open_workspace` → drafts parked, else the Save all / Discard prompt), so unsaved edits are
  never lost, title-bar tabs and the environment picker follow.
- **When a folder is a workspace.** When the user opens it as one: picking a collection in
  the open-folder chooser, the chooser's new "Open all N as workspace" button, or a bulk
  import. A collection inside a remembered workspace folder opens in it. Opening one
  collection on its own is unchanged (no toggle, no banner).
- **Large workspaces** (more than 15 collections or 3,000 requests) show a one-time,
  non-blocking banner: Switch / Keep workspace view / Don't ask again. Switch and Keep are
  remembered per workspace; Don't ask again for every workspace.
- **The filter** searches every collection with the same ranking as the collection view
  (`TreeIndex::filter`, substring first); above 5,000 nodes it runs off the UI thread.
- **Per-collection menu**: Open, New request, New folder, Run, Settings, Rename (the name in
  `rigel.toml`), Reveal, Export, Remove from view (nothing is deleted).

**Bulk Postman import** (`rigel_import::postman_bulk`, desktop and `rigel import <dump> --into
<dir>`): an "Export data" folder (`archive.json`, `collection/`, `environment/`), a dump JSON
(`{"collections": [...]}`), or several files. Each collection gets its own folder (never
overwriting: `name-2`). An environment goes to the collections that reference its variables;
one used by none, or by all, is copied to every collection; globals are merged into each
collection's variables. A preview lists all this before anything is written. Zip archives are
not read (no zip crate in the workspace): extract first.

**Exports never carry credentials** (`rigel_import::export::sanitize`). Every export (the
Export dialog, workspace, request) is made from a copy with auth credentials, credential
headers (`Authorization`, `Cookie`, API-key headers), credential query parameters, and
secret or credential-named variables blanked. Values that are only references (`{{var}}`,
`keychain://…`) are kept. One warning lists what was blanked.

- **Workspace export**: one export per collection in the chosen format plus
  `workspace.postman_dump.json`, a Postman data dump the bulk import reads back.
- **Request export**: `.req.toml`, a one-request Postman v2.1 collection, cURL, OpenAPI.

## Consequences

- Single-collection users see no change. The chooser still lets you pick one collection.
- Switching collections in the workspace view costs one collection open (as a title-bar tab
  switch does). The sidebar stays one virtualized list.
- Sanitizing removes secrets that some users wanted in a personal backup; a backup is the
  collection folder itself (git), not an export.
- No multi-select export: the sidebar has no multi-select.
