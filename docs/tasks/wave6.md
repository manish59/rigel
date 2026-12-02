# Wave 6: GUI panels, integration, GitHub, secrets, templating

Thirteen parallel lanes. Each lane runs in its own git worktree, owns the files listed and
nothing else. Common rules are in `/CLAUDE.md`. GUI lanes also follow `docs/desktop.md`.

## Rules for every lane

- **Owned files only.** "Add-only" means you may append lines (a `pub mod`, a list entry,
  a palette `Cmd`, an action and its key binding, a match arm) but must not rewrite
  existing lines. The lead resolves the resulting merge conflicts.
- **Shared registration points** (add-only for any GUI lane that needs them):
  `apps/rigel-desktop/src/panels/mod.rs`, `panels/request/mod.rs`,
  `panels/response/mod.rs`, `src/palette.rs` (`COMMANDS`), `src/actions.rs`,
  `src/widgets/mod.rs`, `crates/*/src/lib.rs` (`pub mod`), `crates/rigel-cli/src/main.rs`
  (one subcommand or flag plus its dispatch line).
- **Tool windows** (env editor, git, GitHub, runner, history, console, import, export,
  codegen) open from a palette command and render as a modal sheet or a right-side drawer
  over the main layout. Add one `Option<Entity<YourView>>` field and one render hook to
  `AppView` only if you cannot avoid it, add-only, and keep it to a few lines.
- **gpui 0.2.2 / gpui-component 0.5.1** (pinned). Colors from `theme::pal(cx)`, sizes
  from `theme::s(px)`, icon buttons via `ui::icon_btn`. Never hard-code colors.
- **Logic out of the view.** Put behaviour in a plain struct or in `rigel-app-core`-style
  pure functions and unit-test it there. Views stay thin. Every lane adds tests.
- **Performance:** no blocking I/O on the UI thread (use `exec::runtime()` or
  `cx.background_spawn`), no cloning of response bodies (they are `Bytes`/`Arc`).
- **Dependencies:** none new unless your lane says so. Allowed additions are added to the
  root `[workspace.dependencies]` (add-only) and referenced with `.workspace = true`.
- **Gates before you report:** `cargo fmt --all`,
  `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.
  Iterate with `-p <crate>`; run the full gates once at the end.
- **Commit** in your worktree branch (`area: summary`, imperative), then report: files
  changed, tests added (count), gates output (last lines), known gaps, and any contract you
  believe is wrong (do not change a contract yourself).

## Contracts that cross lanes

**C1. Single-request engine API (lane 1 owns).** New `crates/rigel-engine/src/single.rs`:

```rust
/// Options for sending one request outside a collection run.
pub struct SendOptions { /* environment, environment_overrides, globals,
    collection_overrides, base_dir, allow_outside_files, script_limits,
    interactive, run_scripts: bool, network: Option<NetworkSettings> */ }

/// Everything one send produced.
pub struct SendOutcome {
    pub response: Option<FullResponse>,   // status, status_text, headers (ordered),
                                          // body: bytes::Bytes, time_ms, size, timings
    pub result: RequestResult,            // existing type: tests, console, error
    pub visualizer: Option<Visualizer>,   // pm.visualizer.set output, if any
    pub variables: VariableScopes,        // scopes after scripts ran
}

/// Send `request` (may be an unsaved draft) at `path` inside `collection`, running
/// inherited auth and collection/folder/request scripts exactly as the runner does.
pub async fn send_one(http: &HttpClient, engines: &Engines, collection: &Collection,
    path: &str, request: &Request, opts: &SendOptions) -> anyhow::Result<SendOutcome>;
```

`Runner::run` must reuse the same per-request code path (no duplicated pipeline).
Desktop `exec.rs` switches to `send_one`; `exec::Resp` gains
`pub tests: Vec<rigel_script::TestResult>`, `pub console: Vec<rigel_script::ConsoleLine>`,
`pub visualizer: Option<..>`. Lanes 5 and 11 build their views against **slices of the
existing types** (`&[TestResult]`, `&[ConsoleLine]`) and expose a `set_*` method; the lead
wires `Resp` into them after merge.

**C2. Editor widget (lane 4 owns).** `apps/rigel-desktop/src/widgets/editor.rs`: a gpui
view over `rigel_app_core::editor::Document` with `CodeEditor::new(text, lang, cx)`,
`text()`, `set_text()`, an `Edited` event, find/replace, beautify, zoom. Lane 5 uses
gpui-component's multi-line `Input` for now; the lead swaps it to `CodeEditor` after merge.

**C3. Templating hook (lane 13 owns).** New `crates/rigel-engine/src/template.rs`.
`vars::interpolate` gets **one** call into it for `{{ … }}` content that is not a plain
variable name (`name`, `a.b`, `$dynamic`). Lookup order: variable → dynamic var →
expression. Lane 1 must not edit `vars.rs`.

**C4. Secret store (lane 7 owns).** New crate `crates/rigel-secrets`:
`trait SecretStore { fn get(&self, key: &SecretKey) -> Result<Option<String>>; fn set(..);
fn delete(..); }`, `KeychainStore` (OS keychain), `MemoryStore` (tests), and
`SecretKey { scope: collection id or root-path hash, environment: Option<String>,
name: String }`. Lanes 6 and 9 code against the trait with `MemoryStore` in tests.

**C5. GitHub token (lane 9 owns).** `rigel_vcs::github_auth` adds device-flow sign-in and a
`TokenStore` trait (`load`/`save`/`clear`). `github::resolve_token()` keeps working as the
fallback (env, then `gh auth token`). Lane 8 uses `resolve_token()` until lane 9 merges.

**C6. Publish policy (lane 8 owns).** `rigel_model::CollectionMeta` gains
`#[serde(default, skip_serializing_if = "GitSettings::is_default")] pub git: GitSettings`
with `publish: PublishPolicy` (`pr` | `direct` | `ask`, default `ask`) and
`base: Option<String>`. Lane 8 is the only lane that edits `rigel-model`.

---

## Lane 1: Integration fixes + single-request API

Owns: `crates/rigel-engine/src/{single.rs,runner.rs,http.rs,lib.rs}`,
`crates/rigel-cli/src/main.rs` (the `import` and `ws` paths only),
`apps/rigel-desktop/src/exec.rs`, plus the `send` call site in `app.rs` (minimal edit).

1. Implement **C1**. Refactor `runner.rs` so the run loop calls the same per-request
   function. Scripts now run on Send in the desktop app.
2. `runner.rs`: call `HttpClient::set_network` from the collection/request network settings.
3. `rigel import`: use `OpenApiImporter::import_file` for files (relative `$ref`s) and
   accept a Bruno **directory**.
4. Surface `visualizer` in `RequestResult`/`SendOutcome` (and in the CLI JSON reporter).
5. `rigel ws --file`: load a saved `*.ws.toml`.
Tests: wiremock tests for `send_one` (pre-request script sets a header, test script result,
inherited folder auth, visualizer), runner/single parity, OpenAPI with relative `$ref`,
Bruno directory import, ws file loading. Update `docs/desktop.md` "Real vs placeholder".

## Lane 2: Auth panel

Owns: `apps/rigel-desktop/src/panels/request/auth.rs` (+ `auth/` submodules).
A type picker (Inherit, None, every `rigel_model::Auth` variant) and one form per scheme,
with secret fields masked (reveal toggle), `{{var}}` highlighting in fields, and an
**inherit preview** ("Inherited from folder X: Bearer") computed by walking ancestors.
Switching type keeps the previous scheme's values in memory until the tab closes.
OAuth 2.0: a "Get new token" button that calls the engine flow off the UI thread and shows
token/expiry. Tests: inherit resolution, form ↔ model round-trip for every variant.

## Lane 3: Headers, Settings and Docs panels

Owns: `panels/request/{headers,settings,docs}.rs` (+ submodules).
Headers: key/value table like Params (enable toggle, bulk edit via
`rigel_app_core::state::bulk`, description), plus a read-only **auto-headers preview**
from `rigel_app_core::state::headers` (User-Agent, Content-Type, Content-Length, Host…).
Settings: every `RequestSettings` and `NetworkSettings` field (timeouts, redirects, TLS,
proxy, HTTP version, client cert via `widgets::file_pick`). Docs: markdown edit + rendered
preview (headings, lists, code, links; no new dependency, a small renderer is fine).
Tests: model round-trips, auto-header computation, markdown renderer.

## Lane 4: Body panel + editor widget

Owns: `panels/request/body.rs` (+ `body/`), `src/widgets/editor*.rs`.
Implement **C2** on `rigel_app_core::editor` (rope, highlight, fold, find/replace,
beautify). Body modes: none, raw (JSON/XML/HTML/Text/JS with syntax highlight), form
urlencoded and multipart tables (file parts via `widgets::file_pick`), binary file,
GraphQL (query + variables). Beautify, find/replace/replace-all, editor zoom (shares the
app zoom setting). Must stay smooth on a 10 MB body (virtualized lines).
Tests: mode switching keeps data, multipart file planning, editor buffer ops, large body.

## Lane 5: Scripts panel + Tests results view

Owns: `panels/request/scripts.rs` (+ `scripts/`), `panels/response/tests.rs`.
Scripts: Pre-request and Post-response tabs, JS editor (gpui-component `Input` multi-line
for now, see C2), **`pm.*` autocomplete** from a static list of the API surface that
`rigel-script`'s prelude exposes (`pm.environment.set`, `pm.test`, `pm.expect`,
`pm.response.json`, `pm.sendRequest`, `require` libraries…), snippets sidebar
("Status is 200", "Set env var from JSON"…). Tests view: pass/fail/skip counts, filter,
per-test error message, takes `&[TestResult]` (C1). Tests: completion provider, snippet
insertion, counts/filter.

## Lane 6: Environments and variables

Owns: `apps/rigel-desktop/src/panels/env/**`; add-only hooks in `request_bar.rs` (hover)
and the `send` path (prod confirmation).
Editor for globals, collection variables and environments: table with enabled, name,
value, secret flag, description; **bulk edit**; create/rename/duplicate/delete
environments; **color per environment** (stored in the environment file; prod = red bar
across the window and a confirm dialog before Send); **environment diff** (two envs side
by side, added/removed/changed); **"where is this variable used"** (scan the collection's
URLs, headers, bodies, auth, scripts; click to open); **hover `{{var}}`** shows value
and scope; unresolved in red. Secret values go through **C4** (`MemoryStore` in tests).
Tests: diff, usages scan, bulk parse, scope resolution. If the env color needs a model
field, report it (lane 8 owns model edits; the lead will add it).

## Lane 7: OS keychain secrets

Owns: new `crates/rigel-secrets/**`; add-only in root `Cargo.toml`.
Allowed new dependency: `keyring` (v3, platform-native features: apple-native,
windows-native, linux-native / sync-secret-service). Implement **C4**, plus
`resolve_secrets(store, scope, env, &mut VarMap)` that fills blank `secret` variables,
and `migrate_from_session(..)` if secrets live in the workspace session today (read
`rigel-workspace/src/session.rs`; do not edit it, expose a function the lead can call).
Keychain service name `dev.rigel.Rigel`. Tests use `MemoryStore`; one `#[ignore]` test
exercises the real keychain. Update `deny.toml` only if `keyring` needs a license entry
(report it).

## Lane 8: Git panel + Publish flow

Owns: `apps/rigel-desktop/src/panels/git/**`, new `crates/rigel-vcs/src/publish.rs`,
add-only in `rigel-vcs/src/lib.rs`, and **C6** in `rigel-model`.
Git panel: current branch + switch/create, changed requests as a **request-level diff**
(reuse `rigel_vcs::diff`), commit with message, pull (show incoming request diff), push,
open PR. **Publish** (Cmd+S stays local save): policy from `[git] publish`.
`direct` commits and pushes to base; `pr` creates `rigel/<user>/<summary>`, commits,
pushes, opens a PR whose body has the request-level diff; protected base → falls back to
`pr`; `ask` prompts. **Commit message generated** from the request diff
("Add POST Create user; update GET List users URL"). Never commit drafts or secret values.
Token: `github::resolve_token()` (C5). Tests: message generation, policy decision incl.
protected-branch fallback (mock GitHub with wiremock), branch naming, secret exclusion
(temp git repos).

## Lane 9: GitHub sign-in, repo browser, collection location

Owns: new `crates/rigel-vcs/src/github_auth.rs`, `apps/rigel-desktop/src/panels/github/**`,
add-only in `rigel-vcs/src/lib.rs`.
OAuth **device flow** (user code + verification URL, poll with interval/slow_down,
expiry), `TokenStore` (C5) with a keychain-backed impl behind the C4 trait shape
(define a small local trait if lane 7 has not merged; the lead unifies). Client id read
from `RIGEL_GITHUB_CLIENT_ID` with a documented default placeholder. Repo browser:
search/list repos, clone (existing `rigel-vcs` clone). When creating a workspace from
GitHub, ask **"in the API's own repo (folder, default `rigel/`)" or "a dedicated
collections repo"** and remember the choice in the workspace. Tests: device flow against
wiremock (pending, slow_down, success, expired, denied), location choice logic.

## Lane 10: GitHub Action + markdown reporter

Owns: `integrations/github-action/**`, new `crates/rigel-cli/src/report_md.rs`, add-only
in `rigel-cli/src/main.rs` (reporter name `markdown`).
Markdown reporter: summary table, failures with test messages, timing; GitHub-flavoured,
size-capped (GitHub's 1 MiB step-summary limit). Composite action `action.yml`: install
the `rigel` release binary for the runner OS (version input, checksum verified), run a
collection, write JUnit + markdown to `$GITHUB_STEP_SUMMARY`, optionally create/update a
single PR comment (marker comment, `GITHUB_TOKEN`), fail the job on test failure (input
to override). README with usage; an example workflow under
`integrations/github-action/examples/`. Tests: reporter snapshot tests, size cap;
`actionlint`-clean if available locally (no network).

## Lane 11: Runner UI, History, Console

Owns: `apps/rigel-desktop/src/panels/{runner,history,console}/**`.
Runner: pick collection/folder, environment, iterations, data file (CSV/JSON via
`file_pick`), delay, bail; run off the UI thread via `Runner::run` with `on_result`
streaming into the view; live progress, per-request rows, filter failed, export JUnit/JSON.
History: list sent requests (from `rigel_app_core::state::history`), search, group by day,
reopen in a tab, clear. Console: log lines (`&[ConsoleLine]`, C1) plus request/response
lines, level filter, search, clear, copy. Tests: run view-model state machine, history
grouping/search, console filtering.

## Lane 12: Import/Export, Codegen, response Preview

Owns: `apps/rigel-desktop/src/panels/{import,export,codegen}/**`,
`panels/response/preview.rs`.
Import dialog: drop a file/folder, paste cURL or raw text (auto-detect format with the
existing `rigel-import` importers), import from a GitHub URL (via `rigel-vcs` clone);
preview of what will be created; target folder. Export: Postman v2.1 and HAR, save via file
dialog. Codegen: language picker over all `rigel-codegen` targets, live snippet for the
active draft, copy. Preview: images (png/jpeg/gif/webp/svg) via gpui `img`; HTML as
readable text (headings/paragraphs/links, scripts stripped) plus "Open in browser"
(writes a temp file). Tests: format detection, export round-trip, preview content-type
routing and HTML text extraction.

## Lane 13: Jinja-style templating

Owns: new `crates/rigel-engine/src/template.rs` (+ `template/`), the single hook in
`crates/rigel-engine/src/vars.rs` (C3), `crates/rigel-app-core/src/state/variables.rs`
(span classification only), new `docs/templating.md`.
Allowed new dependency: `minijinja` (default-features off, enable only what you need).
`{{name}}` and `{{a.b}}` stay variable lookups; `$guid`-style dynamics unchanged; anything
else is a minijinja expression; `{% for %}`/`{% if %}` blocks work in bodies. Helpers:
`random.int(a,b)`, `random.digits(n)`, `random.choice(list)`, `random.uuid()`,
`random.string(n)`, `faker.name/email/first_name/last_name/address/phone/company`
(small built-in word lists, no faker crate), `now()` with `|format("%Y-%m-%d")`,
`seq()` (per-run counter), `|base64`, `|sha256`. **Sandbox:** no filesystem, env or
network; fuel/loop limits; output capped by the existing interpolation budget.
**Seed:** `TemplateCtx { seed: Option<u64> }` makes output reproducible.
**Trace:** `interpolate_traced(..) -> (String, Vec<Generated>)` so callers can record
generated values in history and expose them to scripts (`pm.variables`); wiring that is
the lead's job. **Preview:** `preview(text, vars, ctx) -> Result<String, TemplateError>`
with a position for errors. app-core: classify spans as Variable / Expression / Unresolved
/ Error. Tests: compatibility (every existing `vars` test still passes), example
`{{ "PLE" ~ random.int(1,9) ~ random.digits(6) }}` matches `^PLE\d{7}$`, seeded
determinism, sandbox limits, loop in body, error positions.
