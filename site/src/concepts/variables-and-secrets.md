# Variables and secrets

## Variables

A `{{name}}` can appear in URLs, headers, bodies, auth fields and connection files. Rigel looks
it up in three layers; the first one that has the name wins:

1. **Run values (earlier steps).** What a script set during the run (`rigel.environment.set`,
   `rigel.variables.set`) or an `[[extract]]` rule saved. They last for the run and are never
   written to disk, so a token never ends up in git.
2. **Test data.** The current row of a CSV or JSON data file (`rigel run -d data.csv`).
3. **Environment.** The selected environment, with your personal `.local/` values on top.

There are no collection variables and no globals. (Postman scripts that use
`pm.collectionVariables` or `pm.globals` still run: they read the same lookup.)

Hover a `{{name}}` in the app to see its source. If a run or a test needs a value nothing
gives, Rigel stops and says so ("`order_id` is used in step 2 but nothing gives it a value")
and offers to add it to the environment or to pick a step that sets it.

Check from the terminal:

```sh
rigel env check staging
```

## Secrets

A secret is a variable marked `secret = true`. Its **value is never written to a file**. The
environment file keeps the name and an empty value:

```toml
[[variables]]
key = "api_key"
value = ""
secret = true
```

The value lives in one of these places:

1. The project's **encrypted vault**: one AES-256-GCM file per project, opened with one master
   key that the operating system keychain keeps. You enter values in the app, or use
   `rigel secrets set`.
2. `RIGEL_SECRET_<NAME>`, an environment variable. This is what CI uses.

Secrets are masked in the app, in reports and in agent output.

References to a secret manager also work (`vault://…`, `aws-sm://…`, `azure-kv://…`,
`gcp-sm://…`, `keychain://…`, `env://…`). See [Keep secrets safe](../guides/secrets.md).

> **A rule to remember:** never paste a token directly into an Authorization field. Put it in a
> secret variable and write `{{token}}`. A token typed straight into an auth field is saved in
> the request file.
