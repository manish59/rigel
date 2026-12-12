# Rigel plugins

Plugins extend Rigel with new database drivers, importers, auth schemes and script
functions. A plugin is a WebAssembly **component** (WIT, component model) that runs
inside a wasmtime sandbox. It can touch nothing the user has not granted.

- Contract: `crates/rigel-plugin/wit/rigel-plugin.wit` (package `rigel:plugin@0.1.0`)
- Host: `crates/rigel-plugin`
- Examples: `examples/plugins/` (Rust + `wit-bindgen`; one per kind)

## Kinds (worlds)

One component implements exactly one kind.

| Kind (`kinds = [...]`) | World | Exports | Plugs into |
|---|---|---|---|
| `database` | `database-driver` | `db-driver`: `kind`, `connect`, `query`, `columns`, `next-batch`, `execute`, `schema`, `cancel`, `ping`, `close` | `rigel_db::Registry` (same `DbDriver`/`DbConnection`/`RowStream` contract as the built-ins) |
| `importer` | `import-format` | `importer`: `id`, `detect`, `convert` | `rigel_plugin::import_with` (built-ins first, then plugins) |
| `auth` | `auth` | `auth-scheme`: `id`, `sign` | `PluginAuth::sign` (returns headers to add) |
| `script` | `script-functions` | `script-library`: `functions`, `call` | `PluginScript::call`, i.e. `rigel.plugins.<id>.<fn>(json)` |

Everything crosses the boundary as JSON strings in the documented shapes:

- Database: `connect` gets the resolved connection as JSON (`kind`, `host`, `port`, `database`,
  `user`, `password`, `url`, `options`, `allow_writes`, `timeout_ms`, `max_rows`; TLS and SSH
  settings are not forwarded). `params` is a JSON array of `rigel-db` `DbValue`
  (`{"type":"int","value":1}`), `columns` is `[{"name","type_name"}]`, `next-batch` returns an
  array of rows of `DbValue` (an empty array ends the cursor), `schema` returns `SchemaInfo`.
  Rows stream in batches of 256; a statement is run lazily and `cancel` interrupts a running call.
- Importer: `convert` returns `{"name", "requests":[{"name","method","url","headers":[[k,v]],"body"}], "warnings":[]}`.
- Auth: `sign` receives `{"method","url","headers":[[k,v]],"body_base64","config":{}}` and returns header pairs.
- Script: `call(name, args_json) -> result_json`.

Wiring status: database plugins are registered by `rigel db` today
(`rigel_plugin::manager::registry_with_plugins`). Importers, auth and script plugins have their host
APIs (`import_with`, `PluginAuth`, `PluginScript`) but are not yet hooked into `rigel import`,
`Auth` (needs a `plugin` variant in the model) or the `rigel.*` script bridge.

## Host functions (imports)

All are capability-checked and return an error string when not granted.

| Function | Capability |
|---|---|
| `http(request) -> response` (http/https only, no redirects, 8 MiB body cap) | `network` host allow-list |
| `secret(name)` | `secrets` (named) |
| `now-ms()` | `time` |
| `random-bytes(n)` (max 1 MiB) | `random` |
| `log(message)` | always |

Plugins do their networking through `http`; WASI sockets are disabled.

## Capabilities (deny by default)

Declared in the manifest, granted by the user, stored in `<data dir>/plugins/grants.toml`
(never inside a collection).

| Capability | Manifest | Enforcement |
|---|---|---|
| network | `network = ["api.example.com", "*.example.com"]` | `host.http` checks the URL host; WASI sockets and DNS lookup denied |
| filesystem | `[capabilities.filesystem] write = false` | none unless granted; a grant exposes one directory (the user picks it) as `.`, read-only unless `write` |
| env | `env = ["HOME"]` | only named variables are visible through WASI `environment` |
| secrets | `secrets = ["API_TOKEN"]` | `host.secret`; the CLI resolves them from the process environment |
| time | `time = true` | `host.now-ms`; the WASI wall clock reads `0` when not granted |
| random | `random = true` | `host.random-bytes` (WASI random stays available because language runtimes seed hash maps from it) |

A capability request that changes on update is **never** inherited: grants are limited to what
the new manifest still requests, new requests stay denied until you grant them, and
`rigel plugin list` marks the plugin `[needs consent]`.

## Limits

Per call: fuel (default 2e10, about one unit per wasm instruction), wall-clock (30 s, measured
by a 10 ms epoch ticker, host calls included) and linear-memory (256 MiB). A trap, out-of-fuel,
timeout or memory-cap hit is a `PluginError::Trap` (a database error for drivers); it never
affects the host. A trapped database connection must be reopened. Importer, auth and script
calls use a fresh instance each time, so they keep no state between calls.

## Manifest: `rigel-plugin.toml`

```toml
id = "my-driver"            # lower-case letters, digits, - and _
version = "0.1.0"           # MAJOR.MINOR.PATCH
description = "What it does"
kinds = ["database"]        # exactly one
sha256 = "<sha256 of the .wasm>"

[capabilities]
network = ["api.example.com"]
secrets = ["API_TOKEN"]
time = true
```

## Installing and managing

```sh
rigel plugin install ./my-driver/                # dir with rigel-plugin.toml + a .wasm
rigel plugin install ./my-driver.wasm            # manifest beside it: my-driver.toml or rigel-plugin.toml
rigel plugin install https://host/p/my-driver.wasm --sha256 <hex>   # manifest fetched from .../my-driver.toml
rigel plugin install ./p --grant                 # grant everything requested (--fs DIR for filesystem)
rigel plugin list | info <id> | remove <id>
rigel plugin grant <id> --network api.example.com --secret API_TOKEN --time
rigel plugin grant <id> --all [--fs DIR [--fs-write]]
rigel plugin revoke <id> --network api.example.com | --all
```

- A URL install **requires** `--sha256` and verifies the `.wasm` before reading anything else the
  server sent. Every install and every load re-checks the manifest `sha256`.
- On a terminal, `install` shows what the plugin requests and asks before granting;
  without a terminal nothing is granted unless you pass `--grant`.
- The store is `<app data dir>/plugins/` (override with `RIGEL_PLUGIN_DIR`).
- Plugins that fail to load are reported as warnings and skipped; a built-in driver kind is
  never replaced by a plugin.

## Writing a plugin (Rust)

```sh
rustup target add wasm32-wasip2
cargo new --lib my-driver   # crate-type = ["cdylib"], depends on wit-bindgen
```

```rust
wit_bindgen::generate!({ path: "path/to/crates/rigel-plugin/wit", world: "database-driver" });
use exports::rigel::plugin::db_driver::Guest;
struct Mine;
impl Guest for Mine { /* kind, connect, query, ... */ }
export!(Mine);
```

Build with `cargo build --release --target wasm32-wasip2`, compute `shasum -a 256` of the
`.wasm`, put it in `rigel-plugin.toml`. Any language with component-model tooling works
(`wasm-tools component new`, `jco`, TinyGo, ...).

The examples in `examples/plugins/` are a separate cargo workspace: `toy-db` (database),
`csv-importer` (importer), `toy-auth` (auth) and `probe` (script functions used by the tests to
exercise capabilities and limits). The checked-in fixtures in `examples/plugins/prebuilt/` are
what `cargo test -p rigel-plugin` loads, so the tests need no wasm target;
`scripts/build-example-plugins.sh` rebuilds them and refreshes the manifests' hashes.

## Not yet done

- Signed plugin packages (ed25519) and the "allow unsigned" setting (wave 8 plugin rules).
- Governance allow-lists (wave 9), desktop plugin manager panel, registry index file.
- Wiring importer/auth/script plugins into `rigel import`, `Auth` and the script bridge.
- Kinds beyond the four above (protocols, codegen targets, exporters).
