# 0027: Connections: Default values plus per-environment overrides, one editor for every kind

Date: 2026-12-04. Status: accepted; the per-environment parts (Default plus `[env.<name>]`
sections, environment tabs, the grid) are superseded by
[0038](0038-connections-in-the-sidebar-project-scope.md). Supersedes the user-experience parts of
[0022](0022-reusable-connections.md) and [0023](0023-reusable-messaging-and-storage-connections.md);
their storage, credential and trust rules stand.

## Context

ADRs 0022 and 0023 gave every service kind one model: one named file per connection in the
collection, credentials only by reference, an `environments = [..]` tag for where it exists,
and per-environment values through `{{variables}}` in each environment file. In use this
spread one connection over many places. The host of `orders` lived in three environment files
under a generated variable name, the tag had to be kept in step by hand, and a connection
missing its values in one environment either vanished from lists or failed with a variable
error that did not say what to do. Every kind had its own editor (the database form with a
"different per environment" table, the messaging panel, the Integrations tab).

## Decision

**A connection is one named thing with Default values and per-environment overrides.**

```toml
# databases/orders.toml
kind = "postgres"
port = 5432
database = "orders"
user_var = "DB_ORDERS_USER"
password_var = "DB_ORDERS_PASSWORD"

[env.dev]
host = "localhost"

[env.prod]
host = "prod-db.internal"
```

- Top-level keys are the **Default** values. `[env.<name>]` holds only what differs in that
  environment; nested tables (`[env.prod.tls]`) merge key by key. The values used in an
  environment are its section laid over the Default values
  (`rigel_model::connection::overlay`, `rigel_db::ConnectionConfig::for_env`).
- **Required fields decide where a connection is offered.** Each kind has a small set of
  required fields (`required_fields`: a host or URL for servers, `brokers` for Kafka, `url`
  for log backends, ...). When a file has sections and the values for an environment leave a
  required field empty, the connection "isn't set up for" that environment: it is not offered
  there, and using it fails with that wording, naming the connection and the environment. It
  never falls back to another environment's values.
- **Backward compatible.** A file without `[env.*]` sections applies to every environment,
  unchanged (even when it lacks a required field, as before). The `environments = [..]` tag
  still parses and still means "exists only in these environments" (checked first, with the
  old wording). `{{variables}}` with per-environment values keep resolving at connect time.
  A test loads every connection shipped in `examples/`, `templates/` and `testenv/` and checks
  that its resolved values and availability are identical in every environment.
- **Requests reference the connection by name only.** The title-bar environment picker is the
  one switch: changing it re-resolves the connection of every open tab.
- **Secrets** stay out of files: `*_var` names only, values from secret variables, then the OS
  keychain for this collection and environment, then collection-wide, then
  `RIGEL_SECRET_<NAME>`. A section may name a different secret. Literal secrets are refused
  in sections exactly as at the top level. The sign-in prompt is "Sign in to <conn> (<env>)".
- **Safety follows the environment.** In a production environment (`env::is_production`: red,
  or named prod) a connection with sections is read-only unless that environment's own
  section sets `allow_writes = true` (a Default `allow_writes` does not carry into
  production). Every write, delete or publish there still asks for the typed confirmation
  (desktop) or `--allow-prod-writes` / `--allow-prod-publish` (CLI); `rigel db` treats a
  production environment as `--production` for such files. Files without sections keep their
  existing behaviour (their writes in production already ask first).
- **One editor layout for every kind.** Tabs `Default | <each environment> | + environment`.
  On an environment tab inherited values show greyed, overridden values bold with "Reset to
  default". Databases, messaging (Redis, AMQP, Kafka, MQTT, NATS, cloud queues), storage and
  observability share the component; only the field set differs. AMQP gets an opt-in
  "Declare queue if missing" (the existing `declare` option, default off).
- **Missing in an environment is explicit.** The desktop shows "`orders` isn't set up for
  <env>" with "Add <env> values" (opens the editor on that tab) and "Pick another
  connection"; the CLI fails with the same sentence.
- **The Connections window is a grid for the open collection**: rows are connections,
  columns environments (active first), each cell a status and a Test button. Listing other
  collections' connections there is dropped; "Copy from another collection" stays in the New
  connection form.

## Consequences

- Shared code: `rigel_model::connection` (`overlay`, `required_fields`, `Availability`,
  `set_override` / `reset_override`), `rigel_db::ConnectionConfig::{for_env, effective,
  availability}`, `KafkaProfile::load_in`.
- Existing collections, templates and examples load and resolve unchanged. Saving a
  connection from the new editor writes sections; the old "different per environment" table
  that wrote `{{<conn>_db_*}}` variables into environment files is no longer offered (files
  that use it keep working).
- A teammate still signs in once per connection and environment.
