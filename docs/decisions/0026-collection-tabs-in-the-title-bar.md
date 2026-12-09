# 0026: Collection tabs in the title bar reuse the one open path; drafts park in the session store

Date: 2026-12-04. Status: accepted; the title-bar strip is superseded by [0032](0032-left-navigation-rail.md) (the session and draft rules stand).

## Context

The window showed one collection; opening another replaced it, and the previous one was only
reachable through "Show welcome screen" and the recents. Testers work across several
collections (an API and its mock, a scratch pad). The change had to be small and safe for the
0.9 beta: no second live workspace, no new rendering of request tabs, no risk to unsaved work.

## Decision

- The collection-name breadcrumb in the title bar becomes a strip of **collection tabs** (name,
  close ×, active one highlighted) with a "+" menu (Open folder…, New collection…, Start from a
  template…, recent collections not already open). No new row; the tabs shrink to a minimum
  width, then the strip scrolls; the title-bar controls never move out.
- Only one `Workspace` is live. The strip is an ordered list of roots with their last names,
  `settings.open_collections` (+ `active_collection`), persisted like the recents and restored
  at startup (the active tab opens). Activating a tab is the ordinary open
  (`AppView::open_workspace`): the current collection's tabs and drafts go to its
  per-collection session file, the target's come back from its own, and the loading card shows
  only after 150 ms. The highlighted tab is derived: the collection being opened (or that failed
  to open), else the open one. Roots are compared in the canonical spelling
  (`rigel_model::portable::canonicalize`), so reopening an open collection never duplicates it.
- **Unsaved drafts.** The session store already keeps drafts of file-backed requests
  (`TabState.draft`, restored as the tab's pending request, marked dirty, the file on disk
  untouched). Before leaving a collection with unsaved tabs, the app now writes the session
  synchronously and reads it back; only if what is on disk equals what is in memory does it
  leave without asking. Otherwise (a write failed, or a demo run that keeps no session) the
  existing Save all / Discard / Cancel prompt appears, for opening another collection and for
  closing the active tab alike. Closing a tab never deletes its session: its drafts come back
  when the collection is opened again.
- Close × on the active tab activates the right neighbour (else the left), or shows the welcome
  screen for the last tab. A tab whose folder is gone shows the existing "Cannot open" card,
  with a warning on the tab and a **Close tab** button on the card. Scratch ("Just start") has a
  tab named Scratch and reopens through "Just start".
- Keyboard: Ctrl+Tab and ⌘⌥←/→ stay with the request tabs. The palette has "Next collection",
  "Previous collection" and "Switch to <name>" (one per open collection).

## Consequences

Switching costs one open from the cached index (milliseconds for ordinary collections), not a
copy kept in memory. Leaving a collection with unsaved edits no longer prompts when the edits
are safely in the session store; quitting still asks, as before. Startup now reopens the last
active collection instead of showing the welcome screen when collection tabs were open.
