# Task: Rigel desktop app foundation (gpui)

This is the real app, not a spike. Later agents add panels in parallel,
one module each, on top of what you build here, so **structure matters as
much as features**.

Product rules:
- Rigel has Postman's capabilities with **its own design**, and is **better
  than Postman**. It must not look like a Postman clone.
- It must feel fast and lean: startup < 300 ms, 200 tabs < 250 MB, idle CPU
  ≈ 0, no dropped frames.
- Work keyboard-first.

## Reference
- `apps/spike-gpui/` is the prototype that won the framework benchmark
  (`docs/spikes/gpui.md`). Reuse its ideas and code freely, including the
  bench harness and the custom passive scrollbar it needed. Note its
  gpui-component scrollbar bug.
- `ARCHITECTURE.md` covers budgets, startup rules and the gpui decision.
- `crates/rigel-workspace` provides the index, session and response cache.
- `crates/rigel-app-core` holds the editor engine and view-model. Two agents
  are building it right now. Its `state` module (tabs, commands, zoom,
  settings) may land while you work. Build your own thin view-model where you
  need one, and keep it in one module (`src/model.rs`) so it can be swapped
  for `rigel-app-core::state` later.

## You own
- `apps/rigel-desktop/`. This is a **workspace member**: add
  `"apps/rigel-desktop"` to the root `members`, and add only lines to the root
  `Cargo.toml`.
- `docs/desktop.md`, a developer guide for adding a panel.

## Hard requirements
1. **Stable Rust.** The spike needed nightly because of the published
   `gpui-kit`/`gpui-component` snapshot. Find a combination that builds on the
   repo's stable toolchain (1.93): for example, `gpui` from crates.io or from
   Zed's git at a tagged stable release (Zed builds on stable), plus a
   `gpui-component` git revision that targets that gpui. Pin exact revisions.
   No `rust-toolchain.toml` nightly. If it truly cannot be done, stop and
   report exactly why, with the evidence.
2. **Workspace gates pass with the app included:** fmt, clippy
   `-D warnings` and tests.
3. **Startup follows the ARCHITECTURE startup rules:**
   - The window paints first.
   - The sidebar comes from `rigel-workspace`'s index, which is revalidated in
     the background.
   - The session is restored, and only the active tab is parsed.
   - Collections open from a folder via File → Open, or from a path argument.
   - With no path, show a welcome screen with: open folder, clone from GitHub
     (calls `rigel-vcs`), import Postman/cURL, and recent workspaces.

## Shell to build
- **Window:** a custom title bar on macOS (traffic lights inset); native
  decorations on Windows and Linux.
- **Layout:** a resizable sidebar, a tab strip, the main request/response
  split (resizable, horizontal or vertical, toggleable), and a status bar
  (environment, git branch, request count, zoom level).
- **Sidebar:**
  - A collection tree with method badges.
  - Filter as you type.
  - Context menu: new request/folder, rename, duplicate, delete with confirm,
    reveal in Finder/Explorer.
  - Drag to reorder.
  - All edits are written through `rigel_model::fs`.
- **Tabs:** open, focus, close, middle-click close, pin, reorder, dirty dot,
  overflow scroll, and Cmd/Ctrl+1…9. A tab is data; only the active tab
  renders.
- **Request bar:**
  - A method picker, including custom methods.
  - A URL input with `{{var}}` highlighting. Unresolved variables are flagged.
  - Send (Cmd/Ctrl+Enter) and Cancel while in flight.
  - Save (Cmd/Ctrl+S).
  - Sending uses `rigel-engine`'s runner path for a single request, so auth,
    scripts and cookies all work. It runs off the UI thread.
- **Request section:** a tab row (Params / Authorization / Headers / Body /
  Scripts / Settings / Docs) with **placeholder views** for each. Later agents
  fill them in. Each tab is one module under `src/panels/request/` with a
  documented trait or struct pattern. Implement **Params** fully, as the
  reference panel: a key-value table with enable toggles and two-way URL sync.
- **Response section:**
  - A status pill, time, size, and a "lines" count.
  - A view switcher (Pretty / Raw / Headers / Cookies / Tests), with
    placeholder modules where needed.
  - Pretty is the virtualized, highlighted viewer from the spike, adding:
    text selection, horizontal scroll, and no 400-byte clip. Long lines
    are virtualized horizontally.
  - Copy, Save to file, and Find (Cmd/Ctrl+F) in the response. A simple
    in-module find is fine for now; it will move to `rigel-app-core` editor
    search later.
- **Zoom:**
  - Cmd/Ctrl `+`/`-`/`0` zooms the editor and viewer font.
  - Cmd/Ctrl+Shift `+`/`-` sets the UI scale.
  - Zoom buttons sit in the status bar.
  - The level is persisted.
- **Command palette:** Cmd/Ctrl+K and Cmd/Ctrl+Shift+P, running all shell
  commands, with fuzzy search.
- **Environment switcher:** in the title bar area, with a quick look of
  current values; secrets are masked.
- **Theme:**
  - A design-token module (`src/theme.rs`) with colors, spacing, radii and
    typography, in light and dark, following the system.
  - An original visual identity for Rigel: a star/navigation motif, a calm
    deep-navy dark theme, and one accent color. Not Postman orange.
  - Contrast meets WCAG AA.
- **Accessibility basics:** full keyboard navigation, visible focus rings,
  and tooltips on icon buttons.

## Bench and tests
- Keep `--bench` from the spike (same JSON schema) and run it 3 times in
  release mode. Put the numbers in `docs/desktop.md`; they must stay within
  the spike's numbers ±15%.
- Unit-test the non-UI logic (model, URL sync, zoom persistence).
- Take a screenshot with `screencapture -x` of: the welcome screen; a request
  with a JSON response; and the command palette. Save them as
  `docs/desktop-*.png`.

## Done when
- The workspace gates pass on stable.
- The app builds and runs with `cargo run -p rigel-desktop --release -- <collection dir>`.
- The bench and screenshots are in `docs/desktop.md`.
- Report what is placeholder and what is real.
