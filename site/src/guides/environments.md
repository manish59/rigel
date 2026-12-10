# Work with environments

Read [Environments](../concepts/environments.md) first for the idea. This page is the how-to.

## Add a variable

1. Open the rail's **Environments** section and click **Edit environments…**.
2. Click the add button and type a key, for example `base_url`, and a value.
3. Save.

![The environment editor: a table of keys and values per environment, a secret shown masked, and a missing value flagged](../images/env-editor.png)

Adding, renaming or deleting a key does it **in every environment**, so the keys stay in step.
Renaming first shows you the request files that use the key.

Each variable can have a **description** and can be turned off. A variable is just `key = value`:
there are no choices lists and no multi-value variables.

## Add or duplicate an environment

Create `staging` from `local` with **Duplicate**. You choose how much to copy:

![The Duplicate environment dialog with three options: Keys only, Keys and values, Empty](../images/env-duplicate.png)

| Option | Copies |
|---|---|
| **Keys only** | The keys, with empty values. The source's values show as hints. |
| **Keys and values** | Keys and values. |
| **Empty** | Only the name. |

Secret values and the production marker are **never** copied.

CLI:

```sh
rigel env copy local staging                 # same keys, blank values
rigel env copy local staging --with-values   # copy values too (never secrets)
rigel env copy local staging --empty         # name only
```

## Missing values

Before you send or run, Rigel checks that every `{{name}}` a request uses has a value, and says
so if not: "staging is missing `user`. Fill them or send anyway?"

In CI, make it a gate:

```sh
rigel env check staging --no-keychain
```

It prints the missing names and exits 1 when something is missing. It skips names a script sets
during the run.

## Switch the environment

Use the picker in the title bar. The choice is saved in `rigel-project.toml`, and from the CLI
`rigel run` and `rigel send` use it when you do not pass `-e`:

```sh
rigel env use staging
rigel run . -e prod           # or choose one for a single run
rigel run . --env-var base_url=http://127.0.0.1:5000   # override one value
```

Switching also tests every connection again in the new environment.

## Personal values

Your own database user, a local port: put them in `environments/.local/<env>.toml`. It has the
same format as the shared file, its values replace the shared ones for you only, and git ignores
it.

```toml
# environments/.local/staging.toml
name = "staging"

[[variables]]
key = "db_user"
value = "me"
```

Rigel never writes `.local/` when it saves an environment.

## Mark an environment as production

Set the environment's colour to red (a name that contains `prod` also counts). In a production
environment connections are read-only and anything that writes asks first. In the app the
environment shows a red production badge. See [Security model](../reference/security.md).
