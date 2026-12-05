# 0030: Projects, environments as the only place for variables, and a secret policy that keeps credentials out of git

Date: 2026-12-05. Status: accepted (owner, 2026-12-05). Repurposes the workspace of
[0029](0029-workspace-view-bulk-import-and-secret-free-exports.md) as a project; moves the
connections of [0027](0027-connections-default-values-and-environment-overrides.md) from the
collection to the project (its editor, grid and override rules stand); amends
[0019](0019-git-native-team-mode.md) ("teams keep collections in their own git repos" becomes
"teams keep each project in its own git repo") and removes its in-app git screens. Takes the simple part of the deferred
[0028](0028-secret-sources-team-secrets-and-audit.md): names in git, values on the laptop.

## Context

Rigel inherited Postman's five variable scopes (local, data, environment, collection,
globals; `crates/rigel-script/src/lib.rs:36`). Users cannot tell which value a request uses:
the same name can sit in `rigel.toml` and in an environment, the two are edited in different
places, and globals are session-only in the desktop and empty in the CLI
(`cmd_send.rs:746`). Collection variables mostly hold what should be a per-environment value
(`base_url`).

Rigel tests full-stack apps. An app (say a shop) is several services (orders, payments,
products), and "staging" means staging for all of them at once. Today every collection has its
own `environments/` and its own connections, so a user switches each one and repeats the
staging database in every collection.

Secrets can reach git today: auth fields store literal text in request files
(`Auth::Bearer { token: String }`, `rigel-model/src/lib.rs:275`); the secret flag on a variable
is set by hand; the VCS window commits staged files with no check (`panels/vcs/mod.rs:449`);
the Git panel only catches secret-flagged variables with a value (`rigel-vcs/src/publish.rs:452`);
no pre-commit hook exists; the keychain scope is a hash of the folder path, so moving a folder
loses its secrets (`rigel-secrets/src/lib.rs:81`).

## Decision

### 1. Project = one app = one git repo

```
shop/                                ← project root (git repo)
  rigel-project.toml                 ← name, stable id, selected environment
  environments/                      ← the one place for variables
    local.toml
    staging.toml
    prod.toml                        ← production = true
    .local/                          ← personal values, git-ignored
  connections/                       ← databases/, messaging/, storage/, observability/
    databases/orders-db.toml
  collections/
    orders/                          ← one service = one collection
      rigel.toml                     ← name, auth, scripts; no variables
      create-order.req.toml
      data/orders.csv                ← test data for runs
    payments/ …
  .gitignore                         ← written by Rigel: .rigel/, environments/.local/
```

- `rigel-project.toml` holds `name`, `id` (random, created once, never derived from the
  path) and `environment` (the selected one, so it survives reopening).
- The title-bar environment picker is the single switch for every collection and connection
  of the project.
- **Finding the project.** Opening a collection walks up from its folder (bounded, ADR 0025) to
  the nearest `rigel-project.toml`. With none, the collection folder is its own project: its
  `environments/` and connection folders are used as today. Every beta.1 collection keeps
  working with no step.
- The desktop "Workspace" (0029) becomes "Project". Opening a folder of collections offers
  "Make this a project", which writes `rigel-project.toml` and moves nothing until asked.
- Collections under `collections/` are the default; collections anywhere below the project root
  are found (0025 bounds).

### 2. Variables: environments only

Lookup is **run values → test data (CSV row) → selected environment**. Nothing else.

- **Collection variables and globals are removed** from the UI and from new files.
- **Run values** (was "local"): what scripts and extract set during a run. In memory, never
  written to a file. `pm.environment.set`, `pm.collectionVariables.set` and `pm.globals.set`
  write run values, so imported Postman scripts keep working; their `get` resolves through the
  normal lookup.
- **Test data** (was "data"): CSV/JSON rows for data-driven runs. Not shown as variables.
- **A project always has at least one environment, and one is always selected.** A new project
  starts with `environments/local.toml`. The "No environment" state is gone.
- **Compatibility.** Legacy `[[variables]]` in `rigel.toml` are still read. In memory they act
  as defaults below the environment, so old collections run unchanged in the CLI and CI. The
  desktop offers a one-click migration ("Move collection variables into environments"): every
  environment gets the keys it lacks, the environment's value wins on conflict, secret values
  move in the keychain, and `rigel.toml` loses its `[[variables]]`. `rigel migrate
  variables` does the same from the CLI. Saving never writes `[[variables]]` again.
- **Importers** put Postman/Insomnia collection variables and globals into every imported
  environment, environment value wins. With no environment in the import, they create `local`.

### 3. Copying environments and keeping keys in step

- **Duplicate environment** offers: *keys only* (default; values empty, the source's values
  shown as greyed hints that are never sent), *keys and values*, or *empty*. Secret values are
  never copied: the new environment's secret keys are "needs value". The production flag is
  never copied; it is pre-ticked when the new name looks like production (`prod`,
  `production`, `live`).
- **Keys are kept in step.** Adding a key to one environment adds it, empty, to every
  environment. Renaming or deleting a key applies to all environments; renaming also rewrites
  `{{name}}` in the project's request files after a preview of the files that change.
- **Missing values are shown before a run**, not in the middle of it: empty cells are red, and
  a send or run against an environment missing a value it uses asks "prod is missing `user`,
  `password`. Fill them or run anyway?".
- CLI: `rigel env copy <from> <to> [--keys-only|--with-values|--empty]`,
  `rigel env check <env>` (lists missing values; exit 1 when any, for CI).

### 4. Secret policy

**Rule: files hold names, never secret values.** This is the app's responsibility, not the
user's: every file Rigel writes when the user clicks Save (requests, environments, connections,
`rigel.toml`, `rigel-project.toml`) is safe to commit and share as it is. No export step is
needed to make a project shareable; exports exist only to convert to other tools' formats
(Postman, Insomnia, Bruno, OpenAPI), and those keep the 0029 rule (no credentials). A secret's value lives in the OS keychain
(per project id, environment and name) on a laptop and in `RIGEL_SECRET_<NAME>` in CI. Rigel
reads it on demand and keeps it in memory for the session only. There is no Rigel master
password: the OS keychain is unlocked by the OS login (macOS asks "Always Allow" once).

**Deciding what is secret** combines four signals; any one marks a value secret
(`rigel-secretscan::classify`):

| Layer | Signal | Result |
|---|---|---|
| 1 | **Field**: auth secret fields of every scheme (password, token, API-key value, client secret, private key, AWS secret key, …), connection secret fields (`SECRET_FIELDS`), credential headers (`Authorization`, `Proxy-Authorization`, `Cookie`, `X-API-Key`, names containing `token`, `secret`, `api-key`, `apikey`, `password`), and any variable used in one of these | Secret, always |
| 2 | **Known provider format** (existing detectors: GitHub, AWS, Stripe, Slack, Google, JWT, private keys, credentials in URLs, …) | Secret, always |
| 3 | **Key name** (`password`, `passwd`, `pwd`, `secret`, `token`, `api_key`, `access_key`, `private_key`, `client_secret`, `credential`, `session`, `cookie`, `signature`, with `_`/`-`/camelCase variants) | Secret by default; a one-line notice can undo it |
| 4 | **Value shape**: high entropy, 20+ characters, base64/hex alphabet | Ask, "Yes" preselected; in a `production = true` environment, secret without asking |

Never secret: references (`{{var}}`, `{ secret = … }`, `vault://…`), placeholders the scanner
already ignores, URLs without credentials, hostnames, ports, UUIDs, numbers, booleans.

Rules: when in doubt, secret. Nothing is downgraded automatically; only the user unmarks a
value, and that choice is written to the file (`secret = false` on the variable, or an entry
in `.rigel/scan-ignore`) so teammates' Rigel and the scanner respect it. Projects may add
patterns in `rigel-project.toml` (`[secrets] patterns = ["ACME-[A-Z0-9]{32}"]`).

**Where it applies:**
- **On entry.** A literal typed or pasted into a layer-1 field is stored in the keychain, and
  the file gets `{{name}}`, with `name` created in every environment as a secret ("needs value"
  in the others). A layer-2/3/4 match in a variable, URL, query or body offers "Store in
  keychain" (replacing the text with `{{name}}`).
- **On save.** The same check runs before any request or environment file is written; a
  layer-1 or layer-2 literal is never written.
- **On commit, in any git tool.** Rigel does not need its own commit screen to protect
  commits. A git pre-commit hook runs `rigel secrets scan --staged` for every tool that
  commits (terminal, VS Code, GitHub Desktop, JetBrains): layers 1–3 block, layer 4 warns.
  Rigel installs it when a project is created or imported, chaining any existing hook and
  never overwriting it. If `rigel` is not on the PATH the hook prints how to install it and
  lets the commit through (a teammate without Rigel is not locked out). Templates turn on
  GitHub secret scanning and push protection as the last line.
- **Scope of the promise.** Rigel guarantees what it writes holds no secret values (it
  controls those files). The hook, `.gitignore` and GitHub push protection are best-effort
  layers for what it does not control. Rigel does not police the rest of the repo.
- **After a leak.** When a pushed commit holds a secret, Rigel says to rotate it; rewriting
  history is not enough.

**Keychain scope** becomes the project id. Reads fall back to the old path-hash scope and copy
the entry over, so existing secrets survive the move.

### 5. Git is the user's tool, not Rigel's

Git is a solved problem ("integrate, don't rebuild"). Users commit, diff, pull and push in the
terminal, VS Code, GitHub Desktop or JetBrains. Rigel removes its in-app git screens: the Git
panel (`panels/git`), the VCS window (`panels/vcs`), Propose change and the GitHub clone
browser (`panels/github`), and the parts of `rigel-vcs` only they use. Rigel keeps a read-only
branch name in the title bar, writes `.gitignore`, and installs the pre-commit hook. The usual
flow: import (Postman, Insomnia, Bruno, …) → pick a folder → Rigel writes the project → the user
uses their own git tool. "Create issue" stays: it is a request in the collection, not git.

## Consequences

- One mental model: collections say what to test, environments say where, connections say what
  the app is built on. Three lookup places instead of five, two of which the user never edits.
- Shared values are repeated in each environment file. Accepted: what is in `prod.toml` is
  exactly what prod gets, and key sync plus duplicate make the repetition cheap.
- Breaking for the format after beta.1, softened by reading old layouts and an explicit
  migration. `CollectionMeta.variables` stays in the model, read-only, until 2.0.
- Every commit path gains a scan; `rigel-secretscan` becomes a hot path on typing and saving
  and must stay fast (it already skips placeholders and low-entropy text).
- Lands before beta 2, after the feature freeze (owner decision 2026-12-05).

## Alternatives considered

- **Keep collection variables as a "Default" column.** Clearer than today, but keeps two places
  and lets prod silently pick up a localhost default.
- **Environments per collection.** Self-contained clones, but no single switch for a full-stack
  app; solved instead by making the project the repo.
- **A Rigel master password and encrypted vault file.** Another password to lose, home-made
  crypto; the OS keychain already does this.
- **Detection by value only.** Misses `hunter2` in a password field; layer 1 catches it by
  where it is typed.
