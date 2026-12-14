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

Every collection is in a project: there is one layout. `rigel new <dir>` outside a project makes
`<dir>` the project and puts the collection in `<dir>/collections/<name>/`; inside a project it
adds the collection and merges the template's environments into the project's (missing keys
and environments are added, the project's values win) and its connections into
`connections/`. `rigel new project [DIR]` makes a folder a project without a collection.
`rigel import` and a Postman export imported with `--into` create the project file too. The
`.gitignore` gets `.rigel/` and `environments/.local/`.

Environments are read only from the project's `environments/` and connections only from its
`connections/<family>/`. A folder with a `rigel.toml` and no `rigel-project.toml` in it or above
it is not opened: the CLI says `not in a Rigel project; run rigel new project` and the desktop
app offers "Create project here".

## Where a `{{name}}` comes from

Three layers, the first that has the name wins:

1. **Run values**: what scripts set during a run (`rigel.environment.set`, `rigel.variables.set`,
   extract rules, and the `rigel.collectionVariables` / `rigel.globals` aliases). They last for the
   run and are never written to disk.
2. **Data**: the current row of `-d data.csv` / `data.json`.
3. **Environment**: the selected environment (or `-e name`), with its `.local/` overlay, and
   `--env-var name=value` on top.

There are no collection variables and no globals. `rigel.environment.get`,
`pm.collectionVariables.get` and `pm.globals.get` all use this lookup; their `set`, `unset` and
`clear` change run values only. The last two exist so Postman scripts that use them still run;
unlike in Postman, what they set is not saved.

The desktop app uses two words for these (ADR 0035): **Environment** (layer 3) and **From
earlier steps** (layer 1: what a step or script passes to the next steps, or a value you typed
with "Use until I close Rigel"); the data row shows as **Test data**. Hovering a `{{name}}`
names its source and what a click does ("Click to change", "Click to set a value"); a run or a
new cross test stops on a value nothing gives ("`order_id` is used in step 2 but nothing gives
it a value"), with Add to environment and Pick a step to pass it.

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
keep the value in the project's encrypted secrets vault (desktop, or `rigel secrets set`) or `RIGEL_SECRET_<NAME>` (CI).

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

## Imports

Postman, Insomnia, OpenAPI, RAML and GraphQL collection variables and Postman globals go into
every imported environment (an environment's own value wins).

## Secrets scope

Secrets are stored per project id (`id` in `rigel-project.toml`), per environment, in one
encrypted vault file per project (ADR 0037): macOS `~/Library/Application Support/Rigel/secrets`,
Windows `%LOCALAPPDATA%\Rigel\secrets`, Linux `$XDG_DATA_HOME/rigel/secrets`. One OS keychain item
(service `Rigel Safe Storage`, account `Rigel`; DPAPI on Windows) holds the master key, so macOS asks at most once per
session. Scripts write secrets with `rigel secrets set NAME --env local --project DIR < value`.
Secrets saved by older builds are not migrated: enter them once again. The old per-secret
keychain items (service `dev.rigel.Rigel`) can be deleted in Keychain Access; keep the item
named `Rigel Safe Storage`, which is the master key. If Rigel says it can't decrypt a project's
saved secrets it changes nothing; `rigel secrets reset` sets the file aside so you can re-enter
them.
