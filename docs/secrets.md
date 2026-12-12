# External secrets

Rigel can resolve secret variables at run time from a secret manager, locally, with no
server. A collection file holds only a *reference*; the value is fetched when you run and
never written to disk.

## Reference syntax

A variable is resolved only when it is marked `secret = true` **and** its whole value is
a reference. Any other variable is literal, even if it looks like a reference.

```toml
[[variables]]
key = "db_password"
value = "vault://secret/data/app#db_password"
secret = true
```

| Reference | Provider |
|---|---|
| `vault://<api path>[?namespace=ns]#<field>` | HashiCorp Vault (KV v1 and v2) |
| `aws-sm://<secret id or ARN>[?region=r&profile=p]#<json key>` | AWS Secrets Manager |
| `azure-kv://<vault>/<secret>[/<version>]#<json key>` | Azure Key Vault |
| `gcp-sm://projects/<p>/secrets/<s>[/versions/<v>]#<json key>` | GCP Secret Manager |
| `keychain://<service>/<account>` | OS keychain |
| `env://<NAME>` | process environment |

`#key` picks a field out of a JSON secret (a dotted path such as `db.password` also
works). Without it the whole secret text is used. For Vault the path is the API path, so
KV v2 is `vault://secret/data/app#password` and KV v1 is `vault://kv/app#password`.

## Provider setup

All settings come from the standard environment variables, so existing tooling and CI
secrets work unchanged.

**Vault.** `VAULT_ADDR` (required). Auth is the first that applies: `VAULT_TOKEN`; the
token in `~/.vault-token`; AppRole (`VAULT_ROLE_ID` + `VAULT_SECRET_ID`, mount
`VAULT_APPROLE_MOUNT`, default `approle`); Kubernetes (`VAULT_K8S_ROLE`, JWT from
`VAULT_K8S_JWT_PATH`, default `/var/run/secrets/kubernetes.io/serviceaccount/token`,
mount `VAULT_K8S_MOUNT`). `VAULT_NAMESPACE` sets `X-Vault-Namespace` (override per
reference with `?namespace=`). `VAULT_CACERT` points at a PEM CA for a private Vault.

**AWS Secrets Manager.** Credentials from `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY`
(`AWS_SESSION_TOKEN`), or the shared credentials file profile (`?profile=` or
`AWS_PROFILE`). Region from `?region=` or `AWS_REGION`. Requests are SigV4-signed.
Static keys only; role assumption and SSO are not supported (export temporary credentials).

**Azure Key Vault.** Client credentials: `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`,
`AZURE_CLIENT_SECRET`; or a ready token in `AZURE_ACCESS_TOKEN`. `AZURE_AUTHORITY_HOST`
overrides the login host. `<vault>` is the vault name or a full host name.

**GCP Secret Manager.** A service-account key via `GOOGLE_APPLICATION_CREDENTIALS`
(JWT-bearer exchange, scope `cloud-platform`), or a ready token in `GCP_ACCESS_TOKEN`
(for example `gcloud auth print-access-token`). The version defaults to `latest`.

**Project secrets vault.** Secret variables and connection passwords you enter in the app, or
save with `rigel secrets set NAME [--env ENV] [--project DIR]` (value on stdin or a hidden prompt,
never on the command line), live in one AES-256-GCM encrypted file per project (ADR 0037) under
one master key kept by the OS (one keychain item, DPAPI on Windows). `rigel secrets delete`
removes one. Lookup order: variables, vault (environment), vault (project), `RIGEL_SECRET_<NAME>`.
If the vault cannot be opened (copied from another machine, changed), Rigel says so and writes
nothing; `rigel secrets reset [--project DIR]` (or `--all` when the key is gone: every project
and the GitHub sign-in; `--yes` skips the question) keeps the old file aside
(`<id>.vault.unreadable-<time>`) and you re-enter the secrets. In Windows `cmd.exe`,
`echo value | rigel secrets set` adds a trailing space; use PowerShell (`"value" | rigel secrets set NAME`).

**Keychain / env.** `keychain://` reads an entry you created with your OS keychain;
`env://` reads the variable from the process environment.

**Emulators and self-hosted endpoints.** Library users can override each provider's
endpoint (`VaultConfig::addr`, `AwsConfig::endpoint`, `AzureConfig::vault_endpoint` and
`authority`, `GcpConfig::endpoint`) in `rigel_secrets::Config`; the CLI reads the
variables above.

## CLI

```sh
rigel secrets get 'vault://secret/data/app#db_password'          # masked
rigel secrets get 'vault://secret/data/app#db_password' --reveal  # prints on a terminal only
rigel secrets check ./my-collection --env staging                 # every reference resolves?
rigel run ./my-collection --env staging                           # resolves, then runs
```

`check` exits non-zero when any reference fails and prints the reference and reason, never
the value. With `--json`, `get` reports only `resolved` and `length`.

## Behavior and security notes

- Resolution happens once per run, before the first request; each distinct reference is
  fetched once and cached in memory for 5 minutes. Nothing is written to disk.
- A failure aborts the run before any request is sent. The message names the variable and
  the reference plus an HTTP status or provider error code; response bodies are never
  echoed, so a value cannot leak through an error.
- Resolved values are registered for masking: `rigel run` masks them (including URL-,
  JSON- and percent-encoded forms) in the console output, JSON/JUnit/Markdown/HTML reports
  and run history; MCP output masks `RunRuntime::secrets`, which includes them.
- Secrets shorter than 4 characters are not masked (the shared redactor's floor).
- Prefer short-lived credentials (AppRole/Kubernetes auth, workload identity) over static
  tokens in CI. Do not put credentials in the collection, only references.
- Resolved values do exist in memory and are sent on the wire where your requests use
  them; scripts can read them via `rigel.variables`.

## For UI integrations

`rigel_engine::is_reference(value)` tells whether a variable value is a reference, and
`rigel_secrets::Reference::parse(value)?.scheme.provider()` gives a display name
("Vault", "AWS Secrets Manager", ...) for a "from Vault" badge on secret variables in the
environment editor. The editor should show the reference text (it is not secret) and never
fetch on render.
