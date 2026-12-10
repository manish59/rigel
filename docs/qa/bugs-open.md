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

## BUG-013: opening a project folder shows a "choose a folder" picker

- **Reported:** 2026-12-09 by the owner, on the installed build (main `32cbc28` era).
- **Repro:** start the example (`examples/cross-service-e2e/desktop-setup.sh`), then File >
  Open folder > `examples/cross-service-e2e/project` (a project root: `rigel-project.toml`,
  `environments/`, `connections/`, `collections/{e2e,fake-data,load}`).
- **What happens:** a picker asks to choose one of several folders instead of opening the
  project with its three collections.
- **Cause (from the code):** opening the project root itself already opens the project
  (`app.rs` `finish_open`, `NotACollection` + `rigel-project.toml` check). The chooser appears
  when the *parent* (`examples/cross-service-e2e`) is picked: `find_collections`
  (`crates/rigel-workspace/src/find.rs:84`, depth 4) does not stop at a project boundary, finds
  the 3 collections of ONE project, and `finish_open` falls through to `OpenState::Choose`
  (`app.rs` ~920). Confirm the folder picked with the owner; also check the installed build has
  the `app.rs:904` project-root check.
- **Update 2026-12-09:** the owner opened `examples/cross-service-e2e/project` itself (not the
  parent), and the installed build has the check (it landed in `b051e42`, 2026-12-05). The
  source path for a project root (`NotACollection` → `open_as_workspace` → `open_workspace` on
  the first collection) should not show the chooser, so reproduce on the installed app first:
  pick the folder with File > Open, record exactly which screen appears (the app's chooser, the
  macOS folder dialog listing `collections/ connections/ environments/ services/`, or a
  "Make this a project?" prompt), and trace from there.
- **Fix:** when every found collection belongs to the same project root P, open P
  (`open_as_workspace`), not the chooser; optionally `find_collections` stops descending at a
  folder with `rigel-project.toml`.
- **Done when:** opening a folder that has `rigel-project.toml` opens that project directly
  (all its collections in the sidebar); the picker appears only for a folder that is not a
  project and holds several collections/projects. A test opens the example project root.

## BUG-014: a db item passes with Run but fails from right-click > Run

- **Reported:** 2026-12-09 by the owner.
- **Repro:** example project, environment `local`, secrets in the keychain
  (`desktop-setup.sh`). `collections/e2e/01-smoke/07-identity-seed.req.toml`
  ("identity-db: 50 seeded customers", `kind = "db"`, connection `identity-db` with
  `password_var`): the editor's Run button passes; sidebar right-click > Run fails.
- **Cause (from the code):** right-click > Run opens the Runner panel
  (`chrome.rs:119` → `panels/host.rs` `open_runner_on`); `panels/runner/mod.rs:~473` builds
  `RunOptions` but never attaches the DB/message hubs (`base.db`, `base.messages` stay `None`),
  so the engine fails in `crates/rigel-engine/src/protocol.rs:281` ("no database connections are
  available in this runner"). The editor Send path (`exec.rs` `Hubs::of(&env).apply`) and the
  Runs window (`panels/runs/exec.rs:~138-160`) do attach them. `kind = "message"` items fail in
  the Runner panel the same way.
- **Fix:** attach hubs in the Runner panel like `runs/exec.rs` (`exec::Hubs::new(...)`, make
  `run_scopes` `pub(crate)`), close them when the part finishes; better, one shared helper used
  by Send, Runner and Runs so they cannot drift again.
- **Done when:** both paths build the run the same way (project root for `connections/`,
  environment + keychain secrets + `.local`, trust), with a test that runs the same db item
  through both entry points.

## BUG-015: windows are squeezed and cannot all be resized

- **Reported:** 2026-12-09 by the owner ("is it possible to give an option to resize any window").
- **What happens:** some windows open too small for their content and cannot be resized.
- **Cause (from the code):** there is one OS window (`main.rs:261-282`, 1360×860 centered,
  min 760×520, resizable, size never persisted); the tools are sheets inside it sized by
  `Tool::size()` (`panels/host.rs:142-168`) and clamped to 96 % width / 92 % height
  (`host.rs:1281-1305`), so they cannot be resized and shrink with the main window. Fixed inner
  widths squeeze content (`conn_window/mod.rs` `NAME_W`, `min_w(150/120)`; `kafka/mod.rs:798-846`;
  `messaging/mod.rs:857`).
- **Fix:** persist the main window bounds in `Settings` and restore them; sheets get a resize
  handle (or open as their own OS windows) with per-tool remembered size; inner fixed widths
  become flexible with minimums.
- **Done when:** every window (main, Connections, Load test, Settings, Test services/Mail,
  Kafka, Messaging, error log, dialogs that show content) is resizable with a sensible minimum
  size, opens at a size that fits its content, and remembers its last size per window kind.

## BUG-016: macOS asks for the keychain password once per secret (about 10 times a run)

- **Reported:** 2026-12-09 by the owner: "developers will stop using it on the first day".
- **Repro:** example project with 9 `secret = true` variables in `local` stored in the
  keychain; run a folder from the desktop app.
- **Cause (known):** the app is ad-hoc signed (no Team ID; zero-budget, no Apple certificate),
  so macOS asks for every keychain item an unsigned/changed binary reads. One item per secret
  means one prompt per secret, again after every app update (new code hash).
- **Fix direction (needs an ADR):** one keychain item per project (+environment) holding all
  its secrets as one blob, read once and cached in memory for the app session; no reads for
  names that are not secret; at most one prompt per project per session ("Always Allow" then
  sticks until the next update). No migration code (pre-1.0, ADR rule).
- **Done when:** running every folder of the example project prompts at most once per app
  session; a test counts keychain reads per run (1 or 0 when cached).

## BUG-017: reconnecting to a database, Redis or Kafka is slow on every run

- **Reported:** 2026-12-09 by the owner: re-running a db/redis item reconnects and takes long.
- **Measure:** CLI `rigel run examples/cross-service-e2e/project/collections/e2e --folder
  01-smoke --trust` (12 requests against local Docker) takes about 16 s.
- **Suspects:** pools opened and closed per run (and per item in the desktop), keychain reads
  per run (BUG-016), `localhost` trying `::1` first while Docker binds `127.0.0.1` only, Kafka
  metadata/consumer setup per listen.
- **Done when:** in the desktop a second run of a db/redis item reuses the connection (cached
  for the session, keyed by the resolved connection settings, dropped when they change); the
  smoke folder runs in a few seconds; timings are shown per step.

## BUG-018: Publish on a Kafka message item says the connection is not Redis

- **Reported:** 2026-12-09 by the owner.
- **Repro:** a `kind = "message"` item with `source = "kafka:user-events"` and
  `connection = "events"` (`connections/messaging/events.toml`, `kind = "kafka"`), in
  `examples/cross-service-e2e/project/collections/e2e/02-signup-email-verification/`. Press
  Publish: error "events is a kafka connection not redis" (wording approximate).
- **Cause (from the code):** every `kind = "message"` item opens `MessagingView`
  (`panels/protocols/tab.rs:206`); its `Source` enum (`messaging/model.rs:13-43`) and
  `bind::scheme` (`bind.rs:68-79`) have no Kafka, so `bind::source_of("kafka")` is `None` and
  `bound.rs:14` silently keeps the default Redis; Publish then resolves the connection as redis
  (`messaging/mod.rs:~287`) and `connections.rs:201` reports "`events` is a kafka connection, not
  redis". The engine supports Kafka message items (`rigel-hubs` `messages.rs:692`,
  `publish.rs:172`); the desktop Kafka view (`kafka/mod.rs:657`) only binds `kind = "kafka"`.
- **Fix:** route kafka-scheme message items to the Kafka produce/consume path (or add a Kafka
  arm to `messaging` `conn_form` + `session::publish`), and never fall back silently: an unknown
  scheme shows an error naming the item.
- **Done when:** Publish and Wait on message items pick the connection by its file's `kind`
  and the source prefix (kafka, redis, amqp, …), with a test per kind; a real mismatch
  (source `redis:` with a kafka connection) says which file and which kind to change.

## BUG-019: `runOnly` mail filters never match under `rigel run --capture`

- **Reported:** 2026-12-09 while building `examples/cross-service-e2e`.
- **What happens:** the capture servers started by `rigel run --capture` tag items with their
  own run id (printed, e.g. `cf680358`) while `pm.run.id` / `pm.run.email()` use another
  (`127b7723`). So `pm.mail.wait_for({..., "runOnly": True})` never finds a mail sent to
  `pm.run.email(...)`; `pm.mail.list({"runOnly": True})` returns 0 while `list({})` returns 1.
  The example now avoids `runOnly` (the run-unique `to` address isolates runs).
- **Done when:** one run id per run, shared by the capture store, `{{rigel_run_id}}`,
  `{{$runId}}`, `pm.run.id` and `pm.run.email`; a test sends a mail to `pm.run.email("x")`
  and finds it with `runOnly`.

## BUG-020: `allow_hosts` in a load profile is ignored

- **Reported:** 2026-12-09 while building `examples/cross-service-e2e`.
- **Repro:** `rigel load project/collections/load -e docker --profile browse --dry-run`
  with `allow_hosts = ["gateway", "gateway:80", "localhost"]` in `load/browse.load.toml` still
  says "non-local host(s) need --yes: gateway:80". (A single-label Docker service name is a
  private host too; consider treating names that resolve to private addresses as local.)
- **Done when:** a host listed in the profile's `allow_hosts` (host or host:port, globs as
  documented) passes the check without `--yes`; a test covers both forms.

## Note for BUG-017 (Kafka from the macOS host)

`localhost` brokers failed intermittently from the host with `BrokerTransportFailure`
(`::1:29092` refused, `127.0.0.1:29092` fine, Docker binds IPv4 only); the example now
advertises and uses `127.0.0.1:29092`. Rigel could try every resolved address (or prefer IPv4
for `localhost`) and say which address failed instead of a bare transport failure.

## BUG-021: saving a connection moves a plain `user` into the keychain and drops comments

- **Reported:** 2026-12-09, found while running `examples/cross-service-e2e` after the owner
  used the desktop Connections window on `connections/databases/identity-db.toml`.
- **What happened:** at 22:12 the desktop rewrote the file: `user = "shop"` became
  `user_var = "DB_IDENTITY_DB_USER"` with the value stored in the keychain
  (`<project id>|-|DB_IDENTITY_DB_USER`), and the file's comment line was lost. Effects: the
  CLI and the Docker runner (which only get `RIGEL_SECRET_*`) cannot connect; a CLI run on the
  Mac blocked on a keychain prompt for the new item (seen as a hang, BUG-016); a teammate who
  pulls the file has no username.
- **Area:** `apps/rigel-desktop/src/panels/database/edit.rs` (save plan, `merge_into`,
  `user_var` carry), `model::secret_var_name`.
- **Done when:** a username written in the file stays in the file on save (only fields the user
  marked secret, or passwords, go to the keychain); saving keeps comments and key order
  (`toml_edit`); a test edits only the host of a hand-written connection and diffs the file.

## BUG-022: the Kafka request's Connection tab crams everything into one row

- **Reported:** 2026-12-09 by the owner (screenshot), installed build from `32cbc28`.
- **Area:** `apps/rigel-desktop/src/panels/protocols/kafka/` (request tab Connection sub-tab);
  check the other protocol tabs (messaging, Redis, MQTT, …) for the same layout.
- **What happens:** brokers field, TLS checkbox, the SASL segmented control (No SASL / PLAIN /
  SCRAM-256 / SCRAM-512 / OAuth), the Schema Registry URL and a second Connect button sit in one
  row with no labels; placeholders are cut off ("localhost:9092 or {{kafka_br…",
  "Schema Registry URL, optic…"); the rest of the page is empty. "Item fields" / "events" chips
  do not say what they mean. Two Connect buttons (top bar and inline).
- **Fix:** a labelled vertical form (one field per row, full-width inputs, helper text) like the
  Connections editor; one Connect button (the top bar's) with the status next to it; the
  connection choice reads "Use a saved connection: events" vs "Custom for this request", and a
  saved connection shows its values read-only with "Edit in Connections" (connection policy:
  requests reference connections by name).
- **Done when:** at 900 px and at the minimum window width every field has a label and an
  uncut placeholder, there is one Connect button, and a test checks the layout bounds.

## BUG-023: no visible way to unhide a folder hidden from the tree

- **Reported:** 2026-12-09 by the owner: "when I click Hide from tree it hides, then how do I unhide?"
- **What exists:** the only way back is a small faint link in the sidebar footer, "N hidden ·
  Show" (`apps/rigel-desktop/src/ws_view.rs:~1523`, `ws_show_hidden`), and it unhides
  everything at once. The owner did not find it. Hiding (`ws_view.rs:264`, "Hide from the
  tree") gives no feedback about where it went or how to undo it.
- **Done when:** after hiding, a toast says "<name> hidden from the tree · Undo"; hidden
  folders can be brought back one by one (a "Hidden folders" list from the footer link, the
  project's right-click menu "Show hidden folders…", View menu and the command palette); the
  footer link reads as a control, not as faint text. Test: hide, undo from the toast; hide two,
  show one from the list.

## BUG-024: saving a request rewrites `code = '''…'''` literal strings as `"""…"""`

Reported 2026-12-10 by the cross-service e2e session. Saving a request in the desktop turns
TOML literal strings (`'''…'''`) in script `code` into basic strings (`"""…"""`). The value
stays the same only if backslashes are escaped (a Python regex like `\d` must round-trip), and
every save churns the diff of hand-written files. Expected: scripts keep their literal-string
form, or at least round-trip byte for byte when unchanged (same "keep formatting" goal as
BUG-021). Check first: a script containing `\d` and `\n` survives save → reload → run unchanged.
