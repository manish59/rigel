# Task: projects, environments-only variables, secret policy, in-app git removal (ADR 0030)

Read `docs/decisions/0030-projects-environments-only-and-secret-policy.md` first. It is the
contract. If something in it cannot work as written, **stop and report**; do not change it.

Three lanes. Order (owner, 2026-12-05): lane 1 now, lane 3 after lane 1 merges. **Lane 2
(secret policy, hook, in-app git removal) is deferred** and runs later.
Line numbers below are from main at 97817ca and will drift; search by name.

Shared rules for every lane:
- Nothing that loads today may stop loading. Old layouts (a collection with its own
  `environments/`, `databases/`, `[[variables]]` in `rigel.toml`) keep working unchanged in the
  CLI, the desktop and MCP.
- No new dependencies except where a lane allows one.
- Quality gates from `CLAUDE.md`. Also `cargo clippy --target x86_64-pc-windows-msvc` if it is
  installed (Windows clippy has failed before on unix-only test imports: gate them).
- Remove old build output when done (`CLAUDE.md` rule).
- Update `docs/features.toml` rows you change and the docs listed in your lane.

---

## Lane 1: project format and environments (model, engine, CLI, import, templates)

### You own
- `crates/rigel-model` (new `project.rs`; `fs.rs`; `lib.rs` for `Environment`, `CollectionMeta`)
- `crates/rigel-engine` (`single.rs` `initial_scopes`, `runner.rs` scopes and `merge_vars`,
  `matrix.rs`, `codefirst.rs`)
- `crates/rigel-script` (`prelude.js`, `python/prelude.py`, `lib.rs` `VariableScopes`)
- `crates/rigel-hubs`, `crates/rigel-db/src/config.rs`, `crates/rigel-model/src/connection.rs`
  (connection folder lookup only)
- `crates/rigel-secrets` (project-id scope with fallback)
- `crates/rigel-import` (variables and globals into environments)
- `crates/rigel-cli` except `cmd_git.rs`/`vcs.rs` (lane 2) and `cmd_scan.rs`/`cmd_secrets.rs`
  (lane 2)
- `crates/rigel-mcp` (`build_scopes`)
- `crates/rigel-workspace` (`find.rs`, `scaffold.rs`, templates embedding)
- `templates/`, `examples/`, `testenv/collection/` scripts, `docs/templates.md`,
  `docs/tutorials/`, `docs/environments.md` (new)

### Build
1. **Project file.** `rigel_model::project`: `ProjectMeta { name, id, environment: Option<String>, secrets: SecretsCfg { patterns: Vec<String> } }`,
   `PROJECT_FILE = "rigel-project.toml"`, `find_project(start: &Path) -> Option<PathBuf>`
   (walk up, at most 8 levels, stop at a `.git` boundary's parent), `load_project`,
   `save_project`, `create_project(root, name)` (random `id`, `environments/local.toml`,
   `.gitignore` with `.rigel/` and `environments/.local/`). A `Project { root, meta, environments, collections: Vec<PathBuf> }`
   view. No project file → `Project::implicit(collection_root)`: the collection is its own
   project (its own `environments/` and connection folders, id = today's path-hash scope).
2. **Where environments and connections come from.** One function,
   `rigel_model::project::context_for(collection_root) -> ProjectContext { env_dir, connections_root, id, ... }`.
   Every loader that today joins `environments` / `databases` / `messaging` / `storage` /
   `observability` onto the collection root uses it instead: `fs::load_collection`,
   `rigel-db config`, `connection.rs Family::dir`/`load_in`, `rigel-hubs build_hubs*`,
   `rigel-integrations` config paths (`crates/rigel-integrations/src/config.rs:22-26` — you may
   edit those constants' callers only). In a project, connections live under
   `<project>/connections/<family>/`.
3. **Personal values.** `environments/.local/<env>.toml` overlays its environment (same
   format), is never written by save, and is git-ignored.
4. **Variables.** Lookup is run values → data → environment. Keep `CollectionMeta.variables`
   (serde read) but `skip_serializing`; when present, its enabled values act as the lowest
   layer (legacy defaults). Globals: no longer filled from anywhere except the CLI's
   `--global-var`, which now writes run values (keep the flag, document it as deprecated).
   `pm.collectionVariables.*`, `pm.globals.*`, `pm.environment.*` (and Python equivalents,
   legacy `postman.*`): `get` uses the normal lookup, `set`/`unset`/`clear` act on run values.
   `VariableScopes` may keep its fields internally; the user-visible model is three layers.
5. **Migration.** `rigel_model::project::migrate_collection_variables(root) -> MigrationReport`:
   every environment gets the keys it lacks (environment wins), secret values are moved in the
   keychain (`rigel-secrets`), `[[variables]]` removed from `rigel.toml`. A collection with no
   environment gets `local`. CLI `rigel migrate variables [<dir>] [--dry-run]`.
6. **Environment operations** (pure functions in `rigel-model`, used by the CLI now and the
   desktop in lane 3): `copy_environment(src, name, CopyMode::{KeysOnly, WithValues, Empty})`
   (secrets never copied; `production` never copied), `add_key_everywhere`,
   `rename_key_everywhere` (returns the request files whose `{{old}}` would change, and a
   function to apply it), `delete_key_everywhere`, `missing_values(env, used: &BTreeSet<String>)`.
   Also `used_variables(collection)` if not already present. CLI: `rigel env copy`,
   `rigel env check` (exit 1 when values are missing), `rigel env list`.
7. **Selected environment persisted** in `rigel-project.toml` (`environment = "staging"`).
   `rigel run`/`send` without `-e` use it.
8. **Keychain scope.** `rigel_secrets::scope_for_project(&ProjectMeta)` = `id`. Reads try the
   project scope, then the old `scope_for_root` path-hash scope, and copy a hit over.
9. **Importers.** Postman/Insomnia/OpenAPI/RAML/GraphQL/bulk: collection variables and globals
   go into every created environment (environment value wins); no environment → `local`.
   `postman_bulk` creates a project (`rigel-project.toml`, shared `environments/`, collections
   under `collections/`). Exporters keep reading legacy `meta.variables` when present and
   otherwise export the selected environment.
10. **Templates and scaffold.** Every starter becomes a project with no `[[variables]]` in
    `rigel.toml`; its scripts use `pm.environment`. `scaffold` creates projects. Starter tests
    and testenv suites must still pass.

### Tests (at least)
- Old layout (collection with `environments/`, `databases/`, `[[variables]]`) loads, runs and
  resolves exactly as before (golden test against a fixture copied from beta.1).
- Project layout: two collections share `environments/` and `connections/databases/`.
- `find_project` bounds; implicit project when absent.
- Migration: conflict (environment wins), secrets moved, idempotent, dry run writes nothing.
- Copy modes; secrets and production never copied; key add/rename/delete across environments.
- Script compatibility: `pm.collectionVariables.set` then `get` in the next request of a run;
  nothing written to disk.
- Keychain fallback from path-hash scope (with `MemoryStore`).
- `rigel env check` exit codes.

---

## Lane 2: secret policy, pre-commit hook, in-app git removal

### You own
- `crates/rigel-secretscan`
- `crates/rigel-model/src/lib.rs` **only** a new `Auth::secret_fields(&self)` helper returning
  the secret field roles per scheme, and `crates/rigel-model/src/secret_policy.rs` (new). Coordinate:
  lane 1 also edits `rigel-model`; touch nothing else there.
- `crates/rigel-cli/src/cmd_scan.rs`, `cmd_secrets.rs`, `cmd_git.rs`, `vcs.rs`, and the
  `rigel hook` subcommand wiring in `main.rs` (only the lines that add/remove subcommands)
- `crates/rigel-vcs`
- Desktop: `panels/git/`, `panels/vcs/`, `panels/github/`, `e2e_tests/vcs.rs`, and the lines in
  `app.rs`, `palette.rs`, `welcome.rs`, `new_collection.rs`, `chrome.rs`,
  `panels/import/logic.rs`, `panels/runs/model.rs` that reference them
- Desktop: request auth editors and header editor under `panels/request/` (secret capture),
  `panels/safety/` (scan view)

### Build
1. **Classifier.** `rigel_secretscan::classify(input: &ClassifyInput) -> Class` with
   `ClassifyInput { role: FieldRole, key: Option<&str>, value: &str, production: bool }`,
   `FieldRole::{AuthSecret, ConnectionSecret, CredentialHeader, Variable, Url, Body, Other}`,
   `Class::{Secret(Reason), Ask(Reason), Plain}`. Layers 1–4 and the "never secret" list exactly
   as ADR 0030. Project patterns from `rigel-project.toml` `[secrets] patterns` (accept them as
   an argument; lane 1 owns parsing). Must stay fast: < 20 µs per typical value (bench it).
2. **Credential header names** and **key-name rules** in `secret_policy.rs` (pure, shared by
   desktop, CLI and the exporter's `sanitize.rs` later).
3. **Save guard.** `rigel_model::secret_policy::check_request(&Request) -> Vec<Leak>` and
   `check_environment(&Environment, production) -> Vec<Leak>`; lane 1 will call them from
   `fs` save paths after merge (leave a note in your report). Layer 1/2 literals → `Leak`.
4. **Desktop capture.** In every auth scheme editor and the header editor: a literal typed or
   pasted into a layer-1 field is stored in the keychain and the field becomes `{{name}}`
   (suggested name from collection + field, editable inline), the variable created as secret in
   every environment (use today's env ops; lane 3 will switch to the new ones). Layer 2–4 hits
   in URL, query, body and variables show the "Store in keychain?" prompt (Yes preselected;
   automatic in production).
5. **Hook.** `rigel hook install [<dir>]` writes `.git/hooks/pre-commit` (or chains: if a hook
   exists, keep it and call it first) running `rigel secrets scan --staged`. When `rigel` is
   missing, the hook prints the install command and exits 0. `rigel hook uninstall`.
   `rigel secrets scan --staged` scans the index content (not the working tree), blocks on
   layers 1–3 (exit 1), warns on 4. Works on Windows (Git for Windows runs `sh` hooks).
6. **Remove in-app git.** Delete `panels/git`, `panels/vcs`, `panels/github` (including the
   GitHub token store; migrate nothing, but delete its keychain entry on first run), their
   palette commands, menu items, welcome actions and tests; drop `rigel git` CLI commands.
   Keep in `rigel-vcs` only what remains used (read-only branch and commit for the title bar
   and run history); delete the rest. Title bar shows the branch read-only.
7. **Docs.** `SECURITY.md` threat model (secret policy, hook), `docs/secrets.md` (new, user
   guide), README git section.

### Tests (at least)
- Classifier table tests for every row of the ADR examples, every auth scheme's secret fields,
  credential headers, placeholders and references never secret, production behaviour.
- Hook: install into a temp repo, chain an existing hook, staged secret blocks, unstaged secret
  does not, missing `rigel` lets the commit through. `#[cfg(unix)]` where it shells to `sh`,
  with the imports gated too.
- Desktop: pasting a bearer token stores it in `MemoryStore` and the saved `.req.toml` holds
  `{{name}}` only.
- The build has no reference left to the removed panels (`cargo check -p rigel-desktop`).

---

## Lane 3 (after lane 1 merges): desktop project and environment screens

### You own
- `apps/rigel-desktop/src/ws_view.rs`, `ws_export.rs`, `bulk_import.rs`, `open_ui.rs`,
  `coll_tabs.rs`, `welcome.rs` (project parts), `model.rs` settings,
  `app.rs` open path and `scopes()`, `chrome.rs` environment picker, `varpop.rs`,
  `panels/env/`, `panels/coll_settings/` Variables tab, `panels/extract.rs`,
  `panels/runner/`, `panels/runs/exec.rs`, `panels/database/carry.rs`, `demo.rs`, `qa/`

### Build
1. Rename user-visible "Workspace" to "Project" everywhere listed in the code map (keep trust
   wording as is). Settings migrate `workspaces` → `projects` silently.
2. Opening a folder: inside a project → open the project; a folder of collections without one
   → "Make this a project" (writes `rigel-project.toml`, moves nothing).
3. Environment picker switches the whole project; selection saved in `rigel-project.toml`.
   "No environment" removed.
4. Environment editor: one grid, keys × environments; Globals and Collection scopes removed;
   Duplicate dialog with the three modes, hints, production tick; key add/rename/delete across
   environments with the request preview for rename; red empty cells; pre-run missing-values
   prompt.
5. Legacy collections: a banner "Move collection variables into environments" calling lane 1's
   migration.
6. Collection settings → Variables tab removed. Extract and "Set as variable" write run values
   or the environment (no Collection/Global choice).
7. Desktop runner and Runs fill secrets from the keychain like Send does (closes WF-02's
   keychain gap for these paths).
8. Screenshots for `docs/` via the `ui-audit` skill; fix what it finds at Medium or above.

### Tests (at least)
- Opening the beta.1 demo collection works unchanged; migration banner shows and migrates.
- Project with two collections: one picker switch changes both.
- Duplicate modes and key sync in the editor model.
- Missing-values prompt before send and run.

---

## Lane 4 (after lane 3 merges): remove the compatibility code

Owner, 2026-12-05: no full version has been released, so Rigel keeps one layout and no
compatibility code. Delete, do not hide:
- `CollectionMeta.variables` (and every struct literal, fixture and test that sets it), the
  legacy-defaults layer in `initial_scopes`/runner/matrix/codefirst/MCP/hubs, `keeps_legacy_variables`,
  the save-side fold, `fold_legacy_variables`.
- `migrate_collection_variables`, `MigrationReport`, `rigel_secrets::move_migrated_secrets`,
  `rigel migrate variables`, and their tests and docs.
- `Project::implicit` and the "collection is its own project" path: no `rigel-project.toml` → the
  CLI fails with "not in a Rigel project; run `rigel new project`", the desktop offers "Create
  project here". Connections and environments are looked up only at the project root.
- The keychain path-hash fallback (`FallbackStore` old scope, `legacy_scope`, `scope_for_root`
  users).
- The globals scope as a stored concept: `--global-var` is removed (use `--env-var` or run
  values); `pm.globals` / `pm.collectionVariables` stay only as aliases for imported Postman
  scripts, writing run values.
- `examples/` and `testenv/collection/` become projects; the beta.1 golden test
  (`crates/rigel-cli/tests/compat_beta1.rs`) is deleted.
- Desktop places lane 3 lists as still reading legacy variables.
Docs: `docs/environments.md` drops the migration and legacy sections.
