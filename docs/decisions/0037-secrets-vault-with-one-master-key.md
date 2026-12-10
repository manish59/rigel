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
  macOS and Linux use one keychain item (service `Rigel Safe Storage`, account `Rigel`, created
  on first use; not the old `dev.rigel.Rigel` service, so deleting the old items cannot delete
  the key); Windows seals it with DPAPI for the current user in a file next to the vaults (no
  Credential Manager, no prompt). Linux with no keychain at all (no D-Bus session) falls back to
  a 0600 key file, with a warning. So one prompt per process, not per secret.
- **A key is created only when it provably does not exist, and never beside saved secrets.** A
  locked keychain, a dismissed prompt or an unreadable key file is "key unavailable": nothing is
  changed, the failure is remembered for the process (no prompt storm) and can be retried. A
  missing key next to existing vaults is also "key unavailable". Creation takes one per-user
  lock and uses what the keychain stores afterwards.
- **Writes** are read-modify-write under a cross-process file lock (the app and the CLI share
  the files): lock, re-read from disk, change, write a temp file in the same folder, fsync,
  rename, unlock. A failed write leaves the old vault untouched. Reads come from an in-memory
  copy per project, re-read when the file changes.
- **Failure.** A wrong key or a changed file gives "Rigel can't decrypt the saved secrets for
  this project ... Nothing was overwritten" and every write is refused (the key may only be
  temporarily wrong). Before giving up, Rigel asks the OS for the key once more (another process
  may have replaced it). A vault from a newer Rigel is its own error. Starting over is an
  explicit action, `rigel secrets reset`, which renames the old file to
  `<project>.vault.unreadable-<time>` first. Reset never touches a vault that opens, and
  refuses when the key is merely unavailable (locked keychain) unless `--force`. When the key
  itself is gone, `rigel secrets reset --all` (or the app's "Reset all saved secrets") sets
  aside every vault in the folder, including the GitHub sign-in, because one missing key
  strands them all. The app shows Retry only for "key unavailable" and Reset only for
  "can't decrypt" / "key missing" (typed errors, not message text).
- **One constructor**, `rigel_secrets::default_store()`, serves the app, the CLI, the MCP server
  and the hubs. Nothing reads per-item keychain entries for project secrets. The GitHub token
  stays in the same store under the app-level scope `github` (its own small vault). `keychain://`
  references written by users keep reading their own keychain entries.
- **Lookup order is unchanged:** variables, store (environment), store (project level),
  `RIGEL_SECRET_<NAME>`. CI never touches the vault.
- **`rigel secrets set|delete`** write the same vault from scripts (value from stdin or a hidden
  prompt, never argv).
- **No migration** (pre-1.0 rule): re-enter secrets once. The old per-secret items (service
  `dev.rigel.Rigel`, accounts like `<project id>|e:<env>|<NAME>`) can be deleted in Keychain
  Access. Keep the item named `Rigel Safe Storage` (account `Rigel`): that is the master key.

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
