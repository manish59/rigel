# Connections

**What it is.** A connection tells Rigel how to reach something your app uses: a database, a
message broker, object storage, a log or trace store, or an SMTP server. A request refers to a
connection by **name**, for example `connection = "orders-db"`.

Connections belong to the **project**. There is one set of values per connection and no
per-environment tabs. What differs per environment is written as a `{{variable}}` and comes
from the environment you have selected.

![The Connections sidebar grouped by kind, with counts, a status dot per connection and test buttons](../images/connections-sidebar.png)

## The Connections sidebar

Open it from the rail (⌃⌘3 on macOS, Ctrl+Alt+3 elsewhere). Connections are grouped by kind,
each group collapsible and showing a count, such as "Databases (2)":

- **Databases**: Postgres, MySQL, SQL Server, SQLite, MongoDB, Redis, DynamoDB
- **Messaging**: Kafka, RabbitMQ, NATS, MQTT, Redis pub/sub, cloud queues, Email (SMTP)
- **Storage**: S3, MinIO, R2, GCS
- **Logs & traces**: Loki, Elasticsearch, OpenSearch, Jaeger, Tempo
- **Browser**: settings for browser checks

Each row has a **status dot**, the name, the kind, and small **Test** and **Edit** buttons:

| Dot | Meaning |
|---|---|
| Green | The last test passed |
| Red cross | The last test failed |
| Amber | Rigel cannot test it: a secret is missing, or the project is restricted |
| Grey | Not tested yet |

Hover the dot for the result ("Connected in 42 ms", or the error). Click a row to open the
connection. The ⟳ buttons test one connection, a whole group, or all of them (the section
header). The **+** button opens the picker to add a connection.

**Switching the environment tests every connection again** in the new environment, a few at a
time and never freezing the window.

## On disk

```text
shop/connections/
  databases/orders-db.toml
  databases/cache.toml
  messaging/events.toml
  storage/minio.toml
  observability/loki.toml
```

```toml
# connections/databases/orders-db.toml
kind = "postgres"
host = "{{pg_host}}"            # comes from the selected environment
port = "{{pg_port}}"
database = "orders"
user = "shop"
password_var = "SHOP_DB_PASSWORD"   # the NAME of a secret, never the password
# allow_writes = true               # read-only unless you say so
```

The file name is the connection's name. **No passwords in files**: `*_var` keys name a secret,
and a literal password is refused.

## Safety

- Databases are **read-only** by default. A statement that writes is refused unless the
  connection says `allow_writes = true`.
- In a **production** environment connections stay read-only and writes ask first.
- Nothing connects until the project is trusted. See [Security model](../reference/security.md).

Next: [Add and test connections](../guides/connections.md).
