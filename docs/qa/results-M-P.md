# QA results: suites M–P

Last run: 2026-12-05, `OUT=<dir> scripts/qa/run.sh M N O` on macOS (debug build), plus the
cargo suites and scripts listed under P. Screenshots were written outside the repository
(`$OUT/<case>/`), as for the other suites; `scripts/qa/run.sh M N O` makes them again.

## Summary

57 cases: **46 window cases** (`--qa`, suites M, N, O) and 11 cargo/script/manual cases (P, O3, N1.4).

| Result | Count | Cases |
|---|---|---|
| pass | 46 | 40 window cases; P1.1–P1.6 (one script), P3.1, P4.1, P4.2, P4.3, O3.1 |
| fixed | 7 | M1.6, M1.10, M1.17, M1.18, M2.1, M2.3 (window); P4.4 (CLI parity) — 4 distinct bugs, each with a regression test |
| fail | 0 | |
| needs decision | 1 case, 6 items | N1.4 (form editor); see "Decisions needed" |
| manual | 3 cases + 21 checklist items | P2 (Windows laptop), P3.2 (beta.1 → beta.2), O3.2 (PRs in the app); checklists in `cases/M.md` … `cases/P.md` |
| blocked | 0 | |

Every window step clicks, right-clicks or types at the element drawn in the window (see
README). OS file dialogs cannot be driven: the cases hand the path to the code the dialog
result goes to, and the dialogs are in each suite's manual checklist. Git cases use local
bare repositories over `file://` only.

## Bugs fixed

| # | Found by | Bug | Root cause | Fix | Regression test |
|---|---|---|---|---|---|
| 1 | M1.10, M1.18 | Importing a Bruno collection folder failed in the Import dialog; dropping one on the window opened it as an empty collection. | The desktop's folder loader only looked for JSON/YAML files and never called the Bruno importer (the CLI did); the drop handler opened every folder as a collection. | `rigel_import::import_path`, used by the CLI, the Import dialog and the drop handler; a dropped folder with `bruno.json` and no `rigel.toml` is imported. Commit `a22bdd1`. | `panels::import::logic::tests::bruno_folder_is_imported`, `rigel-import` `import_path_resolves_refs_and_reads_folders` |
| 2 | M1.6, M1.18 | An OpenAPI file with relative `$ref`s imported with empty bodies ("relative $ref needs a file path"). | The desktop imported the file's text instead of the file, so references could not be resolved. | Same `import_path`: OpenAPI, WSDL and RAML are imported from the path. Commit `a22bdd1`. | `panels::import::logic::tests::openapi_file_resolves_relative_refs` |
| 3 | M1.17 | After Import (also Export, Code snippet) closed, ⇧⌘I and every other shortcut did nothing until something was clicked. | Keyboard focus stayed on the closed dialog's element. | The host focuses the window when these dialogs close. Commit `cb9e359`. | `e2e_tests::import_export::shortcuts_work_after_an_import` |
| 4 | M2.1, M2.3 | After saving an export, Close and Save were pushed below an 800 px window (the "Saved to" note plus warnings). | The dialog had no scrolling region; the footer was part of the growing column. | The body scrolls; the buttons are a fixed footer. Commit `cb9e359`. | `e2e_tests::import_export::export_buttons_stay_in_view_with_warnings` (fails without the fix) |

## Decisions needed

1. **A Postman environment import makes a new collection** (M1.11). Imported with a collection open it would be more useful as an environment of the open collection (like pasted cURL adds a request). Recommend: with a collection open, add the environment to it (offer "New collection" as the alternative).
2. **OpenAPI form editor (N1 "form edit") is not built.** The spec is edited as text with live diagnostics and the outline; requests come from Import or Test generation. Recommend recording this as a known limitation for beta and deciding whether a form editor is in scope for 1.0.
3. **Compare revisions refuses `HEAD~1`, `HEAD^`** (O2.2): revisions go through the branch-name check (`validate_ref` rejects `~ ^ :`). The field says "branch, tag or commit", so this is consistent, but `HEAD~1` is what people type. Recommend accepting revision expressions for the compare fields (still refusing a leading `-`, resolved with `git rev-parse --verify`), keeping the strict check for branch names.
4. **Import target with no collection open**: the Import dialog writes next to the open collection, or into `~/Documents` when none is open, while the welcome screen's drop / Import Postman / Import cURL write into the app's data folder (`imports/`). Recommend one place (Documents/Rigel, where new collections go) for all of them.
5. **Pull requests in the app are GitHub only** (O3). GitLab, Azure DevOps and Bitbucket exist in the CLI (`rigel git pr`). Recommend stating this in the docs for beta, or wiring the other providers into the panel.
6. **Test generation's "Positive" kind is off by default** (N2.3), so the first preview has only negative tests. Confirm that is intended.

## P: install, update, platforms, CLI

| Case | Title | Automated test | Result | Notes |
|---|---|---|---|---|
| P1.1–P1.6 | `install.sh` from a fake local release | `scripts/ci/test-install.sh`, `scripts/qa/install-variations.sh` | pass (CI script OK; variations 19/19) | No network; HOME and install folders in temp. DMG/MSI/zip/deb/rpm/AppImage opening is manual. |
| P2 | Windows real-laptop checklist | manual | manual | `docs/windows-checklist.md` reviewed and extended (sections 10–13). |
| P3.1 | Signed updates, tamper, wrong key, channels, apply | `rigel-update` `tests/flow.rs`, `tests/apply.rs`; `rigel-cli` `tests/update.rs` | pass | Test keys and wiremock only; the seed file is never read. |
| P3.2 | beta.1 → beta.2 on a real install | manual | manual | Needs two published releases. |
| P4.1 | `rigel run`, reporters, exit codes | `rigel-cli` `tests/e2e_runner.rs` | pass | |
| P4.2 | `rigel send` | `rigel-cli` `tests/send_and_test.rs` | pass | |
| P4.3 | Piping: reader closes the pipe | `rigel-cli` `tests/pipe.rs` (new) | pass | Exit 141, no panic, no crash report (was only unit-tested). |
| P4.4 | Import parity CLI ↔ app | `rigel-import` `import_path_resolves_refs_and_reads_folders`, `rigel-cli` `tests/import_paths.rs` | fixed | Bugs 1–2: the app now imports paths exactly like the CLI. |
| O3.1 | Provider APIs (GitHub, GitLab, Azure, Bitbucket) | `rigel-vcs` provider and `tests/vcs.rs`, `rigel-cli` `e2e_publish_tests` | pass | wiremock; tokens never in errors. |
| O3.2 | Pull requests in the app | manual | manual | GitHub account needed (decision 5). |

`cargo nextest run -p rigel-update -p rigel-cli -p rigel-codegen -p rigel-import -p rigel-vcs`: 685 tests, all pass.

## Window cases (M, N, O)

| Case | Title | Automated test | Result | Screenshots | Notes |
|---|---|---|---|---|---|
| M1.1 | Paste cURL with a collection open: added as requests | `--qa=M1.1` | pass | `M1.1/` |  |
| M1.2 | Paste cURL with no collection: a new collection | `--qa=M1.2` | pass | `M1.2/` |  |
| M1.3 | Import a Postman v2.1 collection file | `--qa=M1.3` | pass | `M1.3/` |  |
| M1.4 | Import a Postman v2.0 collection file | `--qa=M1.4` | pass | `M1.4/` |  |
| M1.5 | Import an OpenAPI 3 YAML file | `--qa=M1.5` | pass | `M1.5/` |  |
| M1.6 | Import an OpenAPI file with a relative $ref | `--qa=M1.6`, `import::logic::tests::openapi_file_resolves_relative_refs`, `rigel-import` `import_path_resolves_refs_and_reads_folders` | fixed | `M1.6/` | The dialog imported the file's text, so relative `$ref`s were not resolved (warning "relative $ref needs a file path", empty body). Fix: `rigel_import::import_path`, shared with the CLI, reads OpenAPI/WSDL/RAML from the file. |
| M1.7 | Import a Swagger 2 JSON file | `--qa=M1.7` | pass | `M1.7/` |  |
| M1.8 | Import a HAR file | `--qa=M1.8` | pass | `M1.8/` |  |
| M1.9 | Import an Insomnia v4 export | `--qa=M1.9` | pass | `M1.9/` |  |
| M1.10 | Import a Bruno collection folder | `--qa=M1.10`, `import::logic::tests::bruno_folder_is_imported` | fixed | `M1.10/` | Choosing a Bruno folder failed in the Import dialog (`load_dir` never called the Bruno importer; the CLI did). Fix: same shared `import_path`. |
| M1.11 | Import a Postman environment file | `--qa=M1.11` | pass | `M1.11/` | Needs decision 1: a Postman environment becomes a new collection. |
| M1.12 | Import a WSDL file (SOAP) | `--qa=M1.12` | pass | `M1.12/` | Preview has 2 folders (service and port). |
| M1.13 | Import a GraphQL schema (SDL) | `--qa=M1.13` | pass | `M1.13/` |  |
| M1.14 | Undetected format: error, then Import as Postman | `--qa=M1.14` | pass | `M1.14/` |  |
| M1.15 | A folder that is already a Rigel collection opens | `--qa=M1.15` | pass | `M1.15/` |  |
| M1.16 | Unreadable paste: error, Import disabled, Cancel | `--qa=M1.16` | pass | `M1.16/` |  |
| M1.17 | Same file twice: a second folder, nothing overwritten | `--qa=M1.17`, `e2e_tests::import_export::shortcuts_work_after_an_import` | fixed | `M1.17/` | After Import closed, ⇧⌘I (and every shortcut) did nothing until a click: focus stayed on the closed dialog. Fix: Import, Export and Code snippet give focus back to the window when they close. |
| M1.18 | Drop a file and a Bruno folder on the welcome window | `--qa=M1.18`, same as M1.6 / M1.10 | fixed | `M1.18/` | Dropping a Bruno folder on the window opened it as an empty collection; dropping a split spec lost the `$ref` body. Fixed by the same change. |
| M1.19 | Import from the sidebar context menu | `--qa=M1.19` | pass | `M1.19/` |  |
| M2.1 | Export Postman v2.1 and import it back | `--qa=M2.1`, `e2e_tests::import_export::export_buttons_stay_in_view_with_warnings` | fixed | `M2.1/` | After saving, the "Saved to" note and warnings pushed Close and Save below the 800 px window. Fix: the dialog body scrolls; the buttons stay fixed at the bottom. |
| M2.2 | Export Insomnia v4: round trip | `--qa=M2.2` | pass | `M2.2/` |  |
| M2.3 | Export a Bruno folder and import it back in the app | `--qa=M2.3`, same as M2.1 | fixed | `M2.3/` | Same clipped buttons with Bruno warnings. |
| M2.4 | Export cURL: keep variables or resolve with an environment | `--qa=M2.4` | pass | `M2.4/` |  |
| M2.5 | Export OpenAPI JSON and YAML: round trip | `--qa=M2.5` | pass | `M2.5/` |  |
| M2.6 | Export HAR: round trip | `--qa=M2.6` | pass | `M2.6/` | HAR carries no request names: compared by count and methods. |
| M2.7 | Export Postman environments: secrets blank, round trip | `--qa=M2.7` | pass | `M2.7/` |  |
| M3.1 | Code snippet: every language | `--qa=M3.1`, `rigel-codegen` `tests/exec.rs` (Ruby, Java, Swift added) | pass | `M3.1/` | Ruby, Java (java.net.http) and Swift snippets now also run against the echo server; Go, PHP, Kotlin, C#, PowerShell are snapshot-checked (no toolchain here). |
| M3.2 | Code snippet follows edits and the environment | `--qa=M3.2` | pass | `M3.2/` |  |
| N1.1 | Spec editor: opens the collection's spec, outline, jump | `--qa=N1.1` | pass | `N1.1/` | N1.4 (form edit) is not built: needs decision 2. |
| N1.2 | Spec editor: live diagnostics, save, reopen | `--qa=N1.2` | pass | `N1.2/` |  |
| N1.3 | Spec editor: switch spec file | `--qa=N1.3` | pass | `N1.3/` |  |
| N2.1 | Lint: problems, severity filter, rule switch, SARIF | `--qa=N2.1` | pass | `N2.1/` |  |
| N2.2 | Spec diff: breaking changes against the previous version | `--qa=N2.2` | pass | `N2.2/` |  |
| N2.3 | Test generation: preview, kinds, write into the collection | `--qa=N2.3` | pass | `N2.3/` | "Positive" tests are off by default. |
| N2.4 | Documentation site: files listed and written | `--qa=N2.4` | pass | `N2.4/` |  |
| N2.5 | Contract: sends are checked against the spec | `--qa=N2.5` | pass | `N2.5/` |  |
| O1.1 | Clone a collection by URL (file://) | `--qa=O1.1` | pass | `O1.1/` |  |
| O1.2 | Git panel: request changes, commit and push | `--qa=O1.2` | pass | `O1.2/` |  |
| O1.3 | Git panel: pull shows the incoming request changes | `--qa=O1.3` | pass | `O1.3/` |  |
| O1.4 | Git panel: create and switch branches | `--qa=O1.4` | pass | `O1.4/` |  |
| O1.5 | Git panel: diverged pull, then rebase | `--qa=O1.5` | pass | `O1.5/` |  |
| O1.6 | Git panel: a folder that is not a repository | `--qa=O1.6` | pass | `O1.6/` | Commit, Pull, Push and branch Create are hidden outside a repository. |
| O2.1 | Review changes: field-level diff, stage, commit | `--qa=O2.1` | pass | `O2.1/` |  |
| O2.2 | Review changes: compare two revisions | `--qa=O2.2` | pass | `O2.2/` | `HEAD~1` is refused: needs decision 3. |
| O2.3 | Merge: per-field conflict resolver, then continue | `--qa=O2.3` | pass | `O2.3/` |  |
| O2.4 | Merge: continue with an open conflict is refused; abort | `--qa=O2.4` | pass | `O2.4/` | Continue is disabled while a conflict is open. |
| N1.4 | Form edit, create requests from spec | none | needs decision | | Not built; decision 2. |
