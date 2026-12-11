# 0042: Import connections from a Docker Compose file

Date: 2026-12-10. Status: accepted (owner request, 2026-12-10). Builds on
[0037](0037-secrets-vault-with-one-master-key.md) (vault) and
[0038](0038-connections-in-the-sidebar-project-scope.md) (project-scope connections).

## Context

A full-stack app usually has a `docker-compose.yml` that already says where its Postgres,
Redis, Kafka and MinIO are, on which port, with which login. Typing those into six forms is
the slowest part of starting a project in Rigel, and typos in them are the most common
reason a first test fails.

## Decision

- **Entry point.** The New connection dialog has "Import from Docker Compose…". Rigel looks
  for `compose.yaml`, `compose.yml`, `docker-compose.yaml` or `docker-compose.yml` in the
  project folder and up to two folders above it; if none is found it asks for a file.
- **Reading.** The default override file (`compose.override.*`, `docker-compose.override.*`)
  and a `.env` file are read too (the one next to the file, or any file the person picks on
  the import screen, also none), merged the way Docker does it (maps merge,
  `ports`, `expose`, `env_file` and `profiles` are added to, everything else is replaced).
  `${VAR}`, `${VAR:-default}`, `${VAR-default}`, `${VAR:+alt}`, `${VAR:?err}`, `$VAR` and
  `$$` follow Compose; `env_file` values are interpolated from the same `.env`.
  **The process environment is never read**: a password in the user's
  shell must not end up in a vault by accident. A variable with no value becomes the Rigel
  variable `{{VAR}}`. Files the compose file itself
  names (`env_file`, the override) and a `.env` beside it must stay inside the compose
  folder after symlinks are resolved; a `.env` the person picks is their own choice and may
  be anywhere. **That `.env` is only read into memory**: its path and values are never
  stored (not in the project, settings, recent files, logs or messages) and are dropped,
  with the buffers overwritten (best effort, no new dependency), when the import ends, is
  cancelled or the window closes.
- **Bounded.** Files over 1 MiB are refused; YAML depth (24), node count, anchors (200),
  aliases (200), alias replay (50,000 events; one anchor may be used by up to 200 services) and merge keys are capped; `include:`
  and `extends` are not followed (a note says so). Interpolated text is bounded too: one
  value may grow to 64 KiB and all values of one read to 8 MiB (a chain of `.env` variables
  that each repeat the last would otherwise grow exponentially); past that the file is
  refused like an alias bomb.
- **Known images only.** The image name is matched without registry, tag and digest
  (`quay.io/minio/minio:RELEASE...` is `minio/minio`). Known: PostgreSQL (also PostGIS,
  pgvector, Timescale, Bitnami), MySQL, MariaDB, SQL Server, MongoDB, Redis and Valkey,
  DynamoDB Local, Kafka (Bitnami, Confluent, Apache), RabbitMQ, NATS, Mosquitto, MinIO.
  Anything else is listed greyed as "Not a supported service" and never guessed. Mailpit,
  MailHog and smtp4dev import as `kind = "smtp"` with the host and the published port
  (container port 1025, or 25 for smtp4dev), security `none`, no login. MariaDB images
  write `kind = "mysql"` (Rigel has one MySQL-protocol kind).
- **Preview before anything is written.** Every service is listed with its kind, address,
  user and database; each has a tick box and an editable name (refused when it clashes with
  an existing connection of any group, or with another new one). Per connection the address
  is `localhost` and the published port (default), or the compose service name and the
  container port; the second can add a `[hosts]` alias (`service -> 127.0.0.1`) to the
  active environment's personal overlay (`environments/.local/<env>.toml`, never the system
  hosts file). A Kafka broker whose advertised host this computer cannot find says so in
  plain words but gets **no alias**: the broker's announced addresses are resolved by the
  operating system, not through Rigel (`docs/host-aliases.md`). The row shows the same
  wording as the Kafka window with **Copy hosts line** and the `advertised.listeners`
  guidance. Services whose profiles are not active (`COMPOSE_PROFILES`
  in `.env`) are shown, marked, and unticked.
- **Secrets.** A password found in the file goes into the project vault under
  `DB_<CONNECTION>_PASSWORD` for databases (the Database form's naming) or
  `<CONNECTION>_PASSWORD` for the rest (`_TOKEN` for a NATS token), never starting with a
  digit, and the file holds only `password_var`. Different connection names can give the
  same name (`orders-db`, `orders_db`), so every secret name is checked against the others
  of the import, the vault (`SecretSink::exists`) and the names existing connection files
  use, case-insensitively; a clash gets a `_2`, `_3` suffix and a note. An existing vault
  entry is never overwritten, so a rollback only removes what this import stored. A password that is a bare unset `${VAR}` becomes `password_var = "VAR"`
  (resolved from the environment's secret variable VAR, like any other secret). A password
  that has an unset variable inside longer text is not stored; a note says to set it. Images
  with a documented default login (RabbitMQ `guest`, MinIO `minioadmin`) and DynamoDB Local
  (any key) store that default the same way, and the preview says so. Values are held in a type
  whose `Debug` prints nothing, and are never logged.
- **Writing.** Secrets first, then files, create-only, through the connection save checks
  (valid name, no credential in the file). If anything fails the files and secrets of that
  call are removed again. Hence no half-imported state. Cancel is off while writing, and a
  write that finishes always reloads the sidebar and shows its note (a window-level counter
  drops stale reads, as the file editor does).
- **Entry points.** The Import button in the Connections sidebar header ("Import from Docker
  Compose…") and the same button in the New connection dialog. The screen shows
  "Compose file: <name>" and ".env file: <name>", each with Choose…, the second with Clear.
- **One crate, no new dependencies.** The logic lives in `rigel-import::compose` (pure
  parsing, building and writing behind a `SecretSink`), the screen in the desktop's
  Connections module. There is no `rigel connections` command today, so there is no CLI
  command; adding it later is a thin wrapper over the same functions.

## YAML parser

No new dependency: `serde-saphyr` is already a workspace dependency (OpenAPI, RAML, Insomnia
and spec import use it). The alternatives:

| Crate | Why not |
|---|---|
| `serde_yaml` | Archived and unmaintained (`0.9.34+deprecated`); only in the lock file through a transitive dependency. |
| `serde_yml` | Flagged unsound and archived upstream (a RustSec advisory exists for it). |
| `serde_norway` | A maintained fork of `serde_yaml`, but still built on the C-derived `unsafe-libyaml` port and with no parsing budgets. |
| `serde-saphyr` | Pure Rust, no `unsafe` libyaml, actively developed, **built-in budgets** for depth, nodes, events, anchors, aliases, alias replay, merge keys and input size. Already vetted by `cargo deny` here. |

Alias expansion into a tree is the billion-laughs risk: `serde-saphyr` counts replayed alias
events and stops with an error, which Rigel reports as "too many anchors or aliases" (found by error variant). A YAML
syntax error shows only the line and column, never the parser's text (it can quote a
password). The
limits above are far below what a real compose file needs (a few dozen anchors at most).

## Credentials: what goes to the vault

Passwords and other credentials go to the vault; everything that is not secret stays in
the connection file. Credentials: every password, a NATS token, a MinIO access key and
secret key (`access_key_var`, `secret_key_var`). Not credentials, so plain in the file: host,
port, database name, user or username of a database or broker, region, vhost. DynamoDB Local
accepts any key; the dummy key it needs is stored the same way as a password.

## Memory

Values read from the files are held in types that overwrite their bytes when dropped
(`Redacted`, the file texts, the `.env` map, per-service environments, the parsed YAML
trees, command words). This is best effort. Copies that remain out of reach: reallocations
made by the allocator and the parser while building strings, the copy the `SecretStore`
keeps while it saves, and the operating system's file dialog remembering the last folder.
`VaultSink::exists` asks `SecretStore::contains`, which does not hand a value out. A secret
is stored with `SecretStore::set_new`, one create-only step inside the vault's own lock,
so two Rigel windows cannot overwrite each other's entry.

## Consequences

- Importing is repeatable: names are checked, so a second import of the same file lists
  every connection as already existing and writes nothing.
- A compose file with a custom name gets no override merged (Docker does the same with `-f`
  unless asked); `include:` files are not read.
- Kafka's advertised host is resolved with a system name lookup on a background thread when
  the file is read; the lookup is the only network-adjacent step, and it asks only for names
  the file itself names.
