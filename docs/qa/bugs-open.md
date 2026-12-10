# Open bugs

Bugs reported by the owner or testers that are not fixed yet. When one is fixed, move it to
the suite's results file with the regression test that keeps it fixed.

## BUG-001: a database query always runs on the last connection created

- **Reported:** 2026-12-06 by the owner, on 0.9.0-beta.2 built from `c3acfa4`.
- **Investigate:** Wednesday 2026-12-09.
- **Area:** Desktop → database query tab (`apps/rigel-desktop/src/panels/database/`), connection
  picker and the query's connection binding.

**Steps**
1. New → Database query. The tab opens with no connection.
2. Connection tab → create a connection `orders`, then `payments`, then `pricing` (any engine).
3. Select `orders` in the connection picker.
4. Run `select current_database();` (or any query that shows which database answered).

**Expected:** the query runs on the selected connection (`orders`).
**Actual:** it always runs on the last connection created (`pricing`), whatever is selected.

**Likely places to look (not verified):** the query tab stores the connection name it was
given when the last connection was saved and the picker selection does not update it, or the
run path resolves "the connection" from the collection's list (last entry) instead of the tab's
selection.

**Design note from the owner:** a SQL query should be independent of connections: the query
text is its own thing, and the user picks which connection (and environment) to run it on at
run time, like a database client. Creating connections from inside a query tab must not
re-bind the query to the newest one.

**Done when:** the selected connection is the one that answers (checked by a test that creates
three connections, selects the first and asserts the result came from it); switching the
picker between runs switches the target; the selection is saved with the query.

## BUG-002: "Turn on Allow writes" points at a button that is labelled "Read-only"

- **Reported:** 2026-12-06 by the owner (could not run a DELETE).
- **Investigate:** Wednesday 2026-12-09, with BUG-001.
- **Area:** `apps/rigel-desktop/src/panels/database/model.rs:151` (the error text) and
  `mod.rs` ~2005 (the `db-writes` toolbar button).

**What happens:** a write statement is refused with "… Turn on "Allow writes" for this session
to run it". No control is called "Allow writes": the switch is a toolbar button labelled
**Read-only** (green) that becomes **Writes allowed** (orange) when clicked. Users do not find it.

**Fix:**
- Put an **Allow writes for this session** button inside the error itself, which turns writes on
  and re-runs the statement (production still asks for the typed confirmation).
- Make the toolbar control read as a switch with the same words as the message, e.g.
  "Writes: off / on" with the tooltip "Allow statements that write, for this session only".
- The error is copyable (see `gui.copy-errors`).

**Done when:** a test runs a DELETE, gets the error, clicks the button in the error, and the
DELETE runs; the toolbar label and the message use the same words.

**Update 2026-12-06:** the owner sees the button and clicking it still does not let the DELETE
run. Likely linked to BUG-001: "Allow writes" is stored per connection session
(`allow_writes()` reads `self.sessions[self.active]`), and in a query tab every newly saved
connection becomes the tab's active one (`open_saved`, hosted branch, sets `self.active`
directly). So writes may be turned on for the connection shown while the statement runs on
another one that is still read-only. Check both bugs together.

## BUG-003: the SQL query tab has no Params field, so variables cannot be used

- **Reported:** 2026-12-06 by the owner (tried `WHERE email={{email}}`).
- **Investigate:** with BUG-001/002.
- **Area:** desktop database query tab (`apps/rigel-desktop/src/panels/database/`); the engine
  rule is `crates/rigel-engine/src/protocol.rs` `db_statement`.

**What happens:** `{{variable}}` in SQL text is refused (correctly: SQL injection), and the
message says to use a placeholder and `params = ["{{id}}"]`. The query tab has no place to
enter params; users must edit the `.req.toml` by hand. Check that saving from the tab keeps
existing params (`ops.rs:215` and `carry.rs:257` build items with `params: Vec::new()`).

**Fix:** a **Params** table under the SQL editor (`$1` / `?` / `@P1` rows, values may use
`{{variables}}`, resolved and bound at run time). Better still: when the user types
`{{email}}` in the SQL, offer "Turn into a parameter" which rewrites it to the driver's
placeholder and adds the row.

**Done when:** a query with `WHERE email = $1` and a Params row `{{email}}` runs from the tab,
saves, reloads with the param intact, and `{{email}}` in the SQL offers the conversion.

**Update 2026-12-06 (root cause found):** the editor's Run (`panels/database/mod.rs` `run` →
`run_stmts` → `launch`) sends the editor text as-is to the selected connection. It does not
run the item's pre-request or tests scripts, does not read `params`, and does not resolve
variables. Scripts and params only apply when the item runs through the engine (Runner). So
"set `email` in the pre-request, then run the SQL from the editor" can never work today.
**Fix:** Run in a query item goes through the engine's db item path (`rigel-engine`
`protocol.rs`): pre-request script → variables bound via the Params table → statement → tests
script, with results in the same Tests/Output tabs as HTTP. Keep a separate "Run selection
(raw)" only for ad-hoc text in the standalone Database window.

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

## BUG-005: saving a connection looks like nothing was saved; some connections are missing

- **Reported:** 2026-12-06 by the owner. Project: a Postman import with the project root also
  being the collection (`rigel-project.toml` and `rigel.toml` side by side).
- **Investigate:** Wednesday 2026-12-09, with BUG-001 (likely linked).

**Found on disk:** only `connections/databases/auth_db.toml` (kind, host, port, database,
`user_var`, `password_var`). Credentials are correctly only referenced (values in the
keychain). The connections the owner reported creating earlier for BUG-001 (orders, payments,
pricing) exist nowhere on disk.

**Problems:**
1. Connections created from a query tab may not be saved, or are replaced by the next one
   (check `open_saved`, the hosted branch, and `save_connection` with the project's
   `connections_root`).
2. No feedback: after Save the app should say where the file went
   ("Saved connections/databases/auth_db.toml; user and password in the keychain") and the
   form should show "stored in keychain ✓" beside credential fields, with a link to reveal the
   file. Today it looks as if nothing was saved.

**Done when:** creating three connections from a query tab writes three files; reopening the
project lists all three; the save message and the keychain markers are shown.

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
