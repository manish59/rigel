# Scripts and tests

A request can have a **pre-request** script (runs before it is sent) and a **test** script (runs
after the response arrives). Scripts are sandboxed: no file, process or raw network access, a
64 MB memory cap and a 5 second timeout (explicit waits such as `rigel.mail.waitFor` have their own
timeout).

Scripts are **Python** (the default in new projects) or **JavaScript**. Set `lang = "python"` or
`lang = "js"`. Both use the `rigel` object (`rigel.test`, `rigel.expect`, `rigel.response`, ...).

**`rigel` and `pm` are the same object.** `pm` is Rigel's name for it under Postman's spelling, kept
so most existing Postman tests run as they are (see [Differences from Postman](#differences-from-postman)); `rigel === pm` in JavaScript and `rigel is pm` in Python.
Use either, or both in one script. Rigel writes `rigel.` in what it generates; exporting a
collection to Postman writes `pm.` back.

### Differences from Postman

Most Postman scripts run as they are. These do not behave as in Postman:

- `pm.environment.set`, `pm.collectionVariables.set` and `pm.globals.set` set values for the
  run only. They are never saved to the environment.
- `pm.response.cookies` does not exist. Use `pm.cookies.get("name")`.
- `pm.request.body` is always raw text; `pm.request.body.urlencoded` and `.formdata` are
  undefined.
- `pm.response.to.have.jsonBody(path)` takes dot paths only (`items[0].id` does not match).


In the app: open a request, the **Scripts** tab, pick *Pre-request* or *Tests*. After you send,
the **Tests** tab of the response shows each result.

![A request with a test script and the response Tests tab showing every test passing](../images/request-tests.png)

## Assertions

JavaScript:

```js
rigel.test("status is 200", () => rigel.response.to.have.status(200));
rigel.test("same user", () => rigel.expect(rigel.response.json().id).to.equal(1));
rigel.test("fast enough", () => rigel.expect(rigel.response.responseTime).to.be.below(1000));
rigel.test("matches the schema", () => rigel.response.to.have.jsonSchema({
  type: "object", required: ["id", "name"],
}));
```

Python:

```python
@rigel.test("201 with an unverified user")
def _():
    assert rigel.response.code == 201, rigel.response.text()
    body = rigel.response.json()
    assert body["verified"] == False
```

## Pass a value to the next step

```js
// test script of 01-login
rigel.environment.set("token", rigel.response.json().token);
```

The next request uses `Authorization: Bearer {{token}}`. Run values live for the run and are
never written to files. Without code, use an extract rule:

```toml
[[extract]]
name = "plan"
from = "json"
path = "$.plan"
```

In the app, the response viewer has **Set as variable** on a JSON value, which writes the same
rule.

## Check the whole stack

Inside a test script you can look past the HTTP answer:

| Call | Checks |
|---|---|
| `rigel.db.query / one / exec(conn, sql, params)` | A database row |
| `rigel.redis.expectKey(conn, key, spec)` | A Redis key and its TTL |
| `rigel.messages.listen / waitFor / expectNone` | A Kafka, RabbitMQ, NATS, MQTT or Redis message |
| `rigel.mail.waitFor(filter)` | An email the app sent (see [capture](capture.md)) |
| `rigel.sms.waitFor(filter)` | An SMS the app sent |
| `rigel.webhook.waitFor(filter)` | A webhook the app called |
| `rigel.storage.get / waitFor(conn, bucket, key)` | A file in S3-compatible storage |
| `rigel.logs.expectLine(conn, spec)` | A log line in Loki or Elasticsearch |
| `rigel.traces.expectSpan(conn, spec)` | A span in Jaeger or Tempo |
| `rigel.eventually(fn, timeout, interval)` | Retry a check until it stops failing |

Database, message, mail, storage and log calls need a trusted project.

## Unique data per run

```python
rigel.environment.set("sg_email", rigel.run.email("alice"))     # an address unique to this run
rigel.environment.set("sg_name", rigel.faker.name())
```

`rigel.faker` gives seeded fake data (`email()`, `uuid()`, `name()`, `int(lo, hi)`, `word()`). The
same `--seed` gives the same data. In URLs and bodies you can also write expressions such as
`{{ faker.email() }}` and `{{ random.digits(6) }}`.

## Clean up

A folder or collection `teardown` script always runs, even after a failure:

```toml
# folder.toml
[scripts.teardown]
lang = "python"
code = '''
rigel.db.exec("orders-db", "DELETE FROM users WHERE email = $1", [rigel.variables.get("sg_email")])
'''
```

(The connection needs `allow_writes = true`.)

## See what a test checks

```sh
rigel summary collections/orders/checkout
```

```text
Create order (3 steps)
1. Create order: POST {{base_url}}/orders
   ✓ HTTP status is 201
   → saves order_id from response field `id`
2. Order row: reads orders on app where id = {{order_id}}
   ✓ the number of rows is 1
3. Notify: GET {{base_url}}/notify
   ⚠ no check: this step asserts nothing
```

`rigel prove <folder>` goes further: it breaks the response on purpose and lists tests that
still pass, because those tests cannot fail.

## Code-first tests

Prefer plain test files? `rigel test tests/` runs every `*.test.js` with `test`, `describe` and
Jest-style `expect`, using `rigel.send("users/get")` to call a request of the collection. The
same engine runs both styles.
