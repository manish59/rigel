# Environments

**What it is.** An environment is a named set of values: `local`, `staging`, `prod`. It is the
**only** place variables live. A request writes `{{base_url}}`; the selected environment says
what that is.

![The Environments section: local, prod and staging, with the selected one ticked and an Edit environments button](../images/env-picker-sidebar.png)

## On disk

```text
shop/
  environments/
    local.toml               # shared, committed to git
    staging.toml
    .local/
      staging.toml           # your personal values, git-ignored
```

```toml
# environments/staging.toml
name = "staging"
# color = "red"              # red (or a name containing "prod") marks production

[[variables]]
key = "base_url"
value = "https://staging.shop.example"

[[variables]]
key = "db_password"
value = ""                   # secret: the value is not in the file
secret = true
```

Keep the **same keys in every environment**; the values differ.

## Create and switch

**App:** the rail's Environments item lists them. **Edit environments…** opens the editor.
The picker in the title bar switches the active one. See
[Work with environments](../guides/environments.md).

**CLI:**

```sh
rigel env list                       # * marks the selected environment
rigel env use staging                # select it (saved in rigel-project.toml)
rigel env copy staging qa            # same keys, blank values
rigel env check                      # does every {{name}} have a value?
```

## Production

Mark an environment as production with a red colour. Rigel then treats it carefully:
connections are read-only, and anything that writes asks first. Copying an environment never
copies the production marker.

## Host aliases

An environment may also map host names to addresses for Rigel's own connections. See
[Host aliases](../guides/host-aliases.md).
