# Projects and environments

Rigel keeps every value a request needs in **environments**. A **project** groups the
collections that test one app, so they share those environments and their connections
(databases, messaging, storage, observability). Decision record: ADR 0030.

## The layout

```text
shop/                       # the project
  rigel-project.toml        # name, id, the selected environment
  environments/
    local.toml              # shared, committed to git
    staging.toml
    .local/                 # personal values, git-ignored
      staging.toml
  connections/
    databases/app.toml
    messaging/orders.toml
  collections/
    orders/rigel.toml ...
    billing/rigel.toml ...
```

`rigel-project.toml`:

```toml
name = "Shop"
id = "4b0c2a4e-…"           # random; scopes the keychain entries of this project
environment = "local"       # used by `rigel run`, `rigel send`, `rigel export` and MCP without -e
```

`rigel new` (the example and the starter templates; `--template empty` stays a bare
collection), `rigel import` and a Postman export imported with `--into` create the project
file for you. The `.gitignore` gets `.rigel/` and `environments/.local/`.

A collection folder that has its own `environments/` (or its own `databases/`, `messaging/`,
`storage/`, `observability/`, `kafka/`) keeps using them even inside a project, so turning a
folder into a project moves nothing.

### Collections without a project file

A collection with no `rigel-project.toml` above it (at most 8 folders up, never past a `.git`
folder's parent) is its own project, exactly as in beta.1: its own `environments/`, its own
connection folders, and `[[variables]]` in `rigel.toml` still work and are still saved. Nothing
selects an environment for it; pass `-e`.

## Where a `{{name}}` comes from

Three layers, the first that has the name wins:

1. **Run values**: what scripts set during a run (`pm.environment.set`,
   `pm.collectionVariables.set`, `pm.globals.set`, `pm.variables.set`, extract rules), and
   `--global-var name=value`. They last for the run and are never written to disk.
2. **Data**: the current row of `-d data.csv` / `data.json`.
3. **Environment**: the selected environment (or `-e name`), with its `.local/` overlay, and
   `--env-var name=value` on top.

Legacy `[[variables]]` in a collection's `rigel.toml` are read as defaults below the
environment, so old collections resolve as before.

`pm.environment.get`, `pm.collectionVariables.get` and `pm.globals.get` all use this lookup;
their `set`, `unset` and `clear` change run values only. `--global-var` is kept for old
scripts and is deprecated: use `--env-var`.

## Personal values

`environments/.local/staging.toml` has the same format as `environments/staging.toml`. Its
values replace the shared ones for you only (your own database user, a local port). Rigel never
writes it when it saves an environment, and git ignores it.

```toml
name = "staging"

[[variables]]
key = "db_user"
value = "me"
```

Secrets do not belong in either file: mark the variable `secret = true` with an empty value and
keep the value in the OS keychain (desktop) or `RIGEL_SECRET_<NAME>` (CI).

## Commands

```sh
rigel env list                       # * marks the selected environment
rigel env use staging                # select it (written to rigel-project.toml)
rigel env copy staging qa            # new environment with the same keys, blank values
rigel env copy staging qa --with-values   # copy values too (never secrets)
rigel env copy staging qa --empty         # name only
rigel env check                      # every {{name}} the requests use has a value?
rigel env check staging --no-keychain     # exit 1 and the missing names when not
```

`rigel env copy` never copies secret values and never copies the production marker (a red
color): the copy is a normal environment until you mark it.

`rigel env check` looks at every collection of the project (or the one collection you point at)
and skips names a script or extract rule sets during the run.

## Moving collection variables into environments

```sh
rigel migrate variables --dry-run    # what would change; writes nothing
rigel migrate variables              # this collection, or every collection of a project
```

Each environment gets the keys it lacks (its own value wins); with no environment, a `local`
one is created. Secret values move in the keychain to each environment that received the key.
The `[[variables]]` blocks are removed from `rigel.toml` and the rest of the file is left as it
was. A collection that is in no project becomes one, with `local` (or the first environment
that is not production) selected, so a run without `-e` sees the same values as before.
Running it again does nothing.

Imports do the same on the way in: Postman, Insomnia, OpenAPI, RAML and GraphQL collection
variables and Postman globals go into every imported environment.

## Keychain scope

Secrets are stored per project id. A secret saved before projects existed (under the old
per-folder scope) is still found and copied to the project scope on first use, so nothing
needs to be entered again.
