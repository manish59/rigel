# 0028: Secret sources per environment, team secrets in the repo, and a local audit log

Date: 2026-12-05. Status: **deferred** (2026-12-05, owner decision: keep the product simple; no secret sync, push or credential export for now; revisit after 1.0). Amends the "Secrets never enter the
repo" point of [0019](0019-git-native-team-mode.md): **plaintext** secrets still never enter
the repo; age-encrypted team secrets may, when a team turns them on and admin policy allows it.
Keeps the credential rules of [0022](0022-reusable-connections.md) and
[0027](0027-connections-default-values-and-environment-overrides.md) (files hold names, never
values).

## Context

Connections and requests reference secrets by name (`password_var = "ORDERS_DB_PASSWORD"`).
Today a name resolves from secret variables, then the OS keychain (per collection and
environment, then collection-wide), then `RIGEL_SECRET_<NAME>`
(`crates/rigel-secrets`, ADR 0027). External references (`vault://`, `aws-sm://`,
`azure-kv://`, `gcp-sm://`) exist in `rigel-secrets` with an in-memory TTL cache, but they are
per-value, typed by hand, and authenticate only from environment variables, a service-account
key or `~/.vault-token`.

That leaves three gaps that block real teams:

1. **Every person types every secret into their own keychain.** Companies already keep
   secrets in Vault/OpenBao or a cloud secret manager and want "dev comes from here, prod from
   there", configured once for the team, with each person signing in as themselves.
2. **Small teams have no secret manager.** They share `.env` files in chat. They have a
   GitHub organization and want something that works with just that.
3. **Nobody can see who touched production.** Security teams ask for an audit trail of
   secret access and production writes, forwarded to their SIEM, and for a way to enforce
   "prod secrets come from Vault" on managed laptops.

The team server (which had an audit chain and SIEM sinks) is paused (ADR 0019), so all of this
has to work on the desktop and in the CLI, with the git host and the company's existing
identity systems as the shared layer.

## Decision

### 1. One secret source per environment

Each environment picks one **secret source** in Collection settings → Secrets:

| Source | Id | Sign-in it reuses |
|---|---|---|
| This computer (OS keychain) | `keychain` | none (today's behaviour, the default) |
| Team secrets in the repo (GitHub) | `team` | the Rigel key in the keychain (section 2) |
| Vault / OpenBao | `vault` | `VAULT_TOKEN`, `~/.vault-token` written by `vault login` (OIDC, LDAP, ...), AppRole/Kubernetes/JWT in CI |
| AWS Secrets Manager | `aws` | env keys, shared profiles, **SSO profiles** (`aws sso login`) |
| Azure Key Vault | `azure` | client credentials, `AZURE_ACCESS_TOKEN`, **`az login`** (Entra) |
| GCP Secret Manager | `gcp` | service-account key, `GCP_ACCESS_TOKEN`, **ADC** (`gcloud auth application-default login`) |

The choice is stored **in the environment file** (committed) as *where* to look, never a
value:

```toml
# environments/prod.toml
[secrets]
source = "aws"
region = "eu-west-1"
profile = "prod"                 # optional; a profile name, never keys

[secrets.map]                    # name used by connections/requests -> key in the source
ORDERS_DB_PASSWORD = "prod/orders#password"   # secret id + optional JSON field
STRIPE_KEY = "prod/stripe#secret_key"
```

- Per source, the non-secret settings are: Vault `address`, `namespace`, `mount`; AWS
  `region`, `profile`; Azure `vault`; GCP `project`. A map value is the key inside that
  source (the same body syntax as today's references, so `vault`'s `secret/data/app#pw`
  and `gcp`'s `secrets/s/versions/3` keep working). A name absent from the map is looked
  up under the same name in the source (`ORDERS_DB_PASSWORD` -> secret `ORDERS_DB_PASSWORD`).
- **Names stay the interface.** Connections and requests keep `*_var = "ORDERS_DB_PASSWORD"`
  and `{{ORDERS_DB_PASSWORD}}`; switching an environment's source changes nothing else.
- **Resolution order** for a name in an environment with a source other than `keychain`:
  run-time secret variables set by scripts, then the source. The keychain and
  `RIGEL_SECRET_<NAME>` fall-backs apply only when admin policy does not restrict the
  environment (section 5); the desktop marks a value that came from a fall-back. Environments
  with `source = "keychain"` (or no `[secrets]` table) resolve exactly as today.
- **Memory only.** Values are fetched at run time, kept in the resolver's in-memory cache for
  the app session with a TTL (default 5 minutes, existing `DEFAULT_TTL`), and never written to
  disk, logs, run history, reports or the audit log. "Forget fetched secrets" clears the cache.
- **Test.** Each map row has a Test button (and "Test all"); the CLI has
  `rigel secrets test --env prod`. A test fetches the value, discards it and shows ✓ or one
  of a fixed set of errors, each with the source, key and what to do:
  - *not signed in*: "You're not signed in to AWS (profile `prod`). Sign in"
  - *sign-in expired*: same, "your session expired"
  - *no permission*: "You don't have access to `prod/orders` in AWS Secrets Manager: ask your
    admin for read access (secretsmanager:GetSecretValue)."
  - *not found*: "`prod/orders` doesn't exist in AWS Secrets Manager (eu-west-1)."
  - *field missing*: "`prod/orders` has no field `password` (fields: user, host)."
    (field names only, never values)
  - *unreachable*: host, and the network error.
  Providers map HTTP status and error codes to these (401 -> not signed in, 403 -> no
  permission, 404 -> not found, ...); the mapping is unit-tested per provider.
- **Sign in** reuses the provider's own login, never a Rigel account. The button runs the
  provider CLI with fixed arguments (no shell, arguments built from validated profile/vault
  names) and waits, with Cancel: `vault login -method=oidc` (address from the environment),
  `aws sso login --profile <p>`, `az login`, `gcloud auth application-default login`. If the
  CLI is missing it shows the command to run and a link to install it. After sign-in Rigel
  reads the provider's standard credential stores; new readers in `rigel-secrets` (no new
  dependencies): AWS SSO via `aws configure export-credentials --profile <p>` (covers SSO and
  `credential_process`), Azure via `az account get-access-token --resource
  https://vault.azure.net`, GCP ADC `authorized_user` refresh natively (other ADC types via
  `gcloud auth application-default print-access-token`).
- **Same resolution in desktop and CLI.** `rigel run --env prod` reads the same `[secrets]`
  table. In CI each provider authenticates through its standard environment: Vault
  `VAULT_TOKEN`/AppRole/JWT (GitHub Actions OIDC), AWS via
  `aws-actions/configure-aws-credentials` env keys, Azure via `azure/login`, GCP via
  `google-github-actions/auth`, team secrets via `RIGEL_SECRETS_KEY` (section 2).
- **Trust.** The `[secrets]` table comes from a possibly untrusted collection. It can only
  choose among these providers, with names validated (profile, vault, project: `[A-Za-z0-9._-]`,
  Vault address `https://` or loopback `http://`). A source address, like any other network
  setting in a collection, is subject to the existing collection-trust prompt before first
  use; Rigel never sends a credential to an address the user has not trusted.

### 2. Team secrets in the repo (GitHub)

For teams without a secret manager. Turned on per collection in Collection settings → Secrets
→ "Team secrets in this repo"; an environment then picks source `team`.

**Files** (committed):

```
secrets/
  access.toml        # who can decrypt which environment (public keys only)
  dev.age            # ASCII-armored age file: all secrets of `dev`
  prod.age
  requests/alice-prod.toml   # a pending access request (section "Flows")
```

```toml
# secrets/access.toml
version = 1

[github]
host = "github.com"          # or a GHES host; API at https://<host>/api/v3
org = "acme"

[[recipient]]
id = "github:alice"
key = "ssh-ed25519 AAAAC3Nz... rigel:alice"
fingerprint = "SHA256:3fV..."
added_by = "github:bob"
added = "2026-12-05"

[[recipient]]
id = "ci:deploy"             # a CI key, not a person
key = "age1qyqs..."
fingerprint = "age1qyqs...(full)"
added_by = "github:bob"
added = "2026-12-05"

[env.dev]
members = ["@acme/backend", "ci:deploy"]   # GitHub team, or recipient ids

[env.prod]
members = ["github:alice", "github:bob"]
approvers = ["@acme/platform"]             # optional: who may grant prod access
```

**Encryption.** Each `<env>.age` is one [age](https://age-encryption.org) file: the payload
is encrypted once with a random file key and the file key is wrapped once per recipient
(age's envelope). Recipients are `ssh-ed25519` (people) or X25519 `age1...` (CI). The payload
is a small TOML document `{ NAME = { value, updated_by, updated_at } }`; secret **names** are
inside the encryption too. Every write uses a fresh file key. Decryption is in memory only;
the plaintext is never written to disk (no temp files) and lives in the same TTL cache.

**Keys.**
- *Rigel key (default):* on "Turn on" or "Request access" Rigel generates an ed25519 key
  (existing `ed25519-dalek`), stores the private half in the OS keychain
  (service `dev.rigel.Rigel.team-key`, account = GitHub host + login), and uploads the public
  half to the user's GitHub account as an **SSH signing key** (`POST /user/ssh_signing_keys`,
  title "Rigel team secrets"), not an authentication key, so it grants no git or SSH access.
  The upload uses the user's existing GitHub login (Rigel's GitHub token store, else `gh`);
  if the token lacks `write:ssh_signing_key`, Rigel asks to re-authorize (device flow with
  that scope, or `gh auth refresh -s write:ssh_signing_key`). The private key is encoded to
  OpenSSH format in memory for age's `ssh` identity parser (hand-written encoder, tested
  against `ssh-keygen` output fixtures).
- *Existing SSH key (option):* the user picks an `ssh-ed25519` key already on their GitHub
  account (`/users/<login>/keys`) and its private file (read-only, passphrase asked by Rigel,
  never stored). RSA keys are refused (keep the recipient set to one modern type).
- *CI key:* `rigel secrets team add-ci deploy --env dev` prints an age identity once
  (`AGE-SECRET-KEY-1...`) to store as the CI secret `RIGEL_SECRETS_KEY`; the public half is
  added as recipient `ci:deploy` to the chosen environments only.

**Flows** (desktop and `rigel secrets team ...`):
- *Turn on:* creates `secrets/access.toml` with the current user as recipient of the chosen
  environments, `.gitattributes` `secrets/*.age binary`, and empty `<env>.age` files. The
  commit goes through the normal "Propose change" path (ADR 0019).
- *Add / remove member:* any current recipient of the environment. Adding shows the
  member's key fingerprint as fetched from `GET /users/<login>/ssh_signing_keys` and asks the
  adder to confirm it (out of band, e.g. in chat) before re-encrypting.
- *Request access:* from a teammate's clone without access, "Request access to prod" writes
  `secrets/requests/<login>-<env>.toml` (login, key, fingerprint, reason) and proposes it as a
  pull request with their GitHub login.
- *Approve:* a recipient of that environment (and, when `approvers` is set, a member of an
  approver team, checked live) sees pending requests, Rigel re-checks the fingerprint against
  the requester's GitHub signing keys, re-encrypts, deletes the request file and proposes the
  change. The repo's CODEOWNERS/branch protection on `secrets/` is the enforceable gate;
  Rigel suggests adding one for `secrets/prod.age` and `secrets/access.toml`.
- *Edit secret:* decrypt, change in memory, re-encrypt once for all current recipients.
- *Remove member:* re-encrypt without them, then list every secret in that environment
  as "rotate these: they may have copied them", with a per-secret "mark rotated" checkbox.
- *Concurrent edits:* when a pull or merge leaves `<env>.age` in conflict, Rigel decrypts
  base, ours and theirs in memory, merges by key (different keys: both kept; same key changed
  on both sides: the user picks, shown with `updated_by`/`updated_at`, values masked until
  revealed), re-encrypts and marks the conflict resolved. `access.toml` conflicts are plain
  TOML merges with the union of recipients flagged for review.
- *Team membership:* `@org/team` members are expanded to recipients that have a key in
  `access.toml`. When a team gains members without a key or access, recipients see "2 team
  members don't have access yet: Re-encrypt". At decrypt Rigel checks the user is still a
  member (`GET /orgs/<org>/teams/<slug>/memberships/<login>`), cached 1 hour, offline grace
  7 days; a removed member is refused with "You're no longer in @acme/backend". This check is
  a courtesy, not a control: the age file can be decrypted with the age CLI and the private
  key, so removal always means re-encrypt and rotate.
- *GitHub variants:* GitHub.com, GitHub Enterprise Cloud (orgs, SAML-SSO tokens must be
  authorized for the org; the error says so), GHES (`host` in `access.toml`, token via
  `gh auth token --hostname`), and Enterprise Managed Users (logins with the `_shortcode`
  suffix; members only see each other inside the enterprise, which is all that is needed).
  All API calls are same-host only; pagination is followed only on that origin (as in
  `rigel-vcs`).

**New dependency `age`**, approved by the owner: `age = { version = "0.13",
default-features = false, features = ["armor", "ssh"] }` in `rigel-secrets` only (without the default `legacy` feature, which Rigel does not need).
License MIT OR Apache-2.0 (compatible with ADR 0004). Why: age is a small, audited,
widely-implemented format with a pure-Rust reference crate; writing envelope encryption by
hand would be riskier, and files stay decryptable with the standard `age`/`rage` CLIs if Rigel
disappears. `ssh` is needed for `ssh-ed25519` recipients; `armor` for text files that diff
and review sanely. `ssh` pulls in `rsa`, `aes`, `aes-gcm`, `bcrypt-pbkdf`, `curve25519-dalek` and a few small crates (RSA parsing is compiled in even though Rigel refuses RSA recipients); its MSRV (1.87) is below ours (1.97). Its transitive crates are recorded in the lane's report and checked with
the existing license/audit gates.

### 3. Local audit log

A new crate `rigel-audit` holds the log, the chain, queries and the sinks (section 4).

- **Format:** append-only JSON lines in the app-data directory, `audit/audit-<n>.jsonl`.
  ECS-style field names (also mappable to OTel log attributes): `@timestamp`, `event.action`,
  `event.category`, `event.outcome`, `event.sequence`, `user.name` (OS user),
  `user.github` (when signed in), `host.name`, `process.name` (`rigel` / `Rigel`),
  `rigel.collection`, `rigel.environment`, `rigel.secret.name`, `rigel.secret.source`,
  `rigel.connection`, `rigel.run.id`, plus `rigel.chain.prev` and `rigel.chain.hash`.
- **Tamper-evident:** `hash = SHA-256(prev_hash || canonical JSON of the record without
  hash)` (existing `sha2`). Settings → Audit log → "Verify" reports "Chain intact (N events)"
  or the first broken record. The desktop and the CLI append through one writer with an OS
  file lock (`std::fs::File::lock`), so concurrent processes keep one chain.
- **Events:** secret accessed (name, environment, source, outcome; never the value; one
  event per fetch, cache hits are not re-logged); production write/delete/publish with who
  confirmed and the **masked** confirmation statement (literals replaced by `?`); production
  connection opened; run started/finished with counts and result; trust and policy decisions
  (collection trusted, request blocked by policy); team-secret membership changes, requests,
  approvals and re-encrypts; import and export; settings changes (secrets, audit, policy).
- **Never** secret values, request/response bodies, headers or tokens. A test feeds every
  event type with known secret strings and asserts none appears in the file.
- **Viewer:** Settings → Audit log: newest first, filters (time range, action, environment,
  outcome, text), detail pane, Verify, Export filtered events (JSON lines or CSV).
- **Caps:** files rotate at 10 MiB; total capped at 100 MiB and 90 days (admin policy may
  change both). Dropping old files appends an `audit.pruned` event carrying the dropped
  segment's last hash, so verification continues from that checkpoint.
- **CLI:** `rigel run` writes the same log on a workstation; in CI, `--audit-log <path>` or
  `RIGEL_AUDIT_LOG` (none by default in CI, unless policy requires it). `rigel audit verify`
  and `rigel audit export`.

### 4. Forwarding to the company SIEM

- The sinks in `crates/rigel-server/src/audit/sinks` (syslog RFC 5424 over TLS, signed HTTPS
  webhook, Splunk HEC, OTLP/HTTP) move to `rigel-audit`; the paused server depends on it and
  its tests keep passing. Added on the same hand-written HTTP path: **Datadog** logs intake
  (`DD-API-KEY`), **Elastic** `_bulk` (API key), **Microsoft Sentinel** via the Azure Monitor
  Logs Ingestion API (Entra client credentials, reusing the Azure token code), and **generic
  HTTP** (the webhook sink). Syslog-TLS also covers Sentinel/QRadar collectors.
- **Configured by an admin** in managed config (section 5). When managed it shows in Settings
  → Audit log as "Forwarded to Splunk (managed by your organization)" and cannot be turned off
  or edited. Users without managed config may set up forwarding themselves.
- **Delivery:** the log itself is the queue. A cursor file records the last forwarded hash;
  a background task sends batches with backoff, at least once (each event has a stable
  `event.id`). When forwarding is behind by more than the cap (default 50 MiB or 30 days),
  the oldest unsent events are not dropped silently: `audit.forward_gap` is recorded and
  forwarded first when the sink is reachable again.
- Sink credentials (HEC token, API keys) come from the managed config only, by inline value
  or by reference (`env://`, `keychain://`, a file path); they are never written to the log.

### 5. Admin policy (managed config)

The managed-config loader in `crates/rigel-update/src/policy.rs` (macOS configuration
profile, Windows `HKLM\Software\Policies\Rigel` / `%ProgramData%\Rigel\policy.toml`, Linux
`/etc/rigel/policy.toml`) is generalized to return the whole document; update, secrets and
audit each parse their own table. New tables:

```toml
[secrets]
team_secrets_in_git = false              # hide and refuse the `team` source
allow_fallbacks = false                  # no keychain / RIGEL_SECRET_* for restricted envs

[[secrets.rule]]
environments = ["prod*", "production"]   # glob on the environment name
sources = ["vault"]                      # allowed sources

[audit]
required = true                          # the local log cannot be disabled
max_total_mb = 500
retention_days = 365

[audit.forward]
kind = "splunk"
url = "https://splunk.acme.internal:8088"
token = "env://RIGEL_SPLUNK_HEC_TOKEN"
```

- A collection whose environment picks a source the policy forbids does not resolve secrets
  there: "Your organization requires prod secrets to come from Vault. This collection uses
  AWS Secrets Manager for prod." Desktop and CLI behave the same; the source dropdown shows
  forbidden options disabled with the reason.
- The first matching rule wins; environments matching no rule allow every source.
- Policy loads at start; a malformed policy is reported in the managed banner and the
  restrictive parts that did parse still apply (same as the update policy).

### 6. Honest limits

- **The machine is the user's.** A local admin or a determined user can edit the binary,
  the policy file or the audit log; the hash chain detects edits to the middle of the log but
  not a rewritten whole chain or a deleted log. Forwarding is what makes the trail
  trustworthy; the managed banner says when events are not being forwarded.
- **Copies already downloaded stay downloaded.** Anyone who once decrypted a team secret or
  fetched a value can keep it. Removing a member or offboarding someone means rotating the
  secrets they could read; Rigel lists them but cannot rotate them.
- **No per-read audit for git-based secrets.** The age file can be decrypted outside Rigel
  with the age CLI; only reads through Rigel are logged. Vault and cloud managers keep their
  own server-side access logs, which are the authoritative record for those sources.
- **The membership check is client-side** and bypassable (above). The enforceable controls
  are re-encryption and the git host's branch protection/CODEOWNERS.
- **Approver restriction for prod is advisory in Rigel** (any recipient holds the file key);
  CODEOWNERS on `secrets/` is the real gate.
- **Provider sign-in depends on the provider's CLI** for SSO-style logins; without it,
  Rigel shows the command and the docs link.

### 7. Build order and test plan

Each step lands as its own commit with all gates green (`cargo fmt`, clippy `-D warnings`,
`cargo nextest run --workspace`, `cargo test -p rigel-desktop` twice threaded) plus gpui e2e
tests that click the real controls and `--qa` cases in `docs/qa/` run with
`scripts/qa/run.sh`. No test touches the network, the real keychain, the real app-data
directory, `~/.ssh` or a real GitHub account; keychain and app-data use the existing test
overrides, keys are generated in temp directories.

- **(a) Source setting, mapping, sign-in and Test.** Model (`[secrets]` in environment files,
  round-trip and unknown-source errors), resolver routing and fall-back rules, error mapping
  per provider, new credential readers. AWS, Azure and GCP APIs and token endpoints via
  `wiremock`; provider CLIs via fake executables on a temp `PATH` (asserting exact argv).
  Vault/OpenBao: unit tests with `wiremock`, plus an opt-in live test against
  `openbao server -dev` / `hashicorp/vault` dev mode in the testenv stack (ADR 0017).
  Desktop: Collection settings → Secrets tab, map table, Test (✓ and each error text), Sign
  in (fake CLI), CLI `rigel secrets test`.
- **(b) Audit log and viewer.** Chain append/verify, tamper detection (edited, deleted,
  reordered line), rotation and prune checkpoints, concurrent writers (two processes), the
  "no secret strings" test, every event emitted from its real call site. Desktop viewer:
  filter, Verify, Export. CLI `rigel audit verify/export`.
- **(c) Forwarding.** Sinks moved with their tests; new Datadog/Elastic/Sentinel bodies
  against `wiremock`; syslog-TLS against a local rustls test receiver; offline queue, backoff,
  cursor, gap event; managed lock in the Settings UI.
- **(d) Team secrets.** Unit tests: encrypt/decrypt round-trip, wrong key, removed member
  can't decrypt the new file, CI key per environment, three-way merge by key, `access.toml`
  parsing and validation, OpenSSH private-key encoder against fixtures. GitHub API
  (signing-key upload, key lookup, team membership, GHES base URL, SAML-SSO error) via
  `wiremock`. Desktop: turn on, add member with fingerprint confirm, request/approve, edit,
  remove with rotate list, conflict resolution. An opt-in live test may use a real
  `~/.ssh` key read-only; none by default.
- **(e) Admin policy.** Parsing from TOML, plist JSON and registry output fixtures; rule
  matching; refusal texts in desktop and CLI; disabled options in the source dropdown;
  managed forwarding locked.

## Consequences

- New crate `rigel-audit`; `rigel-server` depends on it for its sinks. New module
  `rigel_secrets::team` (the only user of `age`) and `rigel_secrets::source` (per-environment
  routing). `rigel-model` gains the `[secrets]` environment table.
- `SECURITY.md` gains trust-boundary entries for the source table in untrusted collections,
  provider CLI invocation, team-secret files and the GitHub key upload; `docs/features.toml`
  gains rows for each step.
- Secrets can now be committed in encrypted form. The secret scanner keeps refusing plaintext;
  it treats `secrets/*.age` and `secrets/access.toml` as allowed.
- Environments without a `[secrets]` table, and every existing collection, behave exactly as
  before.
