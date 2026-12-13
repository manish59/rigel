# QA results: suites A–H

Last full run: 2026-12-04, `scripts/qa/run.sh all` on macOS (debug build), 116 automated cases: fixed 7, pass 109.
Manual checklists (OS dialogs, system browser, clipboard, network) are in `cases/<suite>.md` and were not run here.

Every step clicks, right-clicks, drags or types at the element drawn in the window
(see README). Bugs found are fixed with a regression test ("fixed" rows).

## Decisions needed

1. **Next/previous collection has no shortcut** (only palette commands). Recommend ⌃⌘] / ⌃⌘[ (same as Xcode tab switching) or ⌘⌥→/←.
2. **No "Run folder…" / "Run collection…" in the sidebar context menus.** The runner opens with ⌥⌘R or the palette, then the folder is chosen by clicking a chip that cycles through every folder. Recommend a context-menu item that opens the runner on that folder, and a dropdown instead of the cycling chip.
3. **Sidebar filter is fuzzy** (`oauth` matches "Digest … qop=auth"). Recommend ranking substring matches first or a substring-only mode; keep fuzzy for the palette.
4. **Script-set variables are applied in memory only** (same as extraction rules: never written to the environment file). Confirm this is the wanted behaviour (Postman persists "current values" locally).

## Cases

| Case | Title | Automated test | Result | Screenshots | Notes |
|---|---|---|---|---|---|
| A1.1 | Welcome screen on first run | `--qa=A1.1` | pass | [screens/A1.1](screens/A1.1/) |  |
| A1.2 | Just start: a scratch request sends | `--qa=A1.2` | pass | [screens/A1.2](screens/A1.2/) |  |
| A1.3 | New collection: create and open | `--qa=A1.3` | pass | [screens/A1.3](screens/A1.3/) |  |
| A1.4 | New collection: empty name is refused | `--qa=A1.4` | pass | [screens/A1.4](screens/A1.4/) |  |
| A1.5 | Templates picker: every template creates and opens | `--qa=A1.5` | pass | [screens/A1.5](screens/A1.5/) |  |
| A1.6 | Open recent from the welcome screen | `--qa=A1.6` | fixed | [screens/A1.6](screens/A1.6/) | Welcome page could not scroll to the Recent list at 1280x800 (page height measured with 4 cards per row). Fix: fixed column width. Regression: `e2e_tests::sidebar::welcome_scrolls_to_the_recent_list`. |
| A2.1 | Open folder: one collection | `--qa=A2.1` | pass | [screens/A2.1](screens/A2.1/) | Open folder's OS dialog is replaced by opening the path (setup); the dialog itself is in the manual checklist. |
| A2.2 | Open folder: several collections show a chooser | `--qa=A2.2` | pass | [screens/A2.2](screens/A2.2/) |  |
| A2.3 | Open folder: empty folder says so | `--qa=A2.3` | pass | [screens/A2.3](screens/A2.3/) |  |
| A2.4 | Open folder: missing folder shows an error | `--qa=A2.4` | pass | [screens/A2.4](screens/A2.4/) |  |
| A3.1 | Collection tabs: open three, switch, drafts survive, close | `--qa=A3.1` | pass | [screens/A3.1](screens/A3.1/) |  |
| A3.2 | Collection tabs: the + menu | `--qa=A3.2` | fixed | [screens/A3.2](screens/A3.2/) | Escape did not close the collection + menu. Fix: Escape closes it. Regression: `coll_tabs::tests::escape_closes_the_collection_menu`. |
| A3.3 | Collection tabs: restart restores them | `--qa=A3.3` | pass | [screens/A3.3](screens/A3.3/) |  |
| A4.1 | Title bar: environment picker, theme, layout, palette (wide) | `--qa=A4.1` | pass | [screens/A4.1](screens/A4.1/) |  |
| A4.2 | Title bar at a narrow width | `--qa=A4.2` | pass | [screens/A4.2](screens/A4.2/) |  |
| A5.1 | Command palette: filter and run a command | `--qa=A5.1` | pass | [screens/A5.1](screens/A5.1/) |  |
| A5.2 | Shortcuts: send, save, new tab, close tab, next/prev tab | `--qa=A5.2` | pass | [screens/A5.2](screens/A5.2/) |  |
| A6.1 | Theme light/dark and zoom, persisted | `--qa=A6.1` | pass | [screens/A6.1](screens/A6.1/) |  |
| A7.1 | About window | `--qa=A7.1` | pass | [screens/A7.1](screens/A7.1/) | About is an OS menu-bar item: the case dispatches its action, then clicks Close. |
| A7.2 | App settings: every section | `--qa=A7.2` | pass | [screens/A7.2](screens/A7.2/) |  |
| A8.1 | Report a problem: scrubbed preview | `--qa=A8.1` | pass | [screens/A8.1](screens/A8.1/) | Report a problem is an OS menu-bar item: dispatched as its action. |
| A8.2 | Crash banner on the next launch | `--qa=A8.2` | pass | [screens/A8.2](screens/A8.2/) |  |
| B1.1 | Sidebar: new request of every kind | `--qa=B1.1` | pass | [screens/B1.1](screens/B1.1/) |  |
| B1.2 | Sidebar: new folder, nested three deep | `--qa=B1.2` | fixed | [screens/B1.2](screens/B1.2/) | New folder's name field was drawn below the fold in a long sidebar. Fix: scroll the row into view when renaming starts. Regression: `e2e_tests::sidebar::new_folder_scrolls_its_name_field_into_view`. |
| B1.3 | Sidebar: rename a request and a folder | `--qa=B1.3` | pass | [screens/B1.3](screens/B1.3/) |  |
| B1.4 | Sidebar: duplicate and delete | `--qa=B1.4` | fixed | [screens/B1.4](screens/B1.4/) | Context menu opened near the bottom ran off the window (Delete unreachable). Fix: the menu is kept inside the window. Regression: `e2e_tests::sidebar::context_menu_near_the_bottom_stays_in_the_window`. |
| B1.5 | Sidebar: drag to reorder and into a folder | `--qa=B1.5` | pass | [screens/B1.5](screens/B1.5/) |  |
| B1.6 | Sidebar: filter | `--qa=B1.6` | pass | [screens/B1.6](screens/B1.6/) | The filter is fuzzy (letters in order): `oauth` also matches "Digest (MD5, qop=auth)". See decisions. |
| B2.1 | Tabs: open, pin, reorder, close others | `--qa=B2.1` | pass | [screens/B2.1](screens/B2.1/) |  |
| B2.2 | Tabs: unsaved marker, save, save as | `--qa=B2.2` | fixed | [screens/B2.2](screens/B2.2/) | After Save as (or any confirm dialog) the keyboard was dead: ⌘⇧S / ⌘S did nothing until a click. Fix: focus returns to the window. Regression: `e2e_tests::saving::shortcuts_work_after_save_as`. |
| B2.3 | Tabs: closing an unsaved tab asks first | `--qa=B2.3` | pass | [screens/B2.3](screens/B2.3/) |  |
| B3.1 | Session restore after quit: tabs, drafts, collection | `--qa=B3.1` | pass | [screens/B3.1](screens/B3.1/) | Sidebar rows cut by the list edge are scrolled in with the list's own scroll (synthetic wheel events do not reach the virtual list in a live window; the wheel is covered by `e2e_tests::sidebar::wheel_scrolls_the_sidebar`). |
| B4.1 | Collection settings: every tab | `--qa=B4.1` | pass | [screens/B4.1](screens/B4.1/) |  |
| B4.2 | Folder settings | `--qa=B4.2` | pass | [screens/B4.2](screens/B4.2/) |  |
| B5.1 | Request docs (Markdown) | `--qa=B5.1` | pass | [screens/B5.1](screens/B5.1/) |  |
| C1.1 | GET (01 Health) | `--qa=C1.1` | pass | [screens/C1.1](screens/C1.1/) |  |
| C1.2 | POST JSON (02 Echo) | `--qa=C1.2` | pass | [screens/C1.2](screens/C1.2/) |  |
| C1.3 | PUT urlencoded (03 Echo) | `--qa=C1.3` | pass | [screens/C1.3](screens/C1.3/) |  |
| C1.4 | PATCH raw text (04 Echo) | `--qa=C1.4` | pass | [screens/C1.4](screens/C1.4/) |  |
| C1.5 | DELETE (05 Echo) | `--qa=C1.5` | pass | [screens/C1.5](screens/C1.5/) |  |
| C1.6 | OPTIONS (06 Echo) | `--qa=C1.6` | pass | [screens/C1.6](screens/C1.6/) |  |
| C1.7 | HEAD (07 Echo) | `--qa=C1.7` | pass | [screens/C1.7](screens/C1.7/) |  |
| C1.8 | Custom method PURGE (08 Echo) | `--qa=C1.8` | pass | [screens/C1.8](screens/C1.8/) |  |
| C1.9 | Any status code (09, 418) | `--qa=C1.9` | pass | [screens/C1.9](screens/C1.9/) |  |
| C4.6 | Multipart with a file (16 Upload) | `--qa=C4.6` | pass | [screens/C4.6](screens/C4.6/) |  |
| C4.7 | Urlencoded form (17 Form) | `--qa=C4.7` | pass | [screens/C4.7](screens/C4.7/) |  |
| C5.1 | Redirects followed (12) | `--qa=C5.1` | pass | [screens/C5.1](screens/C5.1/) |  |
| C5.2 | Redirects not followed (13) | `--qa=C5.2` | pass | [screens/C5.2](screens/C5.2/) |  |
| C5.3 | Slow response within the timeout (10) | `--qa=C5.3` | pass | [screens/C5.3](screens/C5.3/) |  |
| C5.8 | OpenAPI document (18) | `--qa=C5.8` | pass | [screens/C5.8](screens/C5.8/) |  |
| C1.10 | Method dropdown: every method on a new tab | `--qa=C1.10` | pass | [screens/C1.10](screens/C1.10/) |  |
| C1.11 | Custom method typed in the dropdown | `--qa=C1.11` | pass | [screens/C1.11](screens/C1.11/) |  |
| C1.12 | CRUD chain (02-crud, in order) | `--qa=C1.12` | fixed | [screens/C1.12](screens/C1.12/) | Variables set by scripts (`pm.environment.set`) did not reach the next request: the CRUD and JWT chains failed with "Variables item_id … are not set". Fix: script-set environment/global (and known collection) values are applied after each send. Regression: `e2e_tests::http::http_script_variables_carry_to_the_next_request_passes`, `panels::extract::tests::script_sets_carry_what_scripts_changed`. |
| C2.1 | Params: toggle a row, the URL follows | `--qa=C2.1` | pass | [screens/C2.1](screens/C2.1/) |  |
| C2.2 | Params: typing a query in the URL fills the table | `--qa=C2.2` | pass | [screens/C2.2](screens/C2.2/) |  |
| C2.3 | Params: add a row by typing | `--qa=C2.3` | pass | [screens/C2.3](screens/C2.3/) |  |
| C3.1 | Headers: add, toggle, sent or not | `--qa=C3.1` | pass | [screens/C3.1](screens/C3.1/) |  |
| C3.2 | Headers: presets and auto headers | `--qa=C3.2` | pass | [screens/C3.2](screens/C3.2/) |  |
| C3.3 | Headers: bulk edit | `--qa=C3.3` | pass | [screens/C3.3](screens/C3.3/) |  |
| C4.1 | Body: none | `--qa=C4.1` | pass | [screens/C4.1](screens/C4.1/) |  |
| C4.2 | Body: JSON typed in the editor, beautify | `--qa=C4.2` | pass | [screens/C4.2](screens/C4.2/) |  |
| C4.3 | Body: raw text, XML and HTML | `--qa=C4.3` | pass | [screens/C4.3](screens/C4.3/) |  |
| C4.4 | Body: GraphQL query and variables | `--qa=C4.4` | pass | [screens/C4.4](screens/C4.4/) |  |
| C4.5 | Body: form-data and urlencoded rows typed | `--qa=C4.5` | pass | [screens/C4.5](screens/C4.5/) |  |
| C5.4 | Timeout shorter than the server delay fails | `--qa=C5.4` | pass | [screens/C5.4](screens/C5.4/) |  |
| C5.5 | Redirect setting toggled off | `--qa=C5.5` | pass | [screens/C5.5](screens/C5.5/) |  |
| C5.6 | Cookies set by one request go out with the next | `--qa=C5.6` | pass | [screens/C5.6](screens/C5.6/) |  |
| C6.1 | Find and replace in the body editor | `--qa=C6.1` | pass | [screens/C6.1](screens/C6.1/) |  |
| D1.1 | Inherit from the collection (01 Health) | `--qa=D1.1` | pass | [screens/D1.1](screens/D1.1/) |  |
| D2.1 | Basic: success | `--qa=D2.1` | pass | [screens/D2.1](screens/D2.1/) |  |
| D2.2 | Basic: wrong password | `--qa=D2.2` | pass | [screens/D2.2](screens/D2.2/) |  |
| D2.3 | Bearer: success | `--qa=D2.3` | pass | [screens/D2.3](screens/D2.3/) |  |
| D2.4 | Bearer: missing token | `--qa=D2.4` | pass | [screens/D2.4](screens/D2.4/) |  |
| D2.5 | API key in a header: success | `--qa=D2.5` | pass | [screens/D2.5](screens/D2.5/) |  |
| D2.6 | API key in the query: success | `--qa=D2.6` | pass | [screens/D2.6](screens/D2.6/) |  |
| D3.1 | OAuth2 client credentials (Basic header) | `--qa=D3.1` | pass | [screens/D3.1](screens/D3.1/) |  |
| D3.2 | OAuth2 client credentials (body), write scope | `--qa=D3.2` | pass | [screens/D3.2](screens/D3.2/) |  |
| D3.3 | OAuth2 password grant | `--qa=D3.3` | pass | [screens/D3.3](screens/D3.3/) |  |
| D3.4 | OAuth2 auth code + PKCE by script | `--qa=D3.4` | pass | [screens/D3.4](screens/D3.4/) |  |
| D3.6 | OAuth2: token without the write scope (403) | `--qa=D3.6` | pass | [screens/D3.6](screens/D3.6/) |  |
| D3.7 | OAuth2: wrong client secret (401) | `--qa=D3.7` | pass | [screens/D3.7](screens/D3.7/) |  |
| D5.1 | Digest (MD5, qop=auth) | `--qa=D5.1` | pass | [screens/D5.1](screens/D5.1/) |  |
| D5.2 | JWT signed by Rigel (JWT auth type) | `--qa=D5.2` | pass | [screens/D5.2](screens/D5.2/) |  |
| D5.3 | JWT signed with the wrong secret (401) | `--qa=D5.3` | pass | [screens/D5.3](screens/D5.3/) |  |
| D5.4 | Expired JWT (401) | `--qa=D5.4` | pass | [screens/D5.4](screens/D5.4/) |  |
| D5.5 | AWS Signature V4 | `--qa=D5.5` | pass | [screens/D5.5](screens/D5.5/) |  |
| D5.6 | HMAC signing by script | `--qa=D5.6` | pass | [screens/D5.6](screens/D5.6/) |  |
| D5.7 | HMAC with a bad signature (401) | `--qa=D5.7` | pass | [screens/D5.7](screens/D5.7/) |  |
| D2.7 | Basic typed in the Auth tab: right, wrong, missing | `--qa=D2.7` | pass | [screens/D2.7](screens/D2.7/) |  |
| D2.8 | Bearer typed in the Auth tab: right, wrong, missing | `--qa=D2.8` | pass | [screens/D2.8](screens/D2.8/) |  |
| D2.9 | API key typed in the Auth tab: right, wrong, missing | `--qa=D2.9` | pass | [screens/D2.9](screens/D2.9/) |  |
| D3.8 | JWT login chain: login, use, refresh, use again | `--qa=D3.8` | fixed | [screens/D3.8](screens/D3.8/) | Same root cause as C1.12 (JWT tokens saved by the login script). Regression: as C1.12. |
| D3.9 | Session cookie chain: login, me, logout, refused | `--qa=D3.9` | pass | [screens/D3.9](screens/D3.9/) |  |
| D3.5 | OAuth2 authorization code + PKCE (auth type, refresh token from 14) | `--qa=D3.5` | pass | [screens/D3.5](screens/D3.5/) | Uses the refresh token saved by 14's script (variables live for the session); the browser sign-in is manual. |
| D1.2 | Every auth type can be picked from the menu | `--qa=D1.2` | pass | [screens/D1.2](screens/D1.2/) |  |
| E1.1 | Switch environment: none fails, local works | `--qa=E1.1` | pass | [screens/E1.1](screens/E1.1/) |  |
| E1.2 | Environment editor opens from the title bar | `--qa=E1.2` | pass | [screens/E1.2](screens/E1.2/) |  |
| E2.1 | Unresolved variable is reported before sending | `--qa=E2.1` | pass | [screens/E2.1](screens/E2.1/) |  |
| E2.2 | Resolved value preview under the URL | `--qa=E2.2` | pass | [screens/E2.2](screens/E2.2/) |  |
| E3.1 | Dynamic variables ($guid, $randomInt, $timestamp) | `--qa=E3.1` | pass | [screens/E3.1](screens/E3.1/) |  |
| F1.1 | Response views: Pretty, Tree, Raw, Headers, Cookies, Tests, Timeline | `--qa=F1.1` | pass | [screens/F1.1](screens/F1.1/) |  |
| F1.2 | Status, time and size in the response bar | `--qa=F1.2` | pass | [screens/F1.2](screens/F1.2/) |  |
| F2.1 | Connection refused is shown as an error | `--qa=F2.1` | pass | [screens/F2.1](screens/F2.1/) |  |
| F2.2 | Timeout is shown as an error | `--qa=F2.2` | pass | [screens/F2.2](screens/F2.2/) |  |
| F3.1 | Find in the response | `--qa=F3.1` | pass | [screens/F3.1](screens/F3.1/) |  |
| G1.1 | Pre-request script sets a variable the URL uses | `--qa=G1.1` | pass | [screens/G1.1](screens/G1.1/) |  |
| G1.2 | console.log shows in the Console | `--qa=G1.2` | pass | [screens/G1.2](screens/G1.2/) |  |
| G2.1 | Passing and failing tests in the Tests view | `--qa=G2.1` | pass | [screens/G2.1](screens/G2.1/) |  |
| G2.2 | A script error is reported, the request still runs | `--qa=G2.2` | pass | [screens/G2.2](screens/G2.2/) |  |
| G6.1 | An endless loop is stopped by the sandbox | `--qa=G6.1` | pass | [screens/G6.1](screens/G6.1/) |  |
| G7.1 | Untrusted collection runs no scripts until trusted | `--qa=G7.1` | pass | [screens/G7.1](screens/G7.1/) |  |
| H1.1 | Run one folder: every request passes | `--qa=H1.1` | pass | [screens/H1.1](screens/H1.1/) | The runner opens with ⌥⌘R; the folder is picked by clicking the Folder chip until it shows the folder. See decisions. |
| H1.2 | Run the whole collection | `--qa=H1.2` | pass | [screens/H1.2](screens/H1.2/) |  |
| H1.3 | Iterations: 2 runs every request twice | `--qa=H1.3` | pass | [screens/H1.3](screens/H1.3/) |  |
| H1.4 | Stop on first failure (bail) | `--qa=H1.4` | pass | [screens/H1.4](screens/H1.4/) |  |
| H2.1 | Failures: drill into a failed request, Failed only | `--qa=H2.1` | pass | [screens/H2.1](screens/H2.1/) |  |

## Fixed bugs

Moved from `bugs-open.md` with the test that keeps each fixed.

| Bug | Title | Fix commit | Regression test | Notes |
|---|---|---|---|---|
| BUG-004 | Reordering requests does not stick | 6eabd339 | `ops::tests::reorder_sticks_on_disk_in_the_index_and_in_the_runner` |  |
| BUG-006 | Load test fails when a request needs a token set by another request | 07439df8 | `panels::load::tests::prepare_fills_secrets_and_stops_on_unset_variables`; engine `tests/load.rs` `setup_step_runs_once_per_virtual_user_and_keeps_its_values` | A load run fills secrets and personal values like Send; a setup step provides the token once per virtual user. |
| BUG-007 | Rigel settings cannot be found | fb2095b5 | `e2e_tests::open_folder::the_title_bar_gear_and_the_menu_open_rigel_settings` | Title-bar gear "Rigel settings (⌘,)" and Rigel > Settings…. The tooltip text itself is not readable from a test; the gear's id and the click are. |
| BUG-008 | The menu bar sometimes greys out | fb2095b5 | `e2e_tests::open_folder::focus_returns_to_the_app_when_the_focused_element_is_dropped` | The next render gives focus back to the app view (in the active window). |
| BUG-009 | Crash "cannot call defer_draw during deferred drawing" (GitHub #13) | fb2095b5 | `layer_tests` (nesting-safe `deferred`) | Moved here although not on the brief's list: it was already marked fixed. |
| BUG-010 | Renaming a request or folder does not rename its file | 72aaaac0 | `ops::tests::rename_keeps_load_profiles_and_run_targets_resolving` |  |
| BUG-011 | A file outside the collection cannot be sent | fd2ca994 | `crates/rigel-engine/tests/outside_files.rs` | The allow-list lives in the per-user config dir, not in project local state: deliberate, safer. |
| BUG-012 | ~300 MB memory with a few large responses | 70106824, a52d2417 | `panels::response::large_tests::five_30mb_responses_sent_three_times_stay_under_the_memory_budget` |  |
| BUG-013 | Opening a project (or its parent) shows a chooser | this lane (`open_folder` fix) | `e2e_tests::open_folder::a_project_root_opens_directly_with_all_collections`, `the_parent_of_a_project_opens_the_project`, `a_folder_with_two_projects_shows_the_chooser`; `find::tests::a_project_is_reported_once_not_its_inner_collections` | `find_collections` reports a project once and does not look inside it; when everything found belongs to one project, that project opens. |
| BUG-014 | A db item passes with Run but fails from right-click > Run | 94f44b51 | `exec::tests::a_db_item_passes_through_send_and_the_runner_alike` (also `run_options_get_hubs_for_a_project_with_connections`) | One `Hubs::attach_run` for the editor, Runner panel and Runs window. |
| BUG-018 | Publish on a Kafka message item says the connection is not Redis | 94f44b51 | `panels::protocols::tests::message_item_source_follows_its_scheme` |  |
| BUG-019 | `runOnly` mail filters never match under `rigel run --capture` | bc63f6ad | `crates/rigel-capture/tests/script.rs` `run_only_matches_mail_sent_to_pm_run_email` |  |
| BUG-020 | `allow_hosts` in a load profile is ignored | bc63f6ad | `rigel-engine` `load::safety::allow_hosts_forms` |  |
