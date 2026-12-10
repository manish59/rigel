# 0035: The project tree replaces the collection view; two variable words

Date: 2026-12-09. Status: accepted (owner decisions, 2026-12-09). Builds on
[0030](0030-projects-environments-only-and-secret-policy.md) (projects),
[0032](0032-left-navigation-rail.md) (rail) and
[0033](0033-project-first-start-local-default-environment.md) (project-first start).

## Context

Since 0030 the project is the unit people open, share and keep in git, but the desktop
still made them manage "the open collection": a Project | Collection switch in the
sidebar, a prompt for large projects, a strip of open collections in the title bar,
"no collection here" cards, and the word *collection* in menus, toasts and dialogs.
Testers asked what a collection is and why a project needs one before a first request.

Variables had the same problem: values were "run values", "session", "local", "globals"
or "collection variables" depending on the screen, while a tester only needs to know
whether a value comes from the environment or from an earlier step.

## Decision

**One project tree.**

- The sidebar shows one tree: the project, its top-level folders (still
  `collections/<service>/` on disk), then their folders and requests. The view switch, the
  large-project prompt and the open-collection strip are removed.
- Internally the workspace holds every top-level folder; each keeps its own index. The
  *current* folder follows the active tab and switches without reopening, so tabs and
  drafts of every folder stay open together. Session and trust are per project.
- A top-level folder keeps its settings (shared auth, base URL, scripts, variables) behind
  its context menu's **Settings…**; the header ⚙ is **Project settings**.
- An empty project opens on an empty tree with a hint; New request with no folder makes
  `collections/api`; New folder at the project level and each import add one top-level
  folder.
- Runs target the whole project (each top-level folder in turn, one report), a top-level
  folder, a folder or a request.
- The UI says project, folder (service folder where a top-level one must be named) and
  request. *Collection* stays only for the Postman and Insomnia import formats.
- **Files on disk, the CLI and MCP do not change.** Rust type names (`Collection`,
  `WorkspaceIndex`) stay; only the desktop's state and words change.

**Two variable words.** A value comes from the **Environment** or **From earlier steps**.
The variable popup saves to `environment "<env>"` (primary) or "Use until I close Rigel";
hovers name the source and say what a click does ("Click to change", "Click to set a
value"); the Values panel has those two sections; the wizard's "Saves" is "Pass to next
steps"; a run or a new cross test stops on a value nothing gives ("`order_id` is used in
step 2 but nothing gives it a value", with Add to environment / Pick a step to pass it).

## Consequences

- Testers re-trust a project once (trust is recorded for the project root, which covers
  every folder) and find their tabs per project rather than per collection.
- `settings.toml` drops `open_collections`, `active_collection`, `ask_large_workspace` and
  `projects[].view`; it gains `open_project` (no compatibility code before 1.0).
- Opening a project with many folders stays within the budgets of `docs/perf`: indexing is
  parallel and off the UI thread; switching folders is a pointer swap.
- `rigel-workspace` gained `WorkspaceIndex::empty` for a project with no folder yet.
