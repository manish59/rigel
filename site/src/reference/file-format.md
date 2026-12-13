# File format

Everything in a Rigel project is plain TOML you can read, edit and review in a pull request. This
page is the short version. The full reference, written for AI agents as well as people, is
[docs/file-format.md](https://github.com/manish59/rigel/blob/main/docs/file-format.md).

Check any file with `rigel validate .`.

## Rules that always hold

1. **No secret values in any file.** Files hold names. Write `{{name}}` and add `name` to every
   environment with `secret = true` and an empty value. Connection files name their secrets with
   `*_var` keys.
2. **SQL values go in `params`.** Use the driver's placeholder (`$1` Postgres, `?` MySQL and SQLite,
   `@P1` SQL Server). A `{{variable}}` inside the SQL text is refused.
3. **Variables come from one place.** Run values, then the data row, then the selected
   environment. A variable you use must exist in every environment unless an earlier step sets it.
4. **Connections are referenced by file name.** `connection = "orders-db"` means
   `connections/databases/orders-db.toml`.

## Layout

```text
shop/
  rigel-project.toml
  environments/
    local.toml
    .local/               # personal values, git-ignored
  connections/
    databases/  messaging/  storage/  observability/
  services/
    services.toml  oidc.toml   # optional: fake services
  collections/
    orders/
      rigel.toml
      checkout/
        folder.toml
        01-login.req.toml
      data/orders.csv
  runs/                   # optional: saved runs, run.toml files
  load/                   # optional: load profiles
```

Do not edit `.rigel/` (local state) or `environments/.local/` by hand from tools.

## `rigel-project.toml`

```toml
name = "Shop"
id = "0c4b1e5a2f3d4e6f8a9b0c1d2e3f4a5b"    # random; keep it as it is
environment = "local"                      # the selected environment
```

## Environment

```toml
name = "staging"
# color = "red"          # red (or a name containing "prod") marks production

[hosts]                  # optional host aliases for Rigel's own connections
kafka = "127.0.0.1"

[[variables]]
key = "base_url"
value = "https://staging.shop.example"
description = "The shop's gateway"      # optional

[[variables]]
key = "db_password"
value = ""
secret = true
```

## Connections

```toml
# connections/databases/orders-db.toml
kind = "postgres"            # postgres, mysql, mariadb, sqlite, mssql, mongodb, redis, dynamodb
host = "{{orders_db_host}}"
port = 5432
database = "orders"
user = "app"
password_var = "ORDERS_DB_PASSWORD"
# allow_writes = true        # read-only by default
# environments = ["local", "staging"]    # where it is offered (absent: everywhere)
```

```toml
# connections/messaging/events.toml
kind = "kafka"
brokers = "localhost:9092"
```

One set of values per connection. A file that still has an `[env.<name>]` section is refused with a
message that says what to write instead (a `{{variable}}`).

## Items (`*.req.toml`)

An HTTP request:

```toml
name = "Create order"
seq = 2                        # order inside the folder
method = "POST"
url = "{{base_url}}/orders"

[[headers]]
key = "Idempotency-Key"
value = "{{idem}}"

[auth]
type = "bearer"
token = "{{token}}"

[body]
type = "json"
text = '''{"sku": "{{sku}}"}'''

[[extract]]                    # a no-code way to keep a response value
name = "order_id"
from = "json"
path = "$.id"

[scripts.tests]
lang = "python"                # or "js"
code = '''
@rigel.test("created")
def _():
    assert rigel.response.code == 201
'''
```

A database query:

```toml
kind = "db"
name = "The order row exists"
seq = 3

[db]
connection = "orders-db"
sql = "SELECT status FROM orders WHERE id = $1"
params = ["{{order_id}}"]
```

A message wait:

```toml
kind = "message"
name = "order.placed was published"
seq = 4

[message]
source = "kafka:order-events"
connection = "events"

[message.wait]
timeout_ms = 15000

[message.wait.filter]
json_path = "$.order_id"
json_value = '"{{order_id}}"'
```

Hooks: `pre_request` and `tests` on items; `setup` and `teardown` on folders and collections. Use
`'''...'''` for code so backslashes and quotes stay as written.

## Services

```toml
# services/services.toml
[mail]
enabled = true
port = 1025
```

See [Fake services](../guides/test-services.md).
