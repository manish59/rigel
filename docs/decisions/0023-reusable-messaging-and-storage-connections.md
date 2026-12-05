# 0023: Reusable messaging, storage and observability connections

Date: 2026-12-04. Status: accepted. Follows [0022](0022-reusable-connections.md) (databases). Its user-experience parts are superseded by [0027](0027-connections-default-values-and-environment-overrides.md).

## Context

Messaging items (`[message]`, `[kafka]`) kept their connection settings inline, or picked a
per-kind file `messaging/<kind>.toml` that a whole collection had to share. Kafka profiles
lived in their own folder (`kafka/*.kafka.toml`, WF-07). Storage and observability files were
not referenced by items at all (scripts name them in `pm.storage` / `pm.logs`). Secrets came
from `*_env` keys naming any process variable (SEC-08/19), AMQP and Redis URLs could carry a
password, and nothing stopped publishing into production (DB-03, MSG-02).

## Decision

The same shape as ADR 0022, for every non-database family. One shared module,
`rigel_model::connection`, holds the rules; `rigel_model::env::is_production` is the one
production test (red, or a name with "prod" that is not preprod/non-prod).

- **Named connections, one file each.** `messaging/<name>.toml` with `kind = "amqp"` (any of
  amqp, kafka, mqtt, nats, redis, sqs, sns, pubsub, servicebus), `storage/<name>.toml`
  (s3, minio, r2, gcs), `observability/<name>.toml`. A legacy `messaging/<kind>.toml` without
  `kind` keeps working, named after its kind. Items pick one with `connection = "<name>"` in
  `[message]` / `[kafka]` (it wins over the older `profile`); scripts with
  `{ source, connection }`. Inline item fields stay supported.
- **Kafka in one place.** Kafka connections live in `messaging/` (`kind = "kafka"`, flat
  `brokers` / `sasl_*` / `tls` keys or the nested `[sasl]`/`[tls]`/`[registry]` tables).
  `kafka/<name>.kafka.toml` is still read when no `messaging/<name>.toml` exists, with a
  one-line deprecation warning.
- **No credentials in files.** `password_var`, `user_var`, `url_var`, `sasl_password_var`,
  `secret_key_var`, … name a secret; it resolves from variables, then the OS keychain (this
  collection, the environment then collection-wide), then `RIGEL_SECRET_<NAME>`. Saving a file
  with a literal secret or a password in a URL is refused; loading one still works, with a
  warning (literal top-level messaging secrets stay refused, as before). `*_env` keys load with
  a warning to use `*_var`. URLs shown or logged go through `redact_url`; `Debug` of specs
  and credential structs redacts (SEC-17).
- **One name, values per environment.** `environments = [..]` as in ADR 0022: absent or empty
  means everywhere, no active environment means every connection is usable. A tagged
  connection used elsewhere fails with the database wording: "connection `x` is not available
  in environment 'prod' (it exists in dev, staging)".
- **Lists filtered by environment and request type.** A messaging tab lists the connections of
  its kind in the active environment, plus "N more in other environments"; Kafka tabs also
  list deprecated `kafka/` files, marked.
- **Sign in, per person.** A missing `*_var` value shows "Sign in to <conn> (<env>)"; the value
  goes to the keychain for this collection and environment. The New connection form stores
  its password the same way and writes only the name (`<CONN>_PASSWORD`).
- **Trust gate.** A saved connection opens only from a fully trusted collection (outside a
  workspace counts as trusted). `insecure` from a file still needs trust or a UI choice
  (SEC-10/11); Kafka keeps `ProfileTrust`.
- **Production publishing is confirmed.** `rigel run` refuses to publish in a production
  environment (or, with no environment, through a connection tagged only for production ones)
  without `--allow-prod-publish`; the desktop asks to type the environment's name before
  Publish / Produce. Consuming and acknowledging are unchanged (MSG-01, P0-09): watching an
  AMQP queue still never acks.

## Consequences

- Every existing `messaging/`, `storage/`, `observability/` and `kafka/` file loads unchanged;
  the new fields are optional. `testenv/collection` moved its AMQP password to `password_var`.
- A teammate who pulls a collection signs in once per connection and environment.
- Storage and observability connections are still named by scripts rather than items; their
  form lives in the collection's Integrations tab.
