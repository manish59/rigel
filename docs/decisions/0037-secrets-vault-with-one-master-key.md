# 0037: Secrets live in one encrypted vault per project, under one master key

Date: 2026-12-09. Status: accepted (owner decision, 2026-12-09). Amends the storage wording of
[0030](0030-projects-environments-only-and-secret-policy.md) (a secret's value "lives in the OS
keychain"; it now lives in a vault whose key is in the OS keychain). Fixes BUG-016.

## Context

Every secret was one OS keychain item. Rigel is ad-hoc signed (no Apple Team ID, zero budget), so
macOS asks for the login password for every item a changed or unsigned binary reads, and again
after each app update. A project with nine secrets prompted nine times per run, and the CLI and
the app each prompted separately. Testers would stop using the app on the first day. Windows
Credential Manager also limits a secret to 2560 bytes.

## Decision

- **One file per project.** `<secrets dir>/<project id>.vault` holds every secret value of the
  project as a JSON map (`scope|env|name`, each part escaped so `|` and `%` cannot collide)
  encrypted with AES-256-GCM: a random 96-bit nonce per write, the format version and project id
  as AAD, and a versioned header. Mode 0600 on Unix. The folder is macOS
  `~/Library/Application Support/Rigel/secrets`, Windows `%LOCALAPPDATA%\Rigel\secrets`, Linux
  `$XDG_DATA_HOME/rigel/secrets` (`RIGEL_SECRETS_DIR`, or `RIGEL_DATA_DIR/secrets`, move it).
- **One master key** (32 random bytes from the OS RNG), kept by the OS and read once per process:
  macOS and Linux use one keychain item (service `dev.rigel.Rigel`, account `Rigel Safe Storage`,
  created on first use); Windows seals it with DPAPI for the current user in a file next to the
  vaults (no Credential Manager, no prompt); Linux without a Secret Service falls back to a 0600
  key file and prints a one-time warning. So one prompt per process, not per secret.
- **Writes** are read-modify-write under a cross-process file lock (the app and the CLI share
  the files): lock, re-read from disk, change, write a temp file in the same folder, fsync,
  rename, unlock. A failed write leaves the old vault untouched. Reads come from an in-memory
  copy per project, re-read when the file changes.
- **Failure.** A wrong key or a changed file gives "Rigel can't decrypt the saved secrets for
  this project; re-enter them". The next save starts a fresh vault, so a user is never stuck.
- **One constructor**, `rigel_secrets::default_store()`, serves the app, the CLI, the MCP server
  and the hubs. Nothing reads per-item keychain entries for project secrets. The GitHub token
  stays in the same store under the app-level scope `github` (its own small vault). `keychain://`
  references written by users keep reading their own keychain entries.
- **Lookup order is unchanged:** variables, store (environment), store (project level),
  `RIGEL_SECRET_<NAME>`. CI never touches the vault.
- **`rigel secrets set|delete`** write the same vault from scripts (value from stdin or a hidden
  prompt, never argv).
- **No migration** (pre-1.0 rule): re-enter secrets once. Old per-item `dev.rigel.Rigel`
  keychain entries can be deleted by hand.

## Consequences

- Same model as Bruno and Electron's `safeStorage`: the secrets are protected by the OS account
  that holds the key. Anything running as the same user that can read the key can read the
  vaults; that is the same trust boundary the per-item keychain had once "Always Allow" was set.
- Vault files are not meant to be committed or synced; they are tied to one machine's key.
- The Windows 2560 byte limit is gone.

## Rejected

- **A keychain item per project.** Still one prompt per project and per update.
- **A Rigel master password.** Another password to lose (also rejected in 0030).
- **Migrating old entries.** Reading them is exactly the prompt storm this removes.
