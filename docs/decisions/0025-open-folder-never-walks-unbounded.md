# 0025: Opening a folder never walks an unbounded tree; it always answers in place

Date: 2026-12-04. Status: accepted.

## Context

Beta users reported that opening "a folder of collections" made Rigel look stuck, and that
opening a collection showed no loading feedback. Measured on the release build: opening a
folder that is not a collection failed in well under a millisecond (the index looks for
`rigel.toml` first), but the only feedback was one accent-coloured line on the welcome screen.
With a collection already open that line was not rendered at all, so nothing visible happened;
on a short window the welcome column overflowed under the title bar and the line was easy to
miss. A cold open of a large collection (80k requests) takes about 3 s with no indication.

## Decision

- A folder without `rigel.toml` is searched for collections with a **bounded** breadth-first
  search (`rigel_workspace::find_collections`): at most 4 levels and 4,000 directories, hidden,
  dependency and build directories skipped (`node_modules`, `target`, `vendor`, `dist`,
  `build`, ...), symlinks not followed, the inside of a found collection not searched,
  cancellable. Found collections show in a chooser; none found shows "No Rigel collection in
  <folder>" with *Create one here* and *Choose another folder*.
- Every open path (folder picker, recents, drag and drop, clone, imports, new collection,
  command-line path) shows an "Opening <name>…" card with Cancel once the open has taken
  longer than 150 ms (no flicker on the usual instant open), and shows errors in the same card,
  whatever is open behind it. Cancel and Esc keep the current collection.
- A background re-scan that takes longer than 400 ms shows "Refreshing" in the status bar.

## Consequences

A collection nested deeper than 4 levels below the chosen folder is not offered; the chooser
says the search was limited, and the user can open a folder closer to it. The clone flow
still uses `rigel_vcs::discover` (it also finds Postman and OpenAPI files in a fresh shallow
clone).
