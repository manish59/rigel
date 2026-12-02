---
name: ui-audit
description: Audit the Rigel desktop UI screen by screen - launch the demo app, take window-only screenshots of every screen and state, check each against the checklist, and write findings with severity and a fix hint. Use when asked to audit, review or polish the desktop UI, or after a desktop lane merges.
---

# UI audit (Rigel desktop)

Goal: a findings report per screen that a builder can fix without guessing. The audit itself
does not change product code.

## 1. Build and launch

- `cargo build --release -p rigel-desktop`
- Launch your own instance: `target/release/rigel-desktop --demo &` and record its PID.
- Screens that need a tool window: `RIGEL_OPEN_TOOL=<runner|history|console|import|export|codegen>`
  (add `RIGEL_SEND=1` to send the first request first). Launch one instance per state.
- Quit only your own process by PID. Never `pkill -f` a pattern: other agents may run the app.

## 2. Capture (window only, never the full screen)

Find the window id with a CoreGraphics listing filtered by your PID (Swift:
`CGWindowListCopyWindowInfo(.optionOnScreenOnly, kCGNullWindowID)`, keys
`kCGWindowOwnerPID`, `kCGWindowNumber`), then `screencapture -x -o -l <id> <file>.png`.
Capture each screen at three window sizes (resize via the demo's default size, a narrow
1100x700 and a wide 2000x1200 if the app supports a size env var; otherwise note it) and in
light and dark theme.

## 3. Screens and states to cover

Main window (empty, request open, response shown, error response), tab bar with 1, 5 and 15
tabs, sidebar (nested folders 3 deep, long names, filter active, rename in progress),
request tabs: Params, Authorization (each auth type), Headers, Body (each mode), Scripts,
Settings, Docs; response: Pretty, Raw, Headers, Cookies, Tests, timeline; environment
popover and editor; command palette; every tool window (Runner, History, Console, Import,
Export, Codegen, Inbox if present); context menus; confirm dialogs; welcome screen.

## 4. Checklist (each item: pass / finding)

1. Layout: nothing overflows its container or the window; inputs do not stretch to the
   full window width when a fixed or max width is expected; key/value rows align in columns;
   row actions (delete, toggle) stay visible.
2. Truncation: long text ellipsizes with a tooltip; labels never wrap mid-word.
3. Alignment and spacing: consistent paddings (4/8 grid), baselines aligned, icons centered.
4. Hierarchy: nesting depth visible in trees; selected/active states obvious; one primary
   action per area.
5. Overflow handling: tab bar scrolls or shows an overflow menu; long lists scroll with a
   visible scrollbar.
6. Empty, loading and error states exist and say what to do next.
7. Discoverability: common values offered as suggestions (header names and values, content
   types, auth types); shortcuts shown in menus/tooltips.
8. Keyboard: focus visible, Tab order sensible, Escape closes overlays.
9. Theme: contrast (WCAG AA for text), both light and dark consistent.
10. Text: consistent capitalization, no placeholder or debug strings.

## 5. Report

Write `docs/ui-audit/<date>.md`: one section per screen with the screenshot path, then a table
`| # | Severity (blocker/major/minor/polish) | Finding | Where (file:line if found) | Fix hint |`.
End with a prioritized fix list grouped by file so builder lanes can split it without
conflicts. Add each new gap to `docs/features.toml` only through the lead.
