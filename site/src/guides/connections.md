# Add and test connections

Read [Connections](../concepts/connections.md) first for the idea. This page shows how to add
each kind and use it from a test.

## Add a connection

1. Open the rail's **Connections** section.
2. Click **+** (New connection). A picker opens with tabs: **Databases**, **Messaging**,
   **Storage**, **Logs & traces** and **Browser**.
3. Pick a product. Its form opens. Fill it in, using `{{variables}}` for anything that differs
   between environments.
4. Save. The connection appears in its group.

![The new-connection picker with its tabs, listing Postgres, MySQL, SQL Server, SQLite, MongoDB and Redis](../images/new-connection-picker.png)

Click **Test** on the row to check it. A green dot means it connected, and hovering shows how
long it took.

![A connection row with a green dot and its hover tooltip, Connected in 42 ms](../images/connection-test-result.png)

Prefer files? Write `connections/<family>/<name>.toml` yourself. The file name is the
connection's name. The examples below show both.

## A database

![The Postgres connection form](../images/connection-form-postgres.png)

```toml
# connections/databases/orders-db.toml
kind = "postgres"           # postgres, mysql, mariadb, sqlite, mssql, mongodb, redis, dynamodb
host = "{{pg_host}}"
port = "{{pg_port}}"
database = "orders"
user = "shop"
password_var = "SHOP_DB_PASSWORD"   # the name of a secret
# allow_writes = true               # off by default
```

Put `pg_host`, `pg_port` and the secret `SHOP_DB_PASSWORD` in each environment. Then
`staging` can point to a different host than `local` with the same connection file.

SQLite is a file path (`kind = "sqlite"`, `database = "./data/app.db"`). Redis is
`kind = "redis"` with `host` and `port`.

Use it in a request of kind `db`:

```toml
kind = "db"
name = "The order row exists"

[db]
connection = "orders-db"
sql = "SELECT id, status FROM orders WHERE id = $1"
params = ["{{order_id}}"]
```

> Always pass values in `params` (`$1` for Postgres, `?` for MySQL and SQLite, `@P1` for SQL
> Server). A `{{variable}}` inside the SQL text is refused, because it would be SQL injection.

Or from a script:

```js
const row = await rigel.db.one("orders-db", "SELECT status FROM orders WHERE id = $1", [orderId]);
rigel.expect(row.status).to.equal("NEW");
```

`rigel.db.query` returns rows, `rigel.db.one` fails unless exactly one row comes back, and
`rigel.db.exec` runs a write (refused on a read-only connection).

## Kafka and other brokers

![The Kafka connection form](../images/connection-form-kafka.png)

```toml
# connections/messaging/events.toml
kind = "kafka"
brokers = "{{kafka_brokers}}"
# sasl_mechanism = "scram-sha-256"
# sasl_username = "app"
# sasl_password_var = "KAFKA_PASSWORD"
```

```toml
# connections/messaging/rabbit.toml
kind = "amqp"
url = "amqp://app@{{rabbit_host}}:5672"     # only the user in the URL
password_var = "RABBIT_PASSWORD"
```

Other kinds are `redis`, `mqtt`, `nats`, `sqs` and `sns`. A message source is written
`kafka:<topic>`, `amqp:<queue>`, `redis:stream:<name>` and so on.

Listen first, do the action, then wait for the message:

```js
rigel.messages.listen("kafka:orders");                      // start buffering before the action
// ... the request that makes the app publish ...
const m = await rigel.messages.waitFor(
  { source: "kafka:orders", match: { bodyContains: orderId } },
  { timeout: 10000 });
rigel.expect(m.json.type).to.equal("order.placed");
```

Match on headers and regular expressions, or check that **nothing** arrives: see
[Match Kafka and Redis messages](message-matching.md).

## Redis

A Redis connection is a database connection, so `rigel.redis` uses the same credentials and safety
rules:

```js
await rigel.redis.expectKey("cache", "session:42", { field: "user", fieldEquals: "42", ttlBetween: [1, 3600] });
await rigel.redis.expectKey("cache", "lock:order-7", { exists: false });
```

Reads always work. `set` and `del` need the connection to allow writes.

## Object storage (S3, MinIO, R2, GCS)

```toml
# connections/storage/minio.toml
kind = "minio"                       # s3 | minio | r2 | gcs
endpoint = "http://localhost:9000"
region = "us-east-1"
access_key_var = "MINIO_USER"
secret_key_var = "MINIO_SECRET"
# allow_writes = true                # needed for put and delete
```

```js
rigel.test("the export landed in the bucket", async () => {
  const f = await rigel.storage.waitFor("minio", "reports", "daily/2026-12-10.json", { timeout: 15000 });
  rigel.expect(f.contentType).to.equal("application/json");
  rigel.expect(f.json().rows).to.be.above(0);
});
```

## Email (SMTP)

Rigel can **send** a test email through an SMTP connection (Messaging tab, **Email (SMTP)**).
To **read** the mail your app sends, use the [mailbox capture](capture.md) instead.

```toml
# connections/messaging/smtp.toml
kind = "smtp"
host = "{{smtp_host}}"
port = 587
security = "starttls"          # none | starttls | tls
username = "mailer"
password_var = "SMTP_PASSWORD"
```

Testing an SMTP connection checks the greeting, EHLO, TLS and login, and sends no mail. Send
from a script:

```js
const r = await rigel.mail.send({
  to: "support@app.test", subject: "Re: ticket 42", text: "Thanks!",
});
rigel.expect(r.accepted).to.include("support@app.test");
```

In a production environment, sending asks first.

## Logs and traces

```toml
# connections/observability/loki.toml
kind = "loki"
url = "http://localhost:3100"
```

See [Logs and traces](observability.md).

## When a test says "amber" or "red"

- **Amber:** a secret has no value yet (add it in the environment editor) or the project is not
  trusted.
- **Red:** the message names the problem, for example `connection refused`. Check the host and
  port the environment gives, and that your services are running.
- A Kafka broker that announces a name your computer cannot find (like `kafka:9092`) is covered
  in [Host aliases](host-aliases.md).
