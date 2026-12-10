# Scripts and tests

A request can have a **pre-request** script (runs before it is sent) and a **test** script (runs
after the response arrives). Scripts are sandboxed: no file, process or raw network access, a
64 MB memory cap and a 5 second timeout (explicit waits such as `pm.mail.waitFor` have their own
timeout).

Scripts are **Python** (the default in new projects) or **JavaScript** with Postman's `pm.*`
API, so existing Postman tests run unchanged. Set `lang = "python"` or `lang = "js"`.

In the app: open a request, the **Scripts** tab, pick *Pre-request* or *Tests*. After you send,
the **Tests** tab of the response shows each result.

![A request with a test script and the response Tests tab showing every test passing](../images/request-tests.png)

## Assertions

JavaScript:

```js
pm.test("status is 200", () => pm.response.to.have.status(200));
pm.test("same user", () => pm.expect(pm.response.json().id).to.equal(1));
pm.test("fast enough", () => pm.expect(pm.response.responseTime).to.be.below(1000));
pm.test("matches the schema", () => pm.response.to.have.jsonSchema({
  type: "object", required: ["id", "name"],
}));
```

Python:

```python
@pm.test("201 with an unverified user")
def _():
    assert pm.response.code == 201, pm.response.text()
    body = pm.response.json()
    assert body["verified"] == False
```

## Pass a value to the next step

```js
// test script of 01-login
pm.environment.set("token", pm.response.json().token);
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
| `pm.db.query / one / exec(conn, sql, params)` | A database row |
| `pm.redis.expectKey(conn, key, spec)` | A Redis key and its TTL |
| `pm.messages.listen / waitFor / expectNone` | A Kafka, RabbitMQ, NATS, MQTT or Redis message |
| `pm.mail.waitFor(filter)` | An email the app sent (see [capture](capture.md)) |
| `pm.sms.waitFor(filter)` | An SMS the app sent |
| `pm.webhook.waitFor(filter)` | A webhook the app called |
| `pm.storage.get / waitFor(conn, bucket, key)` | A file in S3-compatible storage |
| `pm.logs.expectLine(conn, spec)` | A log line in Loki or Elasticsearch |
| `pm.traces.expectSpan(conn, spec)` | A span in Jaeger or Tempo |
| `pm.eventually(fn, timeout, interval)` | Retry a check until it stops failing |

Database, message, mail, storage and log calls need a trusted project.

## Unique data per run

```python
pm.environment.set("sg_email", pm.run.email("alice"))     # an address unique to this run
pm.environment.set("sg_name", pm.faker.name())
```

`pm.faker` gives seeded fake data (`email()`, `uuid()`, `name()`, `int(lo, hi)`, `word()`). The
same `--seed` gives the same data. In URLs and bodies you can also write expressions such as
`{{ faker.email() }}` and `{{ random.digits(6) }}`.

## Clean up

A folder or collection `teardown` script always runs, even after a failure:

```toml
# folder.toml
[scripts.teardown]
lang = "python"
code = '''
pm.db.exec("orders-db", "DELETE FROM users WHERE email = $1", [pm.variables.get("sg_email")])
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
