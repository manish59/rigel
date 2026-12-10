# 0036: Connections live in one window

Date: 2026-12-09. Status: superseded by [0038](0038-connections-in-the-sidebar-project-scope.md) (owner decision, 2026-12-10). Builds on
[0027](0027-connections-default-values-and-environment-overrides.md) (one editor, Default
plus per-environment values, and the grid) and [0032](0032-left-navigation-rail.md) (rail).

## Context

Connections were shown in three places: the Connections window (a grid of databases,
messaging, storage and observability), the project settings' Integrations tab (storage,
logs/traces and the browser file, in one mixed list with a run-on intro), and the rail's
Connections sidebar section (a second list that pointed back at the window). The window's
empty state said to save connections "in the Database window or a protocol tab", with no
way to add one there. Testers did not know which place to use, or what "observability" or
"integration" meant.

## Decision

- **One place.** The Connections window is where every connection is seen, added, edited
  and tested: databases, messaging, storage, logs & traces, and the browser settings.
- **Grouped by purpose.** Rows sit under a titled group with one plain line saying what a
  test uses it for, products last: *Databases* ("Check what your app saved: query its
  database after a request."), *Messaging*, *Storage* ("Check the files your app
  uploads."), *Logs & traces* ("Check what your app logged or traced during a test."),
  *Browser* ("Drive a browser as a step in a test."). Storage, Logs & traces and Browser
  show a copyable script example naming their own connection.
- **New connection** in the window's header shows the kinds as cards (purpose + Add). Each
  opens its existing form: databases the Database window's New connection form; messaging,
  storage and logs & traces the shared connection editor (0027); browser its settings file.
  Raw-file editing stays as the secondary path for storage and logs & traces (it is the only
  way to add Elasticsearch, OpenSearch or Tempo). An empty window shows the same cards.
- **Checks before writing.** The form keeps its checks (name, address, password in a URL,
  name unique in its folder; typed secrets go to the keychain). A raw file is refused before
  it is written when its name is invalid or already used in its group, when it would not
  load, or when it holds a literal secret instead of a `*_var` reference.
- **Removed:** the project settings' Integrations tab and the rail's Connections sidebar
  list. The rail's Connections item (and ⌃⌘3 / Ctrl+Alt+3) opens the window; a second click
  closes it.
- The window lists again after a save in its forms or file editor, or a database saved
  anywhere (`ConnectionsChanged`); it also re-reads every time it opens.

## Consequences

- `panels/coll_settings/integrations.rs` keeps only the file functions and the run service
  (`service()`); the UI is in `panels/conn_window/` (`edit.rs`, `groups.rs`).
- QA I1.10 opens the storage editor from the window; B4.1 no longer lists Integrations.
