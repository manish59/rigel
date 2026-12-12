# 5. End-to-end with real services

**Needs Docker.** A response code says little about whether a feature works. Did the row land in
the database? Did the event reach Kafka? Was the webhook sent, the file stored, the error logged?
Rigel checks all of these from the same collection.

Example: [`examples/tutorials/05-end-to-end-services`](../../examples/tutorials/05-end-to-end-services),
run against the local service stack in [`testenv/`](../../testenv/README.md) (Postgres, MySQL,
SQL Server, MongoDB, Redis, Kafka, RabbitMQ, MQTT, NATS, S3, Loki, Jaeger; all on 127.0.0.1).

```sh
scripts/test-services.sh up       # start the stack, wait until healthy (about 2.2 GB RAM in use)
scripts/test-services.sh seed     # demo tables and keys

cd examples/tutorials/05-end-to-end-services
RIGEL_SECRET_PG_PASSWORD=rigel \
RIGEL_SECRET_S3_ACCESS_KEY=rigelminio RIGEL_SECRET_S3_SECRET_KEY=rigelminio-secret \
  rigel run . -e testenv --capture --trust
```

(These are the stack's throwaway passwords from `testenv/README.md`; in a real project they come
from the keychain or your secret manager.) In your own project the first request of each flow
would call your app's API; here the items play the app's part so the example runs on its own.

```text
capture: SMTP 127.0.0.1:1025, HTTP 127.0.0.1:8025, run id d989e207
Rigel · Tutorial 05: End-to-end with real services · env: testenv

→ 01-database / Database: query rows and assert
  DB pg [200 1 row(s), 69 B, 510 ms]
  ✓ one row
  ✓ rigel.db in a test: the app's data is consistent
  ✓ writes are refused on a read-only connection
  · db query pg: SELECT id, sku, name FROM demo_products WHERE id = $1 (500 ms): 1 row(s)
  · db one pg: SELECT COUNT(*) AS n FROM demo_products WHERE price > $1 (48 ms): 1 row
  ✗ db exec pg: DELETE FROM demo_products (0 ms): refused: statement starts with `delete`; this connection is read-only (set `allow_writes = true` to permit writes)

→ 02-messages / RabbitMQ: publish, then wait for the message
  MESSAGE amqp:tutorial-orders [200 1 message(s), 53 B, 396 ms]
  ✓ the broker accepted it
  ✓ a consumer receives it
  · messages listen amqp:tutorial-orders (515 ms): ok
  · messages publish amqp:tutorial-orders (395 ms): published
  · messages wait amqp:tutorial-orders (0 ms): matched (key tutorial-orders)

→ 02-messages / Kafka: produce an event
  KAFKA kafka:tutorial-events [200 1 message(s), 66 B, 424 ms]
  ✓ one record written

→ 02-messages / Kafka: wait for the event by key
  KAFKA kafka:tutorial-events [200 1 message(s), 253 B, 373 ms]
  ✓ the event arrived

→ 03-capture / Webhook capture: what the app sends out
  POST http://127.0.0.1:8025/hooks/run-d989e207/signup [200 OK, 11 B, 77 ms]
  ✓ the webhook was delivered

→ 04-storage-and-logs / S3: the app stored a file
  GET http://127.0.0.1:19000/rigel-test?list-type=2 [403 Forbidden, 110 B, 36 ms]
  ✓ anonymous access is refused
  ✓ rigel.storage: put, waitFor, get, delete

→ 04-storage-and-logs / Loki: the app logged a line
  POST http://127.0.0.1:13100/loki/api/v1/push [204 No Content, 0 B, 17 ms]
  ✓ Loki accepted the push
  ✓ the line arrives
  ✓ no error lines

                executed  failed
  iterations           1       0
  requests             7       0
  tests               13       0

  total run duration: 3860 ms
  seed: 2204652398 · run id: f392c0ec
  ✓ all passed
```

(Output shortened: the `·` lines are the end-to-end timeline of every database, broker and
storage call. The `✗` on the refused `DELETE` is the timeline reporting the refusal the test
expects; the test itself passes.)

## Database rows: `rigel.db`

Connections live in `databases/<name>.toml` and are shared through git, so they hold no
credentials: the user name and password are named (`user_var`, `password_var`), and each
person's values stay in their OS keychain. Connections are read-only unless they say
`allow_writes = true`, and `environments` lists where a connection exists (leave it out for
"everywhere"):

```toml
# databases/pg.toml
kind = "postgres"
host = "127.0.0.1"
port = "{{pg_port}}"
database = "rigel"
user_var = "DB_PG_USER"
password_var = "DB_PG_PASSWORD"
environments = ["dev", "staging"]
```

**Desktop flow.** In a database item's **Connection** sub-tab (or the Database window) click
**+ New connection**: pick the kind, the **Environments** chips (the active one is preselected;
**All** offers it everywhere; production environments carry a red PROD badge), type host, user
and password, **Save**. Only names land in the file; the user name and password go to the
keychain. Every database item of the collection can use the connection, and the request-bar
dropdown lists the connections of the active environment ("N more in other environments" says
what is hidden). A teammate who pulls the collection presses **Run** and gets **Sign in to pg
(dev)**: their user name and password are stored in their own keychain for that environment.
An item whose connection is not in the collection says so, with **Create it** and **Pick
another**; one used outside its environments says where it exists. Nothing connects until the
collection is trusted (**Trust this collection**, or `rigel trust <dir>` for the CLI). Saving
scratch requests into a collection brings the connections they use along.

**CI:** set `RIGEL_SECRET_DB_PG_USER` and `RIGEL_SECRET_DB_PG_PASSWORD`; `rigel run -e prod`
refuses a connection not tagged `prod`, naming it and where it exists.

A `db` item runs one statement with bound parameters; any test script can query too:

```js
const row = await rigel.db.one("pg", "SELECT COUNT(*) AS n FROM demo_products WHERE price > $1", [0]);
rigel.expect(Number(row.n)).to.equal(3);
```

`rigel.db.query` returns rows, `rigel.db.one` one row, `rigel.db.exec` runs a write (refused on a
read-only connection). From the shell: `rigel db query <collection> pg --sql "..."`.
**Desktop:** **Database: manage connections**, and **New database query** for a `db` item.

## Messages: Kafka, RabbitMQ, Redis, MQTT, NATS, SQS ...

Listen first, publish, then wait for a match:

```toml
[message]
source = "amqp:tutorial-orders"

[message.publish]
value = '{"event": "order.created", "order_id": "{{order_id}}"}'
```

```js
// pre-request
rigel.variables.set("order_id", "ord-" + rigel.run.id + "-" + rigel.faker.digits(6));
rigel.messages.listen("amqp:tutorial-orders");
// tests
const m = await rigel.messages.waitFor(
  { source: "amqp:tutorial-orders", match: { bodyContains: rigel.variables.get("order_id") } },
  { timeout: 10000 });
```

For Kafka the example uses two `kind = "kafka"` items: one produces with a per-run key, the next
consumes `from = "earliest"` filtered by that key, which is reliable even when the topic is
brand new. Broker settings live in `messaging/<kind>.toml`. Profiles can set
`allow_publish = false` for shared clusters. **Desktop:** **New Kafka request** or **New message
request (Redis, MQTT, AMQP, NATS, SQS…)**.

## What the app sends out: webhooks, mail, SMS

`--capture` starts local catchers and sets `{{rigel_http_base}}`, `{{rigel_smtp_host}}`,
`{{rigel_smtp_port}}` and `{{rigel_run_id}}`. Point your app's webhook URL and SMTP server at
them (in the example, the request itself posts the webhook):

```js
const hook = await rigel.webhook.waitFor({ path: `/hooks/run-${runId}/signup`, method: "POST" }, { timeout: 4000 });
rigel.expect(hook.json.event).to.equal("user.signed_up");
// mail: await rigel.mail.waitFor({ to: "...", subject: "^Welcome" }); mail.code("code is (\\d{6})")
// SMS:  await rigel.sms.waitFor({ to: "+1555..." }); sms.code()
```

Capture needs no Docker. **Desktop:** **Capture: open inbox** (Cmd+Alt+M) shows mail, webhooks
and SMS as they arrive. The full mail and SMS flow is in
[testing-guide.md](../testing-guide.md#08-end-to-end-capture-mail-webhooks-sms-one-time-codes).

## Files and logs: `rigel.storage`, `rigel.logs`

```js
await rigel.storage.put("s3", "rigel-test", key, { invoice: 42 });
const obj = await rigel.storage.waitFor("s3", "rigel-test", key, { timeout: 5000 });
rigel.expect(obj.json().invoice).to.equal(42);

const line = await rigel.logs.expectLine("loki", { query: '{app="tutorial"}', contains: marker, since: "5m" }, { timeout: 15000 });
await rigel.logs.expectNoErrors("loki", { query: '{app="tutorial"}', since: "5m" });
```

S3 keys are `access_key_var` / `secret_key_var` in `storage/s3.toml`. Traces work the same way
with `--correlate` and `rigel.traces.expectSpan` (see `testenv/collection/06-traces`).

## Clean up

```sh
scripts/test-services.sh down     # stop and delete the containers and volumes
```

The automated check for this tutorial runs only with the stack up:
`RIGEL_TEST_SERVICES=1 cargo test -p rigel-cli --test tutorials tutorial_05`.

Next: [Mock servers](06-mock-servers.md).
