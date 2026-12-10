# 0039: Import connections from a Docker Compose file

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
  and the `.env` next to the file are read too, merged the way Docker does it (maps merge,
  `ports`, `expose`, `env_file` and `profiles` are added to, everything else is replaced).
  `${VAR}`, `${VAR:-default}`, `${VAR-default}`, `${VAR:+alt}`, `${VAR:?err}`, `$VAR` and
  `$$` follow Compose. **The process environment is never read**: a password in the user's
  shell must not end up in a vault by accident. A variable with no value becomes the Rigel
  variable `{{VAR}}`. `env_file` paths must stay inside the compose folder.
- **Bounded.** Files over 1 MiB are refused; YAML depth (24), node count, anchors (200),
  aliases (200), alias replay (50,000 events, 50 per anchor) and merge keys are capped; `include:`
  and `extends` are not followed (a note says so).
- **Known images only.** The image name is matched without registry, tag and digest
  (`quay.io/minio/minio:RELEASE...` is `minio/minio`). Known: PostgreSQL (also PostGIS,
  pgvector, Timescale, Bitnami), MySQL, MariaDB, SQL Server, MongoDB, Redis and Valkey,
  DynamoDB Local, Kafka (Bitnami, Confluent, Apache), RabbitMQ, NATS, Mosquitto, MinIO.
  Anything else is listed greyed as "Not a supported service" and never guessed. Mailpit,
  MailHog and smtp4dev are recognised but Rigel has no SMTP connection kind, so they are
  listed as known but not importable.
- **Preview before anything is written.** Every service is listed with its kind, address,
  user and database; each has a tick box and an editable name (refused when it clashes with
  an existing connection of any group, or with another new one). Per connection the address
  is `localhost` and the published port (default), or the compose service name and the
  container port; the second can add a `[hosts]` alias (`service -> 127.0.0.1`) to the
  active environment's personal overlay (`environments/.local/<env>.toml`, never the system
  hosts file). A Kafka broker whose advertised host this computer cannot find says so in
  plain words and offers the same alias. Services whose profiles are not active (`COMPOSE_PROFILES`
  in `.env`) are shown, marked, and unticked.
- **Secrets.** A password found in the file goes into the project vault under
  `<CONNECTION>_PASSWORD` (`_TOKEN` for a NATS token) and the file holds only
  `password_var`. A password that is a bare unset `${VAR}` becomes `password_var = "VAR"`
  (resolved from the environment's secret variable VAR, like any other secret). A password
  that has an unset variable inside longer text is not stored; a note says to set it. Images
  with a documented default login (RabbitMQ `guest`, MinIO `minioadmin`) and DynamoDB Local
  (any key) store that default the same way, and the preview says so. Values are held in a type
  whose `Debug` prints nothing, and are never logged.
- **Writing.** Secrets first, then files, create-only, through the connection save checks
  (valid name, no credential in the file). If anything fails the files and secrets of that
  call are removed again. Hence no half-imported state.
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
events and stops with an error, which Rigel reports as "too many anchors or aliases". The
limits above are far below what a real compose file needs (a few dozen anchors at most).

## Consequences

- Importing is repeatable: names are checked, so a second import of the same file lists
  every connection as already existing and writes nothing.
- A compose file with a custom name gets no override merged (Docker does the same with `-f`
  unless asked); `include:` files are not read.
- Kafka's advertised host is resolved with a system name lookup on a background thread when
  the file is read; the lookup is the only network-adjacent step, and it asks only for names
  the file itself names.
