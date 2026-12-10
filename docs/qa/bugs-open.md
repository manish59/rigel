# Open bugs

Bugs reported by the owner or testers that are not fixed yet. When one is fixed, move it to
the suite's results file with the regression test that keeps it fixed.

## BUG-004: reordering requests does not stick

- **Reported:** 2026-12-06 by the owner, on the build from `c3acfa4` (project layout).
- **Investigate:** Wednesday 2026-12-09, with BUG-001–003.
- **Area:** desktop sidebar drag/reorder (`apps/rigel-desktop/src/ops.rs` reorder/move, which
  writes `seq` into the request files), the sidebar index (`rigel-workspace` `WorkspaceIndex`,
  revalidated by mtime/size) and the order used by the runner.

**What happens:** moving a request to another position in the sidebar, it goes back to where
it was (immediately or after a reload; to confirm with the owner).

**Check:** `seq` is written to the moved request and its neighbours and the write lands in the
collection under `<project>/collections/…`; the index is refreshed after the write (a cached
index or a stale `seq` would snap it back); folder order (`folder.toml` `seq`) too; the
runner and "Run folder" follow the new order. Note `ops::tests::reorder_and_move` failed
during the ADR 0030 test run (fixed as a fixture problem): look again at whether the product
path also writes to the wrong place.

**Done when:** a test drags a request to a new position, reloads the collection and the app,
and the order is kept on disk, in the sidebar and in the runner.

## BUG-006: load test fails 100% when a request needs a token set by another request

- **Reported:** 2026-12-06 by the owner: POST create-product (pre-request faker script, tests
  script, Bearer `{{token}}` set by an earlier login) works with Send, fails 100% in a load test.
- **Investigate:** Wednesday 2026-12-09.
- **Area:** `apps/rigel-desktop/src/panels/load/mod.rs` `start_profile` → `RunOptions` built
  from the environment file only (`run_store::apply_config`).

**Cause (from the code):** a load run gets neither the session's run values (the token set by
the login's script; by design a load run should not depend on clicks made earlier) nor keychain
secrets or `.local` personal values (a bug: Send and the Runner fill these since ADR 0030 lane 3,
the Load window does not). So `{{token}}` is empty and every request gets 401.

**Fix:**
1. Fill keychain secrets and `.local` overlays in load runs exactly like the Runner
   (`fill_run_secrets`).
2. Preflight: before starting, resolve the target's variables; if any used variable is empty
   (e.g. `{{token}}` only set by scripts elsewhere), say so and offer "Add a setup step".
3. **Setup step per virtual user** in load profiles: run a request or folder (e.g. login) once
   per VU before its loop, keeping the values it sets for that VU; optional teardown. Then the
   journey is only the request under test.
4. The live view and report show the top errors (status codes and messages, e.g. "401 × 9,812")
   with one example request/response each, so the cause is visible without guessing.

**Done when:** a load test of a Bearer-protected POST with a login setup step runs with 0%
auth errors; a load test with an unset variable is stopped at preflight with a clear message.

## BUG-007: Rigel settings cannot be found

- **Reported:** 2026-12-09 by the owner ("there are collection settings but there is also rigel
  settings but it is not visible").
- **Cause:** the app settings were reachable only by ⌘, and the command palette. The sidebar
  gear opens *Collection* settings; there was no button and no menu item for Rigel settings.
- **Fix (in progress):** a gear "Rigel settings (⌘,)" in the title bar and **Rigel → Settings…**
  in the menu bar (`chrome.rs`, `main.rs`).

## BUG-008: the menu bar (About, File, View…) sometimes greys out

- **Reported:** 2026-12-09 by the owner.
- **Cause:** menu items are enabled only when their action has a handler on the focused
  element's path, and every handler is on the app view's root (`render.rs` `on_action`). When
  the focused element goes away (a dialog, field or popup that had focus closes) nothing is
  focused, macOS finds no handler and disables every item.
- **Fix (in progress):** when nothing is focused, the app view takes focus back on its next
  render (`render.rs`).

## BUG-009: crash "cannot call defer_draw during deferred drawing" (GitHub #13)

- **Reported:** 2026-12-08 by the owner on 0.9.0-beta.2 (`97817ca`), Request tab, macOS 15.6.
- **Cause:** gpui panics when a deferred element (dropdown, context menu, popover) is drawn
  inside another deferred overlay: e.g. a dropdown in Settings or another tool window, or the
  right-click menu of a text field in a dialog.
- **Fix (in progress):** `third_party/gpui-component/src/layer.rs`, a nesting-safe
  `deferred` that draws in place when already inside a deferred layer; every `deferred(` in the
  vendored component library and in the desktop app uses it (RIGEL-PATCHES.md item 5).

## BUG-010: renaming a request or folder does not rename its file

- **Reported:** 2026-12-09 by the owner.
- **Cause:** `ops::rename_request` / `rename_folder` change only the `name` inside the file
  (`folder.toml`); the file or directory keeps its old slug, so the files in git no longer
  match what the sidebar shows.
- **Fix:** rename the file to the new name's slug (`fs::slugify`, `free_file` on collision) and
  the folder directory likewise, as one `git mv`-friendly rename; then update everything that
  points at the old path: open tabs, drafts, the sidebar index, load profiles (`target`,
  `setup`), runner targets, saved journeys, history links. No old-path fallback (pre-1.0 rule).
- **Done when:** a test renames a request and a folder, the files are renamed on disk, the open
  tab follows, and a load profile and runner target that pointed at them still run.

## BUG-011: a file outside the collection cannot be sent ("absolute path doesn't work")

- **Reported:** 2026-12-09 by the owner (file upload in a REST request).
- **Cause:** choosing "Reference absolute path" saves the path, but sending refuses it: the
  engine allows files outside the collection only with `allow_outside_files`
  (`rigel-engine/src/http.rs` `resolve_upload_path`), which the desktop never sets. The rule
  itself is right (SECURITY.md: an opened collection must not be able to upload `~/.ssh/...`),
  but a file the user picked themselves must work.
- **Fix (best practice):**
  1. Picking a file outside the collection shows one small prompt, not a dialog:
     "report.pdf is outside the collection. **Copy into collection** (recommended: teammates
     and CI get it) · **Use from where it is** (this computer only)" with "Remember my choice".
  2. A Rigel setting "Files outside the collection: Ask / Copy / Use in place" (default Ask).
  3. "Use in place" records the exact path in the project's git-ignored local state as
     allowed by this user; sending allows exactly those paths. A path in a cloned or imported
     collection that this user never picked stays refused, with "Allow this file" in the error.
  4. Copied files go to `files/` next to the request's collection; the body stores the relative
     path.
- **Done when:** both choices send the file; a collection from elsewhere that points at an
  absolute path is refused until the user allows it; the setting skips the prompt.

## BUG-012: ~300 MB memory with a few large responses

- **Reported:** 2026-12-09 by the owner on macOS: 5 REST requests (10 MB+ zip uploads, each runs
  ~30 minutes and returns ~30 MB) → Activity Monitor showed more than 300 MB.
- **Measured:** idle app with a project open is ~91 MB (about half graphics). Uploads are
  streamed from disk (`PreparedBody` file variant), so they are not the cause.
- **Cause:** responses are held fully in memory (`rigel-engine/src/http.rs`, only a size cap
  `BODY_CAP`), and the desktop viewer adds decoded text, pretty text, line index and tree
  copies: ~60–90 MB per 30 MB response, ×5 open tabs.
- **Fix:** spool responses over ~5 MB to the app cache as they arrive and page the viewer from
  disk (search, folding, copy keep working); binary bodies are not decoded (type, size, Save
  as, Open, hex preview); only the visible tab keeps a viewer document; history and run
  reports keep a summary + file, not the body; long requests show live bytes/time progress,
  have no silent default timeout cutting them off, cancel always works; memory budget test in
  CI (5 × 30 MB responses under ~150 MB footprint).
- **Update 2026-12-09 (main cause for repeated sends):** the Network log keeps full bodies of
  every exchange in memory up to `Limits::memory_bytes` = **256 MB**
  (`crates/rigel-engine/src/netlog/store.rs`), so re-sending 30 MB requests fills it. History
  keeps only `ResponseMeta` (no body). Fix: the in-memory budget becomes small (e.g. 16–32 MB);
  bodies above a few hundred KB live only on disk (`body_cap` already 1 MB on disk) and are read
  back when an entry is opened; the budget is shown and settable in Settings.
