# 0033: Project-first start and a `local` default environment

Date: 2026-12-09. Status: accepted (owner, 2026-12-09). Builds on
[0030](0030-projects-environments-only-and-secret-policy.md) (a project is one app, one git
repository) and [0032](0032-left-navigation-rail.md) (project switcher in the title bar).

## Context

After 0030 every collection lives in a project, but the ways in still started from a
collection: the welcome screen offered "New collection", "Open folder", and separate Postman
and cURL imports that each wrote a fresh folder under `~/Documents/Rigel`. Opening a folder
of collections showed a chooser where one collection could be opened on its own, which then
failed with "not in a project". A new project's `local` environment was empty, so the first
request had nowhere to point.

## Decision

- **Welcome screen.** New project…, Open project…, Clone from git…, Import… (Postman,
  Insomnia, Bruno, OpenAPI, HAR, cURL), Recent projects, and one small "Just try a request"
  (the scratch request, level 0). File menu, command palette and the project switcher offer
  the same New project… and Open project….
- **New project** asks for a name, a folder, what to start from (empty or a template) and the
  **base URL** of the app (default `http://localhost:3000`; a template's own mock address
  when one is picked). It writes `<folder>/<name>/` with `rigel-project.toml`, the
  `local` environment and a first collection under `collections/`.
- **Imports always land in a project.** With a project open, an import goes straight into
  its `collections/<name>/`. Without one, the dialog asks: a new project (name and folder)
  or an existing one (a recent project, or a folder picked; a folder that is not a project
  becomes one, its files kept). The same rule holds for the Import window, a dropped file,
  cURL from the clipboard and a Postman file found in a cloned repository. `rigel import
  <file> <project root>` lands in the project's `collections/`; `rigel import <file>
  <new dir>` keeps its old meaning (the folder is the collection and becomes a project).
- **Opening a folder that is not a project** asks "Make this a project?". One click writes
  `rigel-project.toml` and the default environment (nothing moved) and continues opening;
  Cancel opens nothing. A folder whose collections are each in their own project still shows
  the chooser.
- **Default environment.** Every new project (New project, `rigel new`, an import, "Make
  this a project") starts with `environments/local.toml`: named `local`, green, not
  production, selected, holding `base_url`: the form's value, an imported base-URL-like
  variable (`base_url`, `baseUrl`, `apiUrl`, `host`, …) when the import has one, else
  `http://localhost:3000`. It is not created when the project already has environments; an
  import's own `local` made only for collection variables then folds its keys into the
  existing environments instead. Secret values are never written (0030).

## Consequences

There is one way in for every entry point, and the first request of a new project already
has `{{base_url}}` to point at. The welcome screen lost its separate Postman, cURL and
template cards (all are in New project… and Import…). Recent projects are remembered
separately from recent collections (`recent_projects` in the app settings).
