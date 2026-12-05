# 0022: Reusable named connections: in the collection, without credentials

Date: 2026-12-04. Status: accepted (databases done; messaging, storage and observability follow). Its user-experience parts (tags, per-environment variables, lists) are superseded by [0027](0027-connections-default-values-and-environment-overrides.md).

## Context

A user created a Postgres connection in the scratch collection, saved the requests into
"My API", and the item kept naming `postgres` while the file stayed behind in scratch. Each
database tab also loaded its connection list once, so a connection saved in one tab was
invisible in another. Connection files held the user name in clear text, and teammates who
pulled a collection had no flow to fill in their own credentials. Environments could change a
connection's values (`{{<conn>_db_host}}` per environment) but not say where a connection
exists at all, so a production connection was offered while working in dev.

## Decision

One model for every service kind that connects somewhere:

- **Named connections live in the collection**, one file per connection
  (`databases/<name>.toml` today), shareable through git (ADR 0019). Every item of the right
  kind can use every connection of its collection; lists refresh whenever a connection is saved
  anywhere, a tab is shown, or a connection list or dropdown opens.
- **No credentials in files.** A file names secrets, never holds them: `user_var`,
  `password_var` and `url_var` name a secret variable or keychain entry. Values come from secret
  variables, then the OS keychain (scope of the collection, then per environment, then
  collection-wide), then `RIGEL_SECRET_<NAME>` for CI only (no bare process variables, SEC-08).
  The desktop form writes `user_var = "DB_<NAME>_USER"` and stores the typed user name with the
  password; literal `user = ".."` still parses (older files, hand-written CLI setups). Debug
  output of resolved specs redacts secrets (SEC-17).
- **Sign in, per person.** When the active environment has no value for a connection's
  `*_var`, Connect/Run asks "Sign in to <conn> (<env>)" with those fields only; Save stores
  them in the keychain for this collection and environment and connects. This is how a teammate
  who pulled the collection fills in their own credentials.
- **One name, values per environment.** `environments = ["dev", "staging"]` says where a
  connection exists; absent or empty means every environment. Lists and dropdowns show the
  connections of the active environment plus "N more in other environments". Resolving a tagged
  connection anywhere else fails, in the app, `rigel db` and `rigel run`, with the connection
  name and where it exists. Per-environment values keep using `{{variables}}` in each
  environment file (non-secret) and per-environment keychain entries (secret).
- **Filtered by request type.** A database item lists database kinds only; a messaging item
  will list messaging kinds only, and so on.
- **Trust gate.** Nothing connects from a collection that is not fully trusted (a connection
  file can name any host, SSH bastion or secret). Saving a connection (files only) is allowed.
- **Moving requests moves their connections.** Saving scratch requests into a collection copies
  the connection files they use, the environment values of their variables and their keychain
  entries; nothing in the target is overwritten (a different file of the same name makes
  `<name>-2`, whose generated variable names follow, and the items are rewritten).

## Later: messaging, storage, observability

`messaging/*.toml`, `storage/*.toml` and `observability/*.toml` move to the same shape in their
own lane (see the ADR on reusable messaging and storage connections): an `environments` tag
with the same spelling, `*_var` credential names resolved the same way, request-type filtering
and the sign-in prompt. Until then note that `messaging/amqp.toml` (and Redis) accept a URL
that may carry credentials inline (`amqp://user:pass@host`); the migration replaces it with a
`url_var`, and the secret scanner keeps flagging such URLs in the meantime. Kafka profiles,
which keep SASL settings per profile, follow the same rules.

## Consequences

- Existing `databases/*.toml` files load unchanged; the two new fields are optional.
- A collection pulled from git connects only after each person signs in once per environment.
- Copying a connection from another collection (beyond scratch) is not built yet; a form action
  "Copy from another collection…" that never copies secrets is the planned follow-up.
