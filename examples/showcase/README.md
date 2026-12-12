# Rigel showcase

One collection, one folder per kind of test Rigel supports. Every request has comments
and real assertions. The full walkthrough, with sample output, is in
[`docs/testing-guide.md`](../../docs/testing-guide.md).

| Folder | What it shows |
|---|---|
| `01-basics` | status, headers, response time, text and JSON bodies, arrays, types, negative assertions |
| `02-schema` | JSON Schema validation |
| `03-chaining` | login, save a token, authenticated calls, reuse an extracted id |
| `04-data-driven` | one iteration per CSV or JSON row (`rigel.iterationData`) |
| `05-hooks-fixtures` | setup/teardown hooks, `before_all`/`after_all`, `rigel.fixtures`, seeded `rigel.faker`, `rigel.run.id` |
| `06-resilience` | `rigel.eventually`, retries and flaky marking, quarantine |
| `07-auth` | bearer, basic, API key, JWT scheme, `rigel.jwt`, negative auth checks |
| `08-end-to-end` | mail, webhook and SMS capture, `rigel.mail`, `rigel.webhook`, `rigel.sms`, `rigel.otp` |
| `09-infrastructure` | `rigel.dns`, `rigel.tcp`, `rigel.tls` |
| `10-database` | the database connection and `rigel db` (see below) |
| `11-graphql-cookies-more` | GraphQL, cookies, `rigel.sendRequest`, visualizer |
| `12-mock` | saved examples served by `rigel mock` |
| `99-failures-demo` | intentionally failing tests (quarantined, so a normal run stays green) |

## Run it

The requests call `{{base}}`. The test in `crates/rigel-cli/tests/showcase.rs` starts a fake
app and runs everything offline:

```sh
cargo test -p rigel-cli --test showcase
```

To run the collection yourself, point `base` at an app that implements the same endpoints
(or at that fake app), then:

```sh
# Everything (folder 08 needs --capture; it starts the SMTP/webhook/SMS catchers)
rigel run examples/showcase --env local --capture --seed 42 \
  --before-all examples/showcase/scripts/before-all.js \
  --after-all examples/showcase/scripts/after-all.js \
  -r cli -r html -r junit -r json

# One folder
rigel run examples/showcase --env local --folder 06-resilience

# Data-driven: one iteration per row
rigel run examples/showcase --env local --folder 04-data-driven -d examples/showcase/data/users.csv
rigel run examples/showcase --env local --folder 04-data-driven -d examples/showcase/data/users.json

# See the failures demo as real failures
rigel run examples/showcase --env local --folder 99-failures-demo --no-quarantine

# Mock server from saved examples
rigel mock examples/showcase --port 4010
rigel run examples/showcase --folder 12-mock --env-var base=http://127.0.0.1:4010
```

## Negative auth tests (generated)

```sh
rigel test auth examples/showcase --as local --folder 07-auth/01-bearer.req.toml
```

It replays the request without credentials, with a malformed token and with an expired token,
and expects each to be refused (401, 403 or 404).

## Database (`10-database`)

`connections/databases/local.toml` is a SQLite connection (`database = "{{db_file}}"`). It is read-only unless
you pass `--allow-writes`. `rigel.db` inside scripts is not available yet (another lane is building
it), so today the database is checked from the command line:

```sh
# Create and seed (writes need --allow-writes)
rigel db query examples/showcase local -e local --env-var db_file=./showcase.db \
  --file examples/showcase/db/schema.sql --allow-writes
rigel db query examples/showcase local -e local --env-var db_file=./showcase.db \
  --file examples/showcase/db/seed.sql --allow-writes

# Read it back
rigel db list examples/showcase
rigel db query examples/showcase local -e local --env-var db_file=./showcase.db \
  --sql "SELECT id, name, role FROM users ORDER BY id"
rigel db schema examples/showcase local -e local --env-var db_file=./showcase.db

# Machine-readable, for any language
rigel --json db query examples/showcase local -e local --env-var db_file=./showcase.db \
  --sql "SELECT count(*) AS n FROM users"
```
