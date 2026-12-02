# 0009. Extensions as sandboxed WASM plugins

- **Status:** accepted, not built (2026-12-02)
- **Sources:** `REQUIREMENTS.md` (Extensibility; "niche drivers and protocols ship as WASM
  plugins"), `docs/tasks/wave8.md` (lane O, "Plugin rules")

## Context

The end-to-end focus needs many integrations: databases, brokers, auth schemes, importers,
codegen targets, script libraries. Building all of them into the tree would break the
binary-size and startup budgets. Native plugins (dynamic libraries) would run untrusted code
with full access to the host.

## Decision

Build a **WASM plugin system** (`crates/rigel-plugin`, planned).
- Built-in drivers cover Postgres, MySQL, SQLite, SQL Server, MongoDB, Redis and DynamoDB.
  Everything else is a plugin.
- Extension points: database driver (the same `DbDriver` contract as the built-ins),
  protocol, auth scheme, importer/exporter, codegen target, script library.
- Plugins have no file or network access except through host calls that the manifest
  declares and the user approves at install (e.g. `net: ["db.example.com:5432"]`).
- Packages are ed25519-signed, with the same key handling as the updater. Unsigned plugins
  need an explicit setting.
- Runtime: `wasmtime` (component model) or `wasmi`, chosen by the measured release-binary
  delta.

## Consequences

- Untrusted integrations run in a capability sandbox. The host-call boundary is new attack
  surface (see `SECURITY.md`).
- The plugin ABI must be versioned and kept stable. Writing the built-in drivers against the
  same trait keeps it honest.
- `wasmtime` is a large dependency. If it is chosen, it must load lazily, per the "new
  modules load lazily" rule in `REQUIREMENTS.md`.
