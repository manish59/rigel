# 0032: A left navigation rail replaces the collection tabs in the title bar

Date: 2026-12-09. Status: accepted (owner, 2026-12-09). Supersedes the title-bar strip of
[0026](0026-collection-tabs-in-the-title-bar.md); its session and draft rules stand. Builds on
the project tree of [0029](0029-workspace-view-bulk-import-and-secret-free-exports.md) and the
project layout of [0030](0030-projects-environments-only-and-secret-policy.md).

## Context

0026 put the open collections as browser-style tabs in the title bar. With projects (0030) a
user works in one project with several collections, and the sidebar already shows every
collection of the project in one tree (0029). The tabs repeated that tree in a second,
horizontal place, competed with the request tabs above the editor, and left no room in the
title bar. The owner (2026-12-09): "instead of adding tabs on top of the taskbar can we show
everything in the navigation bar like Postman; horizontal on top is not good."

Everything else a tester reaches often (environments, connections, history, runs, load tests,
mocks, the other tools) was only in the View menu, the palette or a shortcut.

## Decision

- **Rail.** A vertical icon rail at the far left (48 px, `apps/rigel-desktop/src/rail.rs`),
  top to bottom: **Collections, Environments, Connections, History** (sidebar sections), a
  divider, **Runs, Load tests, Mocks** (their existing tool windows), **More** (a menu of the
  other tools: Database, Kafka, Messaging, Realtime, gRPC, Proxy & interceptor, Capture inbox,
  Network checks, Network log, Safety, API design, Console, Compare), and at the bottom
  **Settings** (Rigel settings). Each item has an icon, a tooltip with its shortcut, the
  active one is highlighted (accent tint and a bar on the left edge), and each is a Tab stop
  (Enter or Space activates it). The rail shows whenever a project is open.
- **Sections.** The rail switches what the left sidebar shows. Clicking the active section
  again collapses the sidebar; ⌘B (Toggle Sidebar) still toggles it. Shortcuts: ⌃⌘1–4 on
  macOS, Ctrl+Alt+1–4 elsewhere (View menu: Collections, Environments, Connections,
  History); a shortcut only shows a section, it never collapses. The tools keep their own
  shortcuts and the rail calls the same `toggle_tool`.
  - *Collections*: the project tree of 0029. Each collection is a top-level node with a gear
    (its Collection settings) and a "…" menu; its folders and requests are below.
  - *Environments*: the project's environments with their colour; a click selects one for
    every collection of the project (the title-bar picker stays); "Edit environments…"
    opens the editor.
  - *Connections*: the project's saved connections in groups by kind (ADR 0038), listed off
    the UI thread, never credentials, each with a status dot and icon buttons to test and
    edit. (Earlier this item opened a window, ADR 0036; superseded by 0038.)
  - *History*: requests sent this session, newest first, virtualized; a click reopens one in
    a new tab; a button opens the full History drawer.
- **One live collection, switched transparently.** The single live `Workspace` stays (0026).
  The tree shows the other collections from their own cached index, loaded in the background
  (0029). Opening a request, the gear or a menu action of another collection opens that
  collection through the ordinary open path (drafts parked in the session store, else the
  Save all / Discard prompt), then does the action. The tree stays as it was: there is no
  visible "switch".
- **Title bar.** Logo, the **project name** (a switcher whose menu lists the open collections
  to switch or close, Open folder…, New collection…, Start from a template…, recent folders
  and Close), the environment picker, theme and layout toggles, the palette, the Rigel
  settings gear and, where the app draws them, the window buttons. No collection tabs.
- **Request tabs** stay horizontal above the editor.
- `settings.open_collections` stays: startup reopens the last active collection; ⌃⌘] / ⌃⌘[
  and the palette's "Switch to" still step through it.

## Consequences

The title bar is calm and never overflows; the request tabs are the only horizontal tabs.
Every main area is one click from the rail. The sidebar loses 48 px to the rail (the sidebar
splitter accounts for it). The section shown is not persisted; the app opens on Collections.
The rail is hidden on the welcome screen, where no section has content.
