# Keep secrets safe

A secret is a password, token or key. Rigel never writes secret values to your project files, so
you can commit the project safely.

## Add a secret

**In the app.** In **Edit environments…**, tick **secret** on a variable and type the value. The
value goes into the project's encrypted vault and shows masked everywhere. The environment file
keeps only the name:

```toml
[[variables]]
key = "api_key"
value = ""
secret = true
```

![A secret variable in the environment editor: the value is masked](../images/secrets-editor.png)

**From the CLI.** Type the value on standard input or at a hidden prompt (never on the command
line):

```sh
rigel secrets set API_KEY --env local --project .        # prompts for the value
echo "demo-key" | rigel secrets set API_KEY --env local   # from a script (PowerShell: "demo-key" | rigel secrets set API_KEY)
rigel secrets delete API_KEY --env local
```

In Windows `cmd.exe`, `echo value |` adds a trailing space. Use PowerShell.

## Where the value is kept

One AES-256-GCM encrypted file per project, opened by one master key that your operating system
keeps (the macOS Keychain, or DPAPI on Windows). macOS asks for the keychain password at
most once per session. Moving the project folder keeps its secrets.

| System | Vault folder |
|---|---|
| macOS | `~/Library/Application Support/Rigel/secrets` |
| Windows | `%LOCALAPPDATA%\Rigel\secrets` |
| Linux | `$XDG_DATA_HOME/rigel/secrets` |

If Rigel cannot open a vault (copied from another machine, or changed) it says so and changes
nothing. `rigel secrets reset` sets the old file aside so you can enter the secrets again.

## CI

Set `RIGEL_SECRET_<NAME>`, the variable name in capitals:

```sh
RIGEL_SECRET_API_KEY=demo-key rigel run . -e local --trust
```

Lookup order: run variables, the vault for the environment, the vault for the project, then
`RIGEL_SECRET_<NAME>`.

## Connection passwords

A connection file names its secret with a `*_var` key:

```toml
password_var = "SHOP_DB_PASSWORD"
```

Add `SHOP_DB_PASSWORD` to your environments as a secret. A literal password in a connection file
is refused.

## Secret managers

A secret variable can instead hold a reference. The value is fetched when you run and is never
written to disk:

```toml
[[variables]]
key = "db_password"
value = "vault://secret/data/app#db_password"
secret = true
```

| Reference | Provider |
|---|---|
| `vault://<path>#<field>` | HashiCorp Vault |
| `aws-sm://<secret id>#<json key>` | AWS Secrets Manager |
| `azure-kv://<vault>/<secret>#<json key>` | Azure Key Vault |
| `gcp-sm://projects/<p>/secrets/<s>#<json key>` | GCP Secret Manager |
| `keychain://<service>/<account>` | OS keychain |
| `env://<NAME>` | Process environment |

Check them without running anything:

```sh
rigel secrets check ./shop --env staging
```

Provider settings come from the usual environment variables (`VAULT_ADDR`, `AWS_REGION` and so
on); see the [secrets reference](https://github.com/manish59/rigel/blob/main/docs/secrets.md).

## What Rigel does with secrets

- Resolved values are masked in console output, reports, run history and agent output.
- A failed lookup stops the run before any request is sent, and the message never shows the value.
- `rigel scan secrets .` looks for credentials that were committed by mistake.

> A token pasted directly into an Authorization field is still saved in the request file. Use a
> secret variable and write `{{token}}`.
