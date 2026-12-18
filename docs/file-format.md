# Rigel file format (for AI agents and people)

Every file an agent may write in a Rigel project, with examples. Rigel's main job is
**cross-service testing**: call an API, use its result to query the database, then use those
results to check Kafka or Redis. You (Claude Code, any MCP client, a person) write these tests
as plain TOML files; the user sees them in the Rigel app, edits them, runs them and commits
them with their own git tool.

Check what you wrote with `rigel validate .` (or the MCP tool `validate`): every problem comes
back as `file:line: level[code]: message` with a fix hint, and the exit code is 1 when there is
an error.

## Rules that are never negotiable

1. **No secret values in any file.** Files hold names, not values (ADR 0030). Write `{{name}}`
   and add `name` to every environment with `secret = true` and an empty value; the user puts
   the value in the OS keychain (Rigel's environment editor) or `RIGEL_SECRET_<NAME>` in CI.
   Connection files name their secrets with `*_var` keys (`password_var = "ORDERS_DB_PASSWORD"`).
   `rigel validate` and the MCP write tools refuse literal secrets.
2. **SQL values go in `params`.** Use the driver's placeholder (`$1` PostgreSQL, `?` MySQL and
   SQLite, `@P1` SQL Server) and list values in `params = ["{{order_id}}"]`. A `{{variable}}`
   inside `sql` is SQL injection; the run refuses it.
3. **Variables come from one place.** A `{{name}}` is looked up in: run values (what earlier
   steps set with `rigel.environment.set` or `[[extract]]`), then the CSV/JSON data row, then the
   selected environment. There are no collection variables or globals. A variable you use must
   be in **every** environment file (values may differ) unless an earlier step sets it.
4. **Connections are referenced by file name.** `connection = "orders-db"` means
   `connections/databases/orders-db.toml`. Create the file if it does not exist.
5. **Prefer Python** for scripts (`lang = "python"`), unless the project already uses JavaScript.

## Layout

```text
shop/                                  project root = one app = one git repository
  rigel-project.toml                   name, id, selected environment
  AGENTS.md                            short notes for agents (points here)
  environments/                        the only place for variables
    local.toml
    staging.toml
    .local/                            personal values, git-ignored (never write here)
  connections/
    databases/orders-db.toml           postgres, mysql, sqlite, mssql, mongodb, redis, dynamodb
    databases/cache.toml
    messaging/events.toml              kafka, amqp, redis, sqs, sns, nats, mqtt, ...
    storage/  observability/           s3/minio; loki, jaeger, ...
  collections/
    orders/                            one service = one collection
      rigel.toml                       collection name, shared auth and scripts
      checkout/                        a folder = a test (steps run in `seq` order)
        folder.toml                    optional: display name, setup/teardown
        01-login.req.toml              one item per file
        02-create-order.req.toml
      data/orders.csv                  optional test data rows (columns become variables)
```

Never write under `.rigel/` or `environments/.local/`.

## `rigel-project.toml`

```toml
name = "Shop"
id = "0c4b1e5a2f3d4e6f8a9b0c1d2e3f4a5b"   # random, created once; keep it as it is
environment = "local"                     # the selected environment
```

## Environments: `environments/<name>.toml`

```toml
name = "staging"
# color = "red"        # red (or a name containing "prod") marks production: writes and
#                      # publishes are refused there unless the user allows them

[[variables]]
key = "base_url"
value = "https://staging.shop.example"

[[variables]]
key = "user_email"
value = "qa@shop.example"

[[variables]]
key = "user_password"
value = ""              # never the value: the user stores it in the keychain
secret = true
```

Optional per variable: `description = "..."`, `enabled = false`.
Keep the same keys in every environment file.

## Connections: `connections/<family>/<name>.toml`

The file name (without `.toml`) is the connection's name. No credentials: name them with
`*_var` keys, which resolve from variables, the OS keychain, then `RIGEL_SECRET_<NAME>`.

```toml
# connections/databases/orders-db.toml
kind = "postgres"                 # postgres, mysql, mariadb, sqlite, mssql, mongodb, redis, dynamodb
host = "{{orders_db_host}}"       # {{variables}} come from the selected environment
port = 5432
database = "orders"
user = "app"                      # or user_var = "ORDERS_DB_USER"
password_var = "ORDERS_DB_PASSWORD"
# allow_writes = true             # read-only by default
# environments = ["local", "staging"]   # where it exists (absent: everywhere)

# One set of values per connection (ADR 0038). What differs per environment is a
# {{variable}} (above); `[env.<name>]` sections are refused.
```

```toml
# connections/databases/cache.toml
kind = "redis"
host = "localhost"
port = 6379
# password_var = "CACHE_PASSWORD"
```

```toml
# connections/databases/local.toml (SQLite: database is the file path)
kind = "sqlite"
database = "./data/app.db"
```

```toml
# connections/messaging/events.toml
kind = "kafka"
brokers = "localhost:9092"
# sasl_mechanism = "scram-sha-256"
# sasl_username = "app"
# sasl_password_var = "KAFKA_PASSWORD"
```

```toml
# connections/messaging/rabbit.toml
kind = "amqp"
url = "amqp://app@{{rabbit_host}}:5672"   # only the user in the URL
password_var = "RABBIT_PASSWORD"
```

## Collection: `collections/<service>/rigel.toml`

```toml
name = "Orders"
format = 1
description = "Order service: create, pay, ship"

# Optional: auth every item inherits (items may override with their own [auth]).
[auth]
type = "bearer"
token = "{{token}}"
```

## Folder: `folder.toml` (optional)

```toml
name = "Checkout flow"
seq = 1                   # order among siblings: folders and items in one folder share ONE ordering (seq, then name)

[scripts.setup]           # once before the folder's items; teardown runs even after failures
lang = "python"
code = '''
rigel.environment.set("order_ref", "it-" + rigel.faker.uuid())
'''

# Rigel's own test services, started for a run of this folder and stopped after it, so a
# stateful mock starts fresh every run (ADR 0048). Only these two kinds; nothing else starts.
[[fixtures]]
kind = "mock"                          # rigel mock: a collection folder of examples or an OpenAPI file
source = "mocks/orders-api"            # relative to the project root
port = 4010                            # loopback; point the environment's base_url at it
faults = ["POST /orders=status:429@1"] # optional: rigel mock --fault rules (@1: first call only)

[[fixtures]]
kind = "service"
name = "mail"                          # mail, sms, webhooks or oidc (services/services.toml)
```

Fixtures start only in trusted projects; unknown keys, kinds or values are errors. The
validation guide's "Fixtures" part has the details and the MCP tools (`start_fixtures`,
`reset_fixtures`, `stop_fixtures`).

## Items: `*.req.toml`

Common keys: `name` (required), `seq` (run order inside the folder; a sub-folder's `seq` and the items' `seq` are sorted together, ties by name), `kind` (`http` when
absent; `db`, `message`, `kafka`, `graphql`, `websocket`, `grpc`, ...), `docs`, `[scripts.*]`,
`[[extract]]`.

### HTTP

```toml
name = "Create order"
seq = 2
method = "POST"
url = "{{base_url}}/orders"

[[params]]                 # query string (already URL-encoded)
key = "notify"
value = "false"

[[headers]]
key = "Idempotency-Key"
value = "{{order_ref}}"

[auth]                     # bearer | basic | api_key | oauth2 | aws_sigv4 | digest | ... | none
type = "bearer"
token = "{{token}}"        # always a {{variable}}, never the token itself

[body]                     # json | raw | form_urlencoded | multipart | graphql | binary
type = "json"
text = '''
{"sku": "B-2", "quantity": 1, "ref": "{{order_ref}}"}
'''

[[extract]]                # no-code: response value -> run value for later steps
name = "order_id"
from = "json"              # json | header | regex | status
path = "id"                # data.items[0].id style
```

Other auth shapes: `type = "basic"` with `username`, `password = "{{password}}"`;
`type = "api_key"` with `key = "X-Api-Key"`, `value = "{{api_key}}"`, `location = "header"`.

OAuth 2.0 with a certificate or private key instead of a client secret (`private_key_jwt`,
RFC 7523). Rigel signs a fresh, 5-minute assertion for every token request. The file
names the secret that holds the key and never contains the key itself:

```toml
[auth]
type = "oauth2"
grant = "client_credentials"
token_url = "https://login.microsoftonline.com/{{tenant_id}}/oauth2/v2.0/token"
client_id = "{{client_id}}"
client_auth = "private_key_jwt"
client_key_var = "ENTRA_APP_CERT"            # PKCS#12 (base64) or PEM key + certificate
client_key_password_var = "ENTRA_APP_CERT_PASSWORD"
scope = "https://graph.microsoft.com/.default"
# assertion_alg = "RS256"                    # RS256 (RSA default) | PS256 | ES256 (EC default)
# assertion_audience = "..."                 # default: token_url
```

- `client_key_var` and `client_key_password_var` are bare variable names, with no
  `{{ }}`. Each must be a variable with `secret = true` and an empty value in every
  environment. The value comes from the OS keychain, a vault reference, or
  `RIGEL_SECRET_<NAME>` in CI. `validate` refuses a name that is not secret, and the
  secret scanner refuses a PEM or base64 key written in any file.
- **Entra ID**: register the certificate on the app. Rigel sends `x5t` (SHA-1) and
  `x5t#S256` from the certificate in the PEM or PKCS#12. One key can serve several
  scopes (for example Graph and Power BI). Each scope gets its own cached token.
- **Google service accounts and Salesforce**: use `grant = "jwt_bearer"` (the assertion
  is the grant). `client_id` is the service-account e-mail (Salesforce: the consumer key),
  `subject = "user@example.com"` impersonates a user where the provider allows it, and
  `scope` also goes into the assertion. Leave `client_secret` empty.
- **Okta, Auth0, Keycloak**: `private_key_jwt` with the token URL as audience (the default).
- Run results record which identity read the system (client id, key thumbprint and scope),
  never the key or the token.

### Database query: `kind = "db"`

```toml
name = "Order row is NEW"
seq = 3
kind = "db"

[db]
connection = "orders-db"
sql = "SELECT status, total_cents FROM orders WHERE id = $1"
params = ["{{order_id}}"]
```

`params` are strings with `{{variables}}`; one per placeholder, in order. Statements that
write (`INSERT`, `UPDATE`, `DELETE`, ...) need `allow_writes = true` on the connection and are
refused in production.

NoSQL connections (MongoDB, Redis, DynamoDB) take a JSON document after `SELECT`; a
`{{variable}}` inside it is inserted as an escaped JSON string:

```toml
[db]
connection = "cache"
sql = 'SELECT {"op": "get", "target": "order:{{order_id}}"}'          # Redis GET
# sql = 'SELECT {"op": "hgetall", "target": "cart:{{user_id}}"}'      # Redis hash
# sql = 'SELECT {"op": "find", "target": "orders", "args": {"filter": {"ref": "{{order_ref}}"}}}'  # MongoDB
```

The item's response is `{"kind": "db", "rows": [{...}, ...], "count": N}` (or `"affected"`
for writes).

### Message wait or publish: `kind = "message"`

```toml
name = "OrderCreated event"
seq = 4
kind = "message"

[message]
source = "kafka:order-events"     # kafka:<topic>, sqs:<queue url>, redis:channel:<name>,
                                  # redis:stream:<name>, amqp:<queue>, nats:<subject>, mqtt:<topic>
connection = "events"             # connections/messaging/events.toml

[message.wait]
from = "earliest"                 # kafka: read from the start of the topic, filtered below
timeout_ms = 10000

[message.wait.filter]             # any combination
json_path = "$.order_id"
json_value = '"{{order_id}}"'     # JSON text: a string in quotes, a number without
# key = "{{order_id}}"
# body_contains = "OrderCreated"
```

To publish instead of waiting:

```toml
[message.publish]
value = '{"type": "order.paid", "order_id": "{{order_id}}"}'
key = "{{order_id}}"
```

The response is `{"kind": "message", "messages": [{"key", "body", "json", "headers"}], "count": N}`.
Pub/sub sources (Redis channels, NATS, MQTT) drop messages nobody listens to: call
`rigel.messages.listen("<source>")` in the pre-request script of the step that triggers the event.

### Kafka produce or consume: `kind = "kafka"`

```toml
name = "Consume the order record"
kind = "kafka"

[kafka]
topic = "orders"
connection = "events"

[kafka.consume]
from = "earliest"
limit = 1
timeout_ms = 15000

[kafka.consume.filter]
key = "{{order_id}}"
```

For producing, set `key` and `value` under `[kafka]` and leave out `[kafka.consume]`.

## Validation protocols: requirements, `[validation]`, manual steps

For regulated systems (GxP, SOX) a project lists what the system must do and links each test
to those requirements. A person approves the files in a pull request; Rigel reports what is
covered. Everything is plain text in the project.

`requirements.toml` at the project root:

```toml
[[requirement]]
id = "REQ-001"                 # unique; tests cite it
text = "Orders table never holds two rows with the same order_id."
risk = "high"                  # low | medium | high (required)
source = "URS v2 §4.1"         # optional free text
```

Any item (`*.req.toml`, including `db`, `message` and `kafka` kinds) may carry a `[validation]`
table:

```toml
[validation]
verifies = ["REQ-001"]         # requirement ids
risk = "high"                  # optional: low | medium | high
phase = "OQ"                   # optional: IQ | OQ | PQ
expected = "Query returns zero duplicate order_id values."   # plain English
```

A **manual step** is a person's task, never sent by Rigel. Name the file `*.manual.toml`
(`kind = "manual"` is implied; it may also be set in a `*.req.toml`):

```toml
# collections/finance/05-check-dashboard.manual.toml
kind = "manual"
name = "Dashboard shows yesterday's totals"
instructions = """
1. Open the Finance dashboard in prod.
2. Compare the total with the evidence from step 04.
"""

[validation]
verifies = ["REQ-007"]
phase = "PQ"
expected = "Totals match to the cent."
```

`rigel run` lists a manual step as `manual — not run` (skipped, not a failure).
`rigel validate` on a project root also checks traceability: an id in `verifies` that is not in
`requirements.toml` is an error (`unknown-requirement`); a requirement no test verifies is a
warning (`untested-requirement`); a high-risk requirement verified only by manual steps is a
warning (`manual-only-high-risk`); a broken `requirements.toml` (bad risk, missing field,
duplicate id) is an error (`requirements`) with its line.

## Scripts

```toml
[scripts.pre_request]      # before the item runs
lang = "python"
code = '''
rigel.environment.set("order_ref", "it-" + rigel.faker.uuid())
'''

[scripts.tests]            # after it ran: assertions and values for later steps
lang = "python"
code = '''
@rigel.test("returns 201 Created")
def _():
    assert rigel.response.code == 201, rigel.response.text()

body = rigel.response.json()
rigel.environment.set("order_id", body["id"])   # run value: {{order_id}} in later steps
'''
```

Hooks: `pre_request` and `tests` on items; `setup` and `teardown` on folders and the
collection. `lang` is `"python"` or `"js"`. Use `'''...'''` (literal multi-line strings) for
code so backslashes and quotes stay as written.

**`rigel` and `pm` are the same object.** Scripts reach the API as `rigel` (Rigel's own name,
used in everything Rigel writes and documents) or as `pm`, its Postman name, kept so imported
Postman collections run (with the differences listed below): `rigel === pm` in JavaScript, `rigel is pm` in Python, and
one script may use both. Write `rigel.` in new tests. Exporting to Postman rewrites `rigel.` to
`pm.` (outside strings and comments). `rigel.rigel` (= `pm.rigel`) is the code-first client of
`rigel test` files, whose `send`, `setVar`/`set_var` and `getVar`/`get_var` are also on `rigel`
itself (`rigel.send("users/get")`); in a `rigel test` file `rigel.request(...)` also sends an
ad-hoc request.

JavaScript scripts are not ES modules: never write `import` (`import random` fails). In JavaScript use `require()` with lodash, moment, crypto-js, uuid, chai, ajv, tv4, xml2js, csv-parse or cheerio. For random data use `Math.random()` or `rigel.faker`, or `{{$randomInt}}` / `{{$guid}}` in request fields.

Python scripts may import only these modules (ADR 0046):

- Rigel's own: `json`, `rigel`, `sys` (a stub), `builtins`, and the collection's
  `scripts/lib/<name>.py` as `lib.<name>`.
- Standard modules that only compute: `re`, `string`, `textwrap`, `difflib`, `unicodedata`,
  `hashlib`, `hmac`, `base64`, `binascii`, `datetime`, `math`, `statistics`, `decimal`,
  `fractions`, `itertools`, `functools`, `collections` (and `collections.abc`), `operator`,
  `csv`, `urllib.parse` (and `urllib` for it), `io` (only `StringIO` and `BytesIO`) and
  `time` (only `time()`, `localtime()`, `gmtime()`, `strftime()` and `struct_time`; no
  `sleep`).

Anything else (`os`, `random`, `requests`, `pathlib`, ...) raises an `ImportError` that lists
the allowed modules, and `open()` does not exist; `rigel validate` reports both before a run
(`script-import`, `script-open`). For random data use `rigel.faker`. `datetime.strptime` is not
available: use `datetime.fromisoformat` or `re`. The modules come from
[RustPython](https://github.com/RustPython/RustPython) and behave like CPython's except where
RustPython differs.

Python API (JavaScript has the same in camelCase, with `await` for `rigel.db` and `rigel.messages`):

| Call | What it does |
|---|---|
| `@rigel.test("name")` / `rigel.test("name", fn)` | Record a passing or failing check; use plain `assert` inside. |
| `rigel.expect(x).to.equal(y)` | Chai-style assertions (`.to.include`, `.to.be.above`, ...). |
| `rigel.response.code`, `.json()`, `.text()`, `.headers.get("x")`, `.response_time` | The item's result (HTTP response, or the db/message JSON above). |
| `rigel.environment.set("k", v)` | Set a run value for later steps (never written to a file). |
| `rigel.variables.get("k")` | Read a value through the normal lookup. |
| `rigel.db.query(conn, sql, params)` / `.one(...)` / `.exec(...)` | Rows as dicts; `one` fails unless exactly one row. |
| `rigel.db.get(conn, key)` / `rigel.db.find(conn, collection, filter)` | Redis GET / MongoDB find. |
| `rigel.messages.listen(source)` | Start buffering a source now (call before the trigger). |
| `rigel.messages.wait_for(source=..., match={...}, timeout=10000, profile="events")` | Wait for a matching message; `match` keys: `key`, `body_contains`, `json: {"path": "$.x", "value": ...}`, `header`. Returns `{key, body, json, headers}`. |
| `rigel.eventually(fn, timeout=5000, interval=250)` | Retry `fn` until it stops raising. |
| `rigel.faker.email()`, `.uuid()`, `.name()`, `.int(lo, hi)`, `.word()`, `.digits(n)`, `.string(n)`, `.choice(list)` | Seeded fake data (`.digits(12)` makes a numeric code, `.string(8)` an alphanumeric one). |
| `rigel.run.email("buyer")` | An address unique to this run. |
| `print(...)` | Script output (shown in the app and in `run` results). |

### Differences from Postman

Most Postman scripts run as they are. These do not behave as in Postman (checked against the
JavaScript `pm` object in `crates/rigel-script/src/prelude.js`):

- `pm.environment.set`, `pm.collectionVariables.set` and `pm.globals.set` set run values only.
  They last for the run and are never saved to the environment (ADR 0030). Put lasting values
  in an environment file.
- `pm.response.cookies` does not exist; `pm.response.cookies.get("x")` throws. Use
  `pm.cookies` instead.
- `pm.request.body` is always `mode: "raw"` (`raw`, `toString()`, `update()`).
  `pm.request.body.urlencoded` and `pm.request.body.formdata` are undefined.
- `pm.response.to.have.jsonBody(path)` splits the path on `.` only, so a path such as
  `items[0].id` does not match. Use `pm.response.json()` and plain JavaScript instead.

If an imported script fails on something not listed here, please
[report it](https://github.com/manish59/rigel/issues).

## A complete cross-service test (Python)

Login, create an order (saves `order_id`), check the row in PostgreSQL with a bound
parameter, wait for the Kafka event, then check the Redis cache. Files under
`collections/orders/checkout/`; the project has `connections/databases/orders-db.toml`
(postgres), `connections/databases/cache.toml` (redis), `connections/messaging/events.toml`
(kafka), and every environment has `base_url`, `user_email` and secret `user_password`.

`folder.toml`:

```toml
name = "Checkout: API -> DB -> Kafka -> Redis"
```

`01-login.req.toml`:

```toml
name = "Log in"
seq = 1
method = "POST"
url = "{{base_url}}/auth/login"

[body]
type = "json"
text = '{"email": "{{user_email}}", "password": "{{user_password}}"}'

[scripts.pre_request]
lang = "python"
code = '''
# Buffer order events from now on, so the wait in step 4 cannot miss them.
rigel.messages.listen("kafka:order-events")
'''

[scripts.tests]
lang = "python"
code = '''
@rigel.test("login succeeds")
def _():
    assert rigel.response.code == 200, "status " + str(rigel.response.code)

rigel.environment.set("token", rigel.response.json()["access_token"])
'''
```

`02-create-order.req.toml`:

```toml
name = "Create order"
seq = 2
method = "POST"
url = "{{base_url}}/orders"

[auth]
type = "bearer"
token = "{{token}}"

[body]
type = "json"
text = '{"sku": "B-2", "quantity": 2, "ref": "{{order_ref}}"}'

[scripts.pre_request]
lang = "python"
code = '''
rigel.environment.set("order_ref", "it-" + rigel.faker.uuid())
'''

[scripts.tests]
lang = "python"
code = '''
body = rigel.response.json()

@rigel.test("order is created")
def _():
    assert rigel.response.code == 201, rigel.response.text()
    assert body["status"] == "NEW"

rigel.environment.set("order_id", body["id"])
'''
```

`03-order-row.req.toml`:

```toml
name = "Order row in the database"
seq = 3
kind = "db"

[db]
connection = "orders-db"
sql = "SELECT id, status, quantity, ref FROM orders WHERE id = $1"
params = ["{{order_id}}"]

[scripts.tests]
lang = "python"
code = '''
rows = rigel.response.json()["rows"]

@rigel.test("exactly one row, as created")
def _():
    assert len(rows) == 1, "rows: " + str(len(rows))
    assert rows[0]["status"] == "NEW"
    assert rows[0]["quantity"] == 2
    assert rows[0]["ref"] == rigel.variables.get("order_ref")
'''
```

`04-order-event.req.toml`:

```toml
name = "OrderCreated on Kafka"
seq = 4
kind = "message"

[message]
source = "kafka:order-events"
connection = "events"

[message.wait]
from = "earliest"
timeout_ms = 10000

[message.wait.filter]
json_path = "$.order_id"
json_value = '"{{order_id}}"'

[scripts.tests]
lang = "python"
code = '''
msgs = rigel.response.json()["messages"]

@rigel.test("the event carries the order")
def _():
    assert len(msgs) == 1, "no OrderCreated event"
    event = msgs[0]["json"]
    assert event["type"] == "order.created"
    assert event["quantity"] == 2
'''
```

`05-cache.req.toml`:

```toml
name = "Order cached in Redis"
seq = 5
kind = "db"

[db]
connection = "cache"
sql = 'SELECT {"op": "get", "target": "order:{{order_id}}"}'

[scripts.tests]
lang = "python"
code = '''
import json

rows = rigel.response.json()["rows"]

@rigel.test("the cache holds the new order")
def _():
    assert len(rows) == 1 and rows[0] is not None, "key order:" + rigel.variables.get("order_id") + " not found"
    assert "NEW" in json.dumps(rows[0])
'''
```

Run it: `rigel run collections/orders -e local` (or the MCP tool `run` with
`path = "checkout"`). Each step shows pass/fail, the failing assertion, its output and an
end-to-end timeline (database queries and message waits).

The same checks fit in one HTTP item's tests when you prefer fewer files:

```python
order_id = rigel.response.json()["id"]
row = rigel.db.one("orders-db", "SELECT status FROM orders WHERE id = $1", [order_id])
assert row["status"] == "NEW"
event = rigel.messages.wait_for(source="kafka:order-events", profile="events",
                             match={"json": {"path": "$.order_id", "value": order_id}}, timeout=10000)
assert event["json"]["type"] == "order.created"
cached = rigel.db.get("cache", "order:" + str(order_id))
assert cached is not None
```

## Over MCP

`rigel mcp <project root> --trust <project root>` serves these tools (secret-blind: names only,
never values; without `--trust`, `run` executes no scripts and reaches no database or broker):

| Tool | Use |
|---|---|
| `project_overview` | Environments (variable names), connections (name, kind, family), collections, folders and items. Start here. |
| `create_item` | Write one item from TOML text (`toml`) or a JSON object (`item`) into `folder`. Validated first. |
| `update_item` | Replace an existing item by its `path`. |
| `create_cross_test` | Write a folder of numbered steps (`http`, `db`, `message`, `redis`) with Python scripts; `save: [{var, path}]` passes values to later steps, `expect: [{path, equals}]` checks them. `http` steps take `params` (`[{"key", "value"}]` query parameters) and `auth` (the item `[auth]` object), validated like items. |
| `start_fixtures` / `reset_fixtures` / `stop_fixtures` | Start a folder's `[[fixtures]]` for the session, put them back to a fresh state, stop them. Runs start and stop fixtures themselves; trusted projects only. |
| `create_connection` | Write `connections/<family>/<name>.toml` from `kind` and a `settings` object. Credentials only as `*_var` names; literal secrets, passwords in URLs and `allow_writes` are refused. Returns the secret names the user must set. |
| `test_connection` | Check a connection in an environment: databases are opened (connect, log in, ping); brokers, storage and log backends get a TCP reachability check. Trusted projects only. |
| `validate` | The `rigel validate` report. |
| `run` | Run an item or folder; per step: ok, status, what was sent, failing assertions, output, timeline. |

A `create_cross_test` call for the example above:

```json
{
  "folder": "checkout",
  "name": "Checkout: API -> DB -> Kafka -> Redis",
  "steps": [
    {"type": "http", "name": "Log in", "method": "POST", "url": "{{base_url}}/auth/login",
     "json": {"email": "{{user_email}}", "password": "{{user_password}}"},
     "expect_status": 200, "save": [{"var": "token", "path": "access_token"}]},
    {"type": "http", "name": "Create order", "method": "POST", "url": "{{base_url}}/orders",
     "headers": {"Authorization": "Bearer {{token}}"}, "json": {"sku": "B-2", "quantity": 2},
     "expect_status": 201, "save": [{"var": "order_id", "path": "id"}]},
    {"type": "db", "name": "Order row", "connection": "orders-db",
     "sql": "SELECT status FROM orders WHERE id = $1", "params": ["{{order_id}}"],
     "expect_rows": 1, "expect": [{"path": "status", "equals": "NEW"}]},
    {"type": "message", "name": "OrderCreated", "source": "kafka:order-events", "connection": "events",
     "match": {"json_path": "$.order_id", "equals": "{{order_id}}"},
     "expect": [{"path": "type", "equals": "order.created"}]},
    {"type": "redis", "name": "Order cached", "connection": "cache", "key": "order:{{order_id}}",
     "expect": [{"contains": "NEW"}]}
  ]
}
```

Paths in `expect` and `save`: HTTP looks into the JSON body, `db` and `redis` into the first
row, `message` into the JSON payload (`$key` and `$body` for the key and raw body).

## What `rigel validate` reports

| Code | Meaning |
|---|---|
| `toml` | Not valid TOML (line of the error). |
| `schema` | A value of the wrong type or an unknown variant (`kind`, `type`, `from`). |
| `unknown-key` | A key Rigel does not read, usually a typo (`query` for `sql`). |
| `script-lang` | `lang` other than `python` or `js`. |
| `script-import` | A Python script (in `[scripts.*]` or `scripts/lib/*.py`) imports a module the sandbox does not provide (error, with line and the allowed list). |
| `script-open` | A Python script calls `open(`: scripts have no file access (error, with line). |
| `kind` | A kind without its section or a required field (`[db]` without `sql`). |
| `missing-connection` | An item names a connection with no file in `connections/`. |
| `sql-variable` | `{{variable}}` inside SQL text. |
| `params-count` | Placeholders and `params` disagree, or the wrong placeholder style for the driver. |
| `missing-variable` | A `{{name}}` no environment defines and no earlier step sets (error), or one some environments lack (warning). |
| `secret` | A literal credential in a file. A short paging cursor (`continuationToken = "2026-12-03%7C1"`) is not one. A person (never an agent) may mark a field as not secret in `not-secret.toml` (`[[not_secret]] path, key, reason`); `validate` lists every such override. |
| `requirements` | `requirements.toml` does not load: bad `risk`, missing `id`/`text`/`risk`, duplicate id (error, with line). |
| `unknown-requirement` | A `[validation] verifies` id that is not in `requirements.toml` (error). |
| `untested-requirement` | A requirement no test verifies (warning). |
| `manual-only-high-risk` | A high-risk requirement checked only by manual steps (warning). |
| `project` | No project, no environment, or the selected environment does not exist. |
