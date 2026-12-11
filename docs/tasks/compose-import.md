# Task: import connections from a Docker Compose file

Decision: [ADR 0042](../decisions/0042-import-connections-from-docker-compose.md). Feature id
`conn.import-compose`.

## Why
Compose already says where the app's databases and brokers are, on which port and with which
login. Importing them removes the slowest and most error-prone step of setting up a project.

## You own
- `crates/rigel-import/src/compose/` (`mod.rs`, `yaml.rs`, `images.rs`, `build.rs`, `tests.rs`)
  and its line in `crates/rigel-import/src/lib.rs`; `toml` (a workspace dependency) in
  `crates/rigel-import/Cargo.toml`.
- `apps/rigel-desktop/src/panels/conn_window/compose.rs` and the few lines that open it from
  `conn_window/mod.rs` and `conn_window/edit.rs` (the New connection picker's button).
- This spec, ADR 0042, the `conn.import-compose` row in `docs/features.toml`.

## Behaviour
1. **Entry.** The Import button of the Connections sidebar header and the New connection
   dialog, "Import from Docker Compose…". The screen shows the two files used, one line each. Finds a compose file in
   the project (and two folders up) or asks for one; "Choose a file…" picks another.
2. **Reading.** Default override file and a `.env` file (beside it, or the one picked on the screen, or
   none); Compose interpolation (also of `env_file` values); the
   process environment is never read. Files over 1 MiB, alias bombs and deep nesting are
   refused with a plain message.
3. **Mapping.** Known images only (see ADR). Published port from `ports:` (short and long
   syntax), login and database from `environment:` (list or map), `env_file:` and `command`
   (`--requirepass`, NATS `--user/--pass/--auth`), Kafka advertised listeners.
4. **Preview.** Every service: kind, address, user, database, password status, tick box and
   editable name; unknown images greyed ("Not a supported service"); inactive profiles
   marked and unticked. Names that clash are refused in place.
5. **Address.** `localhost:<published>` or `<service>:<container port>`; the second can add
   a `[hosts]` alias (service name = letters, digits, `_`, `-`) to the active environment's
   personal overlay. A Kafka host the broker announces and this computer cannot find gets
   no alias (the operating system resolves it): the row says so with **Copy hosts line** and
   the `advertised.listeners` guidance.
6. **Secrets.** Literal passwords go to the project vault as `DB_<CONNECTION>_PASSWORD`
   (databases) or `<CONNECTION>_PASSWORD`, unique among the batch, the vault and existing
   connections; files hold `password_var` only; the preview says "password -> saved to vault"; a bare unset `${VAR}` becomes `password_var = "VAR"`.
7. **Create.** Secrets, then files (create-only, the normal connection save checks); on any
   failure everything of the call is removed; then the sidebar reloads.

## Not done
- `rigel connections import-compose`: there is no `rigel connections` command yet.
- `include:` and `extends` are not followed; port ranges are not read.

## Tests
`cargo test -p rigel-import compose` (fixtures: short and long ports, override merge, `.env`
interpolation, list and map environments, unknown images, alias bomb, oversize file, secrets
in a fake vault and never in files, name clashes). Desktop: `cargo test -p rigel-desktop
conn_window::compose`.
