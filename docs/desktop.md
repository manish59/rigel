# Rigel desktop (gpui)

`apps/rigel-desktop` is the native app. Run it:

```sh
cargo run -p rigel-desktop --release -- path/to/collection   # open a collection
cargo run -p rigel-desktop --release                          # welcome screen (project first)
cargo run -p rigel-desktop --release -- --demo                # offline demo API + collection
cargo run -p rigel-desktop --release -- --bench               # prints one JSON line
```

## Stable Rust: how it builds

The spike needed nightly (`gpui-kit` / `gpui-component 0.12` on the `gpui-pre 0.3.x`
snapshot use newer std APIs). The app instead pins the older, stable-compatible pair:

| Crate | Pin |
|---|---|
| `gpui` | `=0.2.2` (crates.io, Zed's gpui as of Oct 2025), feature `runtime_shaders` |
| `gpui-component` | `=0.5.1` (targets `gpui 0.2.x`) |

Builds on the repo's stable toolchain (MSRV 1.97); no `rust-toolchain.toml`.
`runtime_shaders` compiles the Metal shaders on first launch (about 250 ms the very first
time, cached by the OS after), so building does not require Xcode's separate Metal Toolchain
component. Remove the feature if your machine has `xcrun metal`.

Upgrade path: bump both pins together and re-run the gates. `gpui 0.2.2` has no
`focus_visible` style (we use `.focus(...)`) and no frame-rate caps in `WindowOptions`.

## Layout

```
src/
  main.rs            args, window, menus
  app.rs             AppView: state and logic (workspace, tabs, send, session)
  render.rs          root layout + every action handler
  actions.rs         actions and key bindings (one place)
  theme.rs           design tokens, light/dark palettes, WCAG test
  model.rs           view-model: Settings, URL<->params sync, Draft entity, fuzzy
  exec.rs            request execution on tokio (off the UI thread)
  ops.rs             sidebar file operations via rigel_model::fs (unit tested)
  sidebar.rs tabbar.rs request_bar.rs chrome.rs palette.rs welcome.rs
  rail.rs            navigation rail and its sidebar sections (ADR 0032)
  coll_tabs.rs       open collections + the project switcher in the title bar
  ws_view.rs         the Collections tree: every collection of the project
  ui.rs              shared widgets (icon_btn with tooltip + focus ring, pill, kbd)
  widgets/file_pick.rs   native file picker + copy-into-collection helper
  panels/
    placeholder.rs   shared "coming soon" view
    request/         one module per request tab: params (real), auth, headers,
                     body (read-only summary), scripts, settings, docs
    response/        viewer.rs (virtualized text viewer), headers, cookies, tests
```

## Navigation (ADR 0032, 0035)

```
+------------------------------------------------------------------------------+
| *  Shop v                      (o) staging v   theme layout search gear       |  title bar
+----+--------------------+----------------------------------------------------+
| Pr | PROJECT     [⚙][+] | [GET List users] [POST Create user x]              |  request tabs
| En | v orders        [.]|----------------------------------------------------|
| Cn |     GET  List      |  URL bar, request panels, response                 |
| Hi | > payments      [.]|                                                    |
| -- |                    |                                                    |
| Ru |                    |                                                    |
| Lo |                    |                                                    |
| Mo |                    |                                                    |
| .. |                    |                                                    |
|    |                    |                                                    |
| Se |                    |                                                    |
+----+--------------------+----------------------------------------------------+
 rail  section sidebar      [⚙] project settings, [.] folder menu
```

- The **rail** (`rail.rs`): Project, Environments and History switch the sidebar;
  Connections shows the Connections section: groups by kind, a status dot per connection, icon
  buttons to test, edit and add, the one place to list, add, edit and test connections
  (ADR 0038) (⌃⌘1–4 on macOS, Ctrl+Alt+1–4 elsewhere; View menu). Clicking the active one
  collapses the sidebar (⌘B toggles it too). Runs, Load tests and Mocks open their tool
  windows; More lists the other tools (Database, Kafka, Messaging, Realtime, gRPC, Proxy,
  Capture inbox, Network checks and log, Safety, API design, Console, Agent Activity, Compare); Settings at
  the bottom opens the Rigel settings. Every item is a Tab stop with a tooltip.
- **Project** (`ws_view.rs`, ADR 0035) is one tree: the project, its top-level folders
  (`collections/<service>/` on disk), then their folders and requests. There is no view
  switch and no "open collection": every top-level folder is indexed in the background
  (each keeps its own `WorkspaceIndex`), and the *current* folder (`Workspace.root`)
  follows the active tab, so a click on a request of another folder makes that folder
  current at once (no reopen; tabs and drafts of every folder stay open). Search, reorder,
  drag and drop (also across top-level folders), rename, delete, duplicate, export, the
  file watcher, disk-conflict detection and MCP revalidation work across all of them.
- A **top-level folder's menu** (right-click or "…"): New request, New folder, Run
  folder…, the coverage/summary/prove checks, **Settings…** (shared auth, base URL,
  scripts, variables: `coll_settings`), Export folder…, Rename, Reveal, Hide (only for you).
  The header ⚙ opens **Project settings** (`project_settings.rs`: name, location, counts,
  Edit environments…).
- **An empty project** opens on an empty tree with one muted line, "Nothing here yet. New request (⌘N) · Import"
  (inline links; the header has New folder). New request with no folder makes the first one,
  `collections/api` (`ws_view::FIRST_FOLDER`); New folder at the project level and an
  import each add one top-level folder.
- **Runs** (`panels/runner`) target the whole project (each top-level folder in turn, one
  report), a top-level folder, a folder or a request: the Runner's picker lists
  "Whole project" and every folder; context menus have Run… on each of them.
- The **title bar** shows the project name; its menu has Open project…, New project…,
  Import…, New folder from a template…, Project settings…, recent projects and Close
  project. The project open at quit (`settings.open_project`) opens again at start; the
  session (tabs, drafts) is per project.
- **Request tabs** stay horizontal above the editor.
- To open a tool from the rail, add it to `RAIL_TOOLS` or `MORE_ITEMS` in `rail.rs`; it
  opens through `toggle_tool` (`panels/host.rs`) like every other entry point.
- **Words** (ADR 0035): the UI says project, folder (a top-level one is a *service
  folder* where it matters) and request; "collection" is used only for the Postman and
  Insomnia import formats. Variables come from the **Environment** or **From earlier
  steps**.

## Adding a request panel

1. Create `src/panels/request/<name>.rs` exporting `pub const DEF: PanelDef`
   (id, title, badge fn, build fn). Copy `params.rs`.
2. The panel is a gpui entity holding the tab's `Entity<Draft>` (`PanelCtx.draft`).
   Read `draft.read(cx).request`; edit through `draft.update(cx, |d, cx| ...)` and emit
   `DraftEvent::Edited` (marks the tab dirty). If you change params, use
   `Draft::set_params`: the URL bar follows. Observe the draft to re-render on external
   edits (the URL bar edits params; you receive `DraftEvent::ParamsChanged`).
3. Add `pub mod <name>;` and the `DEF` to `PANELS` in `panels/request/mod.rs`.
4. Use `theme::pal(cx)` for colors and `theme::s(px)` for scaled sizes; never hard-code
   colors. Use `ui::icon_btn` for icon buttons (tooltip + focus ring included).
5. Entities are created lazily for the active tab only; keep construction cheap.

Response views follow the same idea in `panels/response/mod.rs` (`RView` + match arm).
Panels that pick files should use `widgets::file_pick` (`pick_files`, `plan`, `resolve`):
files inside the collection are stored relative; outside files offer
copy-into-collection (recommended) or absolute reference (needs
`Settings::allow_outside_files`, passed to the engine as `allow_outside_files`).

## Autosave

Rigel settings > Requests > **Save edits to files automatically** (`autosave.rs`,
`Settings::autosave`, default **After a pause**):

- **After a pause**: a saved request is written to its file when it has been unchanged for
  2 seconds after an edit (rapid typing gives one write).
- **When you switch tabs or leave the app**: written when its tab stops being active, the
  window deactivates or the app quits.
- **Off**: files are written only by Save (Cmd-S) and Save all; edits stay as session drafts.

Autosave runs the same path as Cmd-S (`save_tab`), so validation and the disk-conflict check
are shared: a file changed on disk by someone else is never overwritten (the tab stays
unsaved and the Reload / Keep mine banner decides). Tabs without a file (scratch) are never
written; Save As still asks for a place. A failed autosave shows "Save failed: ..." once per
tab and leaves the tab unsaved. Successful autosaves are silent (the tab's unsaved dot clears;
the title bar's Save all count shows only while something is unsaved).

## Requirements, traceability and manual steps (ADR 0041)

- **Validation tab.** Every request kind has a Validation tab (HTTP panels; the common
  sub-tabs of hosted kinds): Verifies (requirement id chips, a picker over the project's
  `requirements.toml`, unknown ids in red), Risk, Phase (IQ/OQ/PQ) and Expected. It edits
  `request.validation` through the draft, so save and autosave apply. Nothing set means no
  `[validation]` table in the file. Code: `panels/request/validation.rs`.
- **Manual step.** New item > "Manual step" creates `<name>.manual.toml`. Opening it shows
  `panels/manual.rs` instead of the request bar and panels: name, Instructions and the
  Validation panel. Send is off for it; a tester does the step when a protocol runs (see Protocol runs below).
- **Requirements screen.** The rail's Requirements button (`rail-requirements`, icon
  `list-checks`), View > "Requirements & Traceability" (macOS menu bar), `ToggleRequirements`
  (secondary-alt-v), the project menu > "Requirements..." or the command palette
  ("Requirements: list and traceability"). `panels/requirements/`: a table you can add, edit
  (the id is fixed once created) and delete, written with `save_requirements`; beside it the
  traceability of each requirement (its tests, click to open; status "Untested", "Not run",
  "Passed" or "Failed" from the latest protocol run, labeled with its time) and the problems from `rigel_assure::trace`. The files are read
  and written off the UI thread when the screen opens, after each change and on Refresh.
- **Protocol runs** (`panels/requirements/protocol_ui.rs`, view model in `evidence.rs`).
  "Run protocol" in the Requirements header (or the palette, "Protocol: run") opens a card:
  Environment (the current one preselected), Tester (required, remembered in
  `protocol-tester.txt` in the config folder) and an optional folder. It warns when the
  project is not trusted (a "Trust this project" button uses the app's own trust flow and the
  run stays off until then), when the run will be a dry run (git state read off the UI thread,
  with the reason) and when the environment is production (read-only). The run happens off
  the UI thread (`rigel_assure::protocol::run_protocol`, trust Full) and opens the evidence:
  a verdict banner (PASS, FAIL, INCOMPLETE: N manual pending, DRY RUN: NOT EVIDENCE with the
  reason), the folder with Open folder, the fingerprint with Copy, Verify, Export PDF (`add_report` with the built-in template on a
  blocking thread; the new fingerprint replaces the shown one and the PDF opens), steps grouped
  Automated and Manual (result chip, verified ids, expected, actual), deviations and the
  setup steps (collapsed). A pending manual step shows its instructions, a comment, Attach
  screenshot and Pass / Fail; Record calls `sign_step` on a blocking thread, then the step is
  locked and the view shows the returned record. Errors (already recorded, changed folder,
  lock held) show under the step. "Past runs" lists `.rigel/evidence/*` (newest first, with
  the verdict); clicking one opens it with the same view, so pending steps can still be signed.
  Not yet in the app: the governance policy hook and websocket / gRPC steps (the CLI has both).
- QA: suite V (`qa/v.rs`), `scripts/qa/run.sh V1.1 V1.2 V2.1`.

## Real vs placeholder

Real: window and title bar, resizable sidebar with tree, filter, context menu, inline
rename, duplicate, delete with confirm, drag to reorder/move, reveal; tab strip (pin,
reorder by drag, middle-click close, dirty dot, virtualized, Cmd+1..9); request bar
(method picker with custom methods, `{{var}}` highlight and unresolved warning, Send,
Cancel, Save); Params panel (reference); response status strip, Pretty/Raw (virtualized,
selection, horizontal windowing, find, copy, save), Headers, Cookies; environment
switcher with masked secrets; command palette; editor zoom and UI scale (persisted);
System/Light/Dark theme (persisted); session restore (only the active tab is parsed,
cached response mapped from the response cache); welcome screen (project first, see below).

## Project-first start (ADR 0033)

- **Welcome**: New project…, Open project…, Clone from git…, Import… (Postman, Insomnia,
  Bruno, OpenAPI, HAR, cURL), Recent projects (`settings.recent_projects`) and a small "Just
  try a request" (scratch). The File menu, palette and project switcher have New project… and
  Open project… too.
- **New project…** (`new_collection.rs`, `Kind::Project`): name, folder, template and the
  base URL of the app; writes the project, its green `local` environment with `base_url` and
  a first collection in `collections/`.
- **Imports land in a project** (`AppView::land_import`): with a project open, straight into
  its `collections/`; without one, the dialog (`Kind::Import`) asks for a new project or an
  existing one (recent projects, or Existing project…; a folder that is not a project becomes
  one). The Import window (`ImportEvent::NeedsProject`), a dropped file, cURL from the
  clipboard and a Postman file in a cloned repository all go through it.
- **A folder that is not a project** shows "Make {name} a project?" (`OpenState::NoProject`):
  one click writes `rigel-project.toml` and `local`, then the folder opens; Cancel opens
  nothing. A folder whose collections each have their own project shows the chooser.
- **Scratch Save** asks which project: a recent project, Existing project…, or a new one;
  "Existing folder…" still adds to a folder you have.

## Errors

Every error toast (`AppView::toast` for messages that read as errors, `toast_error` for raw
ones) is recorded in the error log (Console → Errors, `widgets/errors.rs`) and shows Copy
and Details; its text is selectable (`errors::selectable`, gpui-component's text view).
Runner, Import window and updater failures are recorded too, with Copy and Details on their
banners. New error sites: `errors::record` + `copy_btn` + `details_link`.

Scripts run on Send: the app calls `rigel_engine::send_one` (the same per-request pipeline
as `Runner::run`), so inherited auth, collection/folder/request pre-request and test
scripts, the 401 challenge retry and `rigel.visualizer` all work. `exec::Resp` carries `tests`,
`console` and `visualizer`. After each send `ResponseView::set_state` feeds `Resp.tests`
into the Tests view, and `AppView::after_send` logs the request, the script `console.*`
lines and the response (or error) to the Console and appends a history entry.
`exec::skeleton` builds the folder chain (auth and scripts) from a few small files, so a
send never loads the whole collection.

Tool windows (`panels/host.rs`, one open at a time, Escape closes, palette command each):

| Window | Palette | Key | Host |
|---|---|---|---|
| Runner (`panels/runner`) | Runner: run collection | Cmd-Alt-R | sheet, loads the collection off-thread; header `<project> / <env>`; after a run, "What this tests" (the plain-English summary of what ran, one line of counts, click to expand) sits above the results |
| Runs (`panels/runs`) | Runs: saved runs and history | Cmd-Alt-U | sheet; left: saved `runs/*.run.toml` (new, edit, duplicate, delete, Run, Run with...); middle: history of the selection with a duration sparkline and retention; right: live run, run detail (results tree, failing-request inspector with the stored response body and headers, timeline, config snapshot; Re-run, Re-run failed only, Pin as baseline, "n requests differ from the baseline" with Show differences, HTML report, export JUnit/JSON/HTML, copy CLI command), compare two runs (changed responses per request with before/after fields, then assertions and timings), config editor. The entity lives for the session so a run continues when the sheet is closed. Every Runner panel run is recorded too, and "Save as run configuration" writes a file |
| History (`panels/history`) | History: show sent requests | Cmd-Shift-Y | right drawer; Reopen opens a tab; Clear empties it |
| Agent Activity (`panels/agent_activity`) | Agent Activity: live MCP tool calls | none | right drawer; live 2s background polling of `agent-history.jsonl` while open (Auto-refresh toggle + Refresh), filter chips (`All`, `Denied`, `Errors`, `Allowed`, `Confirmed`, client), per-row Open (in-workspace requests) and secret-safe Copy for AI agents |
| Console (`panels/console`) | Console: show | Cmd-Alt-C | right drawer; one buffer per session |
| Import (`panels/import`) | Import collection | Cmd-Shift-I | sheet; `Done(root)` opens the workspace |
| Export (`panels/export`) | Export collection | Cmd-Shift-E | sheet |
| Codegen (`panels/codegen`) | Generate code for this request | Cmd-Shift-C | sheet; follows the active draft live |
| Capture inbox (`panels/inbox`) | Capture: open inbox | Cmd-Alt-M | sheet; starts or stops a loopback SMTP + HTTP catcher (`rigel-capture`) on the ports in its header and lists mail, webhooks and SMS with search. HTML mail is shown as plain text (never rendered), links are listed and copied on click, never opened. The entity lives for the whole session so the servers keep running when the sheet is closed |
| Saved examples (`panels/examples`) | Examples: show saved examples | none | right drawer for the active request; rename and delete write to the draft. "Save response as example" is on the response toolbar and in the palette |
| Collection and folder settings (`panels/coll_settings`) | Collection: settings | gear in the sidebar header, "Settings..." in the context menu of the root and of folders | sheet with Overview, Auth, Variables, Scripts, Setup / teardown and Network tabs. The request Auth, Scripts and Settings panels are reused on throwaway drafts and folded back into `rigel.toml` / `folder.toml`; only edited fields are rewritten |

The Load tests window shows `<project> / <env>` in its results header (a past run shows its
own), and the status bar shows `<project> / <env>` of the open collection.

Workspace trust (`trust.rs`): opening a collection looks it up in the trust store. Until it is
trusted a banner shows "Trust this collection"; sends and runner runs pass
`Trust::Restricted` (no scripts, no request-level proxy/TLS, no file reads). `--demo` runs are
trusted for the session without writing the store; imported collections stay restricted.
A new project made by "New collection" is trusted; a collection added to an existing project
keeps that project's trust, so adding one to a cloned project trusts nothing (RIGEL-AUDIT-020).

The environment editor opens from the palette or "Edit environments..." in the
environment popover. Secret values load from the OS keychain (`rigel_secrets::KeychainStore`)
after a workspace opens; tests use `MemoryStore`. The Auth panel reads the request's
ancestors (`exec::skeleton` + `chain_for`) so Inherit shows where the auth comes from.

Placeholder / not yet wired: Body is real (CodeEditor); the Scripts panel still uses
gpui-component's `Input` (the swap to `widgets::editor::CodeEditor` needs a caret API on
`CodeEditor`); `rigel.visualizer` output is carried on `Resp` but has no view; history is
in memory (not persisted across launches).

## Benchmark

Three release runs of `--bench` (macOS arm64, 60 Hz, other builds running). The spike
reference is in `docs/spikes/gpui.md`.

```
{"framework":"gpui","startup_ms":263,"rss_mb_200_tabs":102.95,"load_50mb_ms":245.81,"rss_mb_50mb":216.17,"frame_p50_ms":16.67,"frame_p99_ms":17.48,"frame_max_ms":21.67,"frame_p99_ms_during_requests":16.8,"idle_cpu_pct":1.23,"binary_mb":18.7}
{"framework":"gpui","startup_ms":162.24,"rss_mb_200_tabs":102.48,"load_50mb_ms":150.18,"rss_mb_50mb":215.53,"frame_p50_ms":16.66,"frame_p99_ms":17.23,"frame_max_ms":20.35,"frame_p99_ms_during_requests":19.21,"idle_cpu_pct":1.23,"binary_mb":18.7}
{"framework":"gpui","startup_ms":162.21,"rss_mb_200_tabs":102.58,"load_50mb_ms":150.32,"rss_mb_50mb":215.8,"frame_p50_ms":16.65,"frame_p99_ms":17.38,"frame_max_ms":22.26,"frame_p99_ms_during_requests":17.32,"idle_cpu_pct":1.24,"binary_mb":18.7}
```

Median: startup 162.2 ms (spike 182.5), RSS with 200 tabs 102.6 MB (spike 84.4), load of a
50 MB document 150.3 ms (spike 113.8), RSS after 50 MB 215.8 MB (spike 197.6), frame p50
16.66 / p99 17.38 / max 21.67 ms (spike 16.67 / 16.78 / 23.1), p99 during 20 requests
17.32 ms (spike 16.74), idle CPU 1.23 % (spike 0.01), binary 18.7 MB (spike 21.7).

Within the spike's range: startup, frame times, binary size. Outside +/-15 %: RSS (+22 %,
the real shell has more state and a second tokio pool), 50 MB load (+32 %, two extra
vsync frames: the viewer entity is created on the first frame), and idle CPU (1.2 %: a
~3 Hz re-render of the root view, probably caret blink in gpui-component's input; the
spike had no inputs on screen). These are the first things to look at next.


## Screenshots

Navigation rail (ADR 0032): `docs/screenshots/navigation-rail/` (Collections, Environments,
Connections, More and the project menu; light and dark; scenes `--scene=rail-<step>`).

`docs/desktop-welcome.png`, `docs/desktop-light.png`, `docs/desktop-dark.png`
(same request and JSON response), `docs/desktop-palette.png`.
