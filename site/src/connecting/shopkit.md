# ShopKit: one test across HTTP, database, Kafka and mail

This is the flagship example. **ShopKit** is a small shop made of five services (gateway and
identity, catalog, cart, orders, notifications) plus Postgres, Redis and Kafka. The
[`examples/cross-service-e2e`](https://github.com/manish59/rigel/tree/main/examples/cross-service-e2e)
project tests it the way a real customer and a real operator would.

The point: **one scenario crosses every layer, and Rigel checks every hop**, not only the final
HTTP answer.

![The ShopKit project open in Rigel: the e2e collection with its six folders, and a place-order step selected](../images/shopkit-project.png)

## What "tied together" means

Placing an order touches many systems:

```text
                         Rigel (the test)
        HTTP            SQL          Kafka          Redis        SMTP (capture)
          |              |             |              |               ^
          v              |             |              |               |
     +---------+         |             |              |               |
     | gateway |         |             |              |               |
     +----+----+         v             v              v               |
   /auth  | /catalog /cart /orders   +---------------------------+     |
     +----+-----+------+------+-----> postgres  redis   kafka     |    |
     |identity|catalog| cart |orders|  +---------------------------+    |
     +--------+-------+------+------+                                   |
                                     v                                  |
                              +---------------+   SMTP                  |
                              | notifications +-------------------------+
                              +---------------+
```

1. A **request** to `POST /orders` goes through the gateway to the orders service.
2. The orders service reads the cart from **Redis** and prices it from the catalog.
3. The **row** appears in PostgreSQL with exactly the totals the pricing rules give.
4. `order.placed` appears on **Kafka**. The catalog consumes it, reserves stock and publishes
   `inventory.reserved`. Orders takes a (fake) payment and publishes `order.confirmed`.
5. Notifications turn that into an **email** that Rigel captures and reads.

Each of those is one step in one folder, in order.

## The project

```text
project/
  rigel-project.toml
  environments/          local.toml (host ports)   docker.toml (compose service names)
  connections/
    databases/           identity-db  catalog-db  orders-db  cache (Redis)
    messaging/           events (Kafka)
  services/services.toml mail catcher on port 2525
  collections/
    e2e/                 the end-to-end suite (six folders)
    fake-data/           test-data generators
    load/                load profiles
```

The environments say where things are, and the connections use them:

```toml
# connections/databases/orders-db.toml
kind = "postgres"
host = "{{pg_host}}"
port = "{{pg_port}}"
database = "orders"
user = "shop"
password_var = "SHOP_DB_PASSWORD"
allow_writes = true     # the teardown sweeps the run's own rows
```

```toml
# connections/messaging/events.toml
kind = "kafka"
brokers = "{{kafka_brokers}}"
```

On your machine `kafka_brokers` is `127.0.0.1:29092`; in the compose network it is `kafka:9092`.
Same connection, different environment.

Every password and key is a `secret = true` variable with an empty value. A run supplies them as
`RIGEL_SECRET_<NAME>` (for example `RIGEL_SECRET_ADMIN_PASSWORD`). In the desktop app you type them
once into the environment editor. The published demo values are in the example's README.

## The folder that proves it: place an order

`collections/e2e/04-place-order` has these steps, among others:

| Step | Kind | What it checks |
|---|---|---|
| `07-cart-add-a` … `14-cart-get` | HTTP | Build a cart through the API |
| `12-redis-cart` | Redis | The `cart:<user_id>` key holds the items, with a TTL |
| `15-place` | HTTP | `POST /orders` is `201 PENDING` with exactly the right totals |
| `17-order-row` | Database | The row has the same totals, and a card token |
| `19-kafka-placed` | Kafka | `order.placed` was published, keyed by the order id |
| `20-kafka-reserved` | Kafka | The catalog reserved stock |
| `26-mail-confirmed` | Mail | The "Order confirmed" email arrived, with the total |
| `33-ship` … `35-mail-shipped` | HTTP, Kafka, mail | Shipping, and the "Your order has shipped" mail |

Three of them in full. The HTTP step starts listening to Kafka **before** it sends, so no event
is missed:

```toml
# 15-place.req.toml (excerpt)
name = "Place the order: coupon WELCOME10, tok_visa, Idempotency-Key"
method = "POST"
url = "{{base_url}}/orders"

[scripts.pre_request]
lang = "python"
code = '''
pm.environment.set("po_idem", "idem-" + pm.faker.uuid())
pm.messages.listen("kafka:order-events", profile="events")
pm.messages.listen("kafka:inventory-events", profile="events")
'''
```

The database step reads the row with a bound parameter:

```toml
# 17-order-row.req.toml (excerpt)
kind = "db"

[db]
connection = "orders-db"
sql = "SELECT status, total_cents, currency, coupon FROM orders WHERE id = $1"
params = ["{{po_order_id}}"]
```

The Kafka step waits for the event and retries a few times, because the saga is asynchronous:

```toml
# 19-kafka-placed.req.toml (excerpt)
kind = "message"

[message]
source = "kafka:order-events"
connection = "events"

[message.wait]
from = "earliest"
timeout_ms = 15000

[message.wait.filter]
json_path = "$.order_id"
json_value = '"{{po_order_id}}"'
body_contains = "order.placed"

[scripts.retry]
retries = 3
delay_ms = 1000
```

And the mail step reads what the notifications service sent:

```python
m = pm.mail.wait_for({"to": pm.variables.get("po_email"),
                      "subject": "^Your order has shipped: " + oid}, timeout=20000)
assert "UPS" in m["text"]
```

A value flows from step to step: the order id from `15-place` is `{{po_order_id}}` in the
database, Kafka and mail steps. See [Variables and secrets](../concepts/variables-and-secrets.md).

## Unique data and clean-up

Every folder uses run-unique data (`pm.run.email`, a SKU that contains the run id), cleans up
through the API in its **teardown** (which always runs), and a final database sweep removes the
run's own rows. So runs can repeat and run in parallel.

## Run it with one command

You need Docker. On any computer (macOS, Linux, Windows):

```sh
docker compose -f examples/cross-service-e2e/docker-compose.yml run --build --rm --use-aliases e2e
```

Or from a shell:

```sh
examples/cross-service-e2e/run.sh test
```

This starts the whole app, waits until every container is healthy, builds the Rigel CLI into a
runner image, runs the suite inside the compose network, and writes reports to
`examples/cross-service-e2e/reports/` (`e2e.html`, `e2e.xml`, `e2e.json`). The exit code is the test
result. The first run compiles Rigel and takes several minutes; later runs reuse the image.

| Command | What it does |
|---|---|
| `./run.sh test` | The end-to-end suite |
| `./run.sh fake-data [N]` | Generate N customers, products and orders |
| `./run.sh load [browse\|checkout]` | A load profile |
| `./run.sh down` | Stop everything and delete the data |

## Explore it in the desktop app

1. Start the app: `./run.sh up` (from the example folder).
2. In Rigel choose **Open project…** and pick `examples/cross-service-e2e/project`.
3. Select the environment `local` and fill the secret values (the example's README lists the demo
   values).
4. Open **Test services**. The project's `services/services.toml` makes the mail catcher listen on
   port 2525, which is the port the app mails to, so verification and order mails appear in the
   Capture inbox.
5. Open the **Connections** sidebar and press **Test all**: the databases, Kafka and Redis should go
   green.
6. Run a folder of `e2e`, or the whole collection. Every step shows its HTTP, database, Kafka,
   Redis and mail timeline.

![A run of the place-order folder: each step with its timeline of HTTP, database, Kafka, Redis and mail calls](../images/shopkit-run-timeline.png)

## Take the idea to your own app

1. Create a [project](../guides/create-project.md) and an environment that points at your app.
2. Add the [connections](../guides/connections.md) your app uses.
3. Turn on the [mailbox](../guides/capture.md) and point your app's SMTP settings at it.
4. Write one folder per user story. Order the steps: the API call, then the database, queue and
   mail checks it should cause.
5. Add a teardown that removes the test data.
6. Run it in [CI](../guides/running.md).
