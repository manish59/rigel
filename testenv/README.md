# testenv: every service Rigel talks to, in Docker

One compose file (`docker-compose.yml`) with official images at pinned tags, a demo collection
(`collection/`) with one item per service, and the live test suites that run against it. Use it
to check Rigel's real paths (drivers, brokers, storage, logs, traces) end to end, or as a
playground for your own collections.

Everything is local: each port is bound to `127.0.0.1` on a high port so it never clashes with a
service you already run. Credentials are throwaway values for this stack only. Do not reuse them.

For HTTP methods and authentication (Basic, Digest, Bearer, API key, JWT, OAuth 2.0, session, HMAC, SigV4) without Docker, see [`api-server/`](api-server/README.md): a Python stdlib test API and a collection for it.

## Quick start

```sh
scripts/test-services.sh up        # pull, start, wait until every service is healthy
scripts/test-services.sh seed      # demo fixtures (tables, documents, keys, DynamoDB items)
scripts/test-services.sh demo      # rigel run testenv/collection -e testenv --correlate
scripts/test-services.sh test      # up + seed + every live suite + the demo; then down
KEEP_UP=1 scripts/test-services.sh test   # same, leave the stack running
scripts/test-services.sh status    # containers, health, memory
scripts/test-services.sh down      # stop and delete containers and volumes
```

`up` fails (exit 1, with the container's state and last log lines) if any service is not healthy.
A service that comes up unhealthy is first recreated with fresh anonymous volumes (a stale volume
from an earlier run, such as RabbitMQ's `.erlang.cookie` owned by another uid, breaks startup);
healthy services are left alone. `up postgres redis` starts only those.

Run one test against a running stack with the suite's environment:

```sh
scripts/test-services.sh exec cargo test -p rigel-cli --test e2e_stack s3_
scripts/test-services.sh env       # print the RIGEL_TEST_* variables
```

## Services

| Service | Image | Host port | Credentials / notes |
|---|---|---|---|
| PostgreSQL | `postgres:16.4-alpine` | 15432 | `rigel` / `rigel`, database `rigel` |
| MySQL | `mysql:8.4.2` | 13306 | `rigel` / `rigel`, database `rigel` |
| SQL Server | `mcr.microsoft.com/mssql/server:2022-latest` | 11433 | `sa` / `Rigel_pass1`; self-signed TLS; `linux/amd64` (Rosetta on Apple Silicon) |
| MongoDB | `mongo:7.0.14` | 17017 | no auth |
| Redis | `redis:7.4.0-alpine` | 16379 | no auth, no persistence |
| DynamoDB Local | `amazon/dynamodb-local:2.5.2` | 18000 | any AWS keys, region `us-east-1`, in memory |
| Kafka (KRaft) | `apache/kafka:3.8.0` | 19092 | plaintext, topics auto-created |
| RabbitMQ | `rabbitmq:3.13.6` | 15672 (AMQP) | `rigel` / `rigel` |
| MQTT | `eclipse-mosquitto:2.0.18` | 11883 | anonymous (`mosquitto.conf`) |
| NATS | `nats:2.10.20-alpine` | 14222 | no auth |
| S3 API | `rustfs/rustfs:1.0.7` | 19000 | `rigelminio` / `rigelminio-secret`, bucket `rigel-test` (created by `s3-setup`) |
| Loki | `grafana/loki:3.1.1` | 13100 | push `/loki/api/v1/push`, query `/loki/api/v1/query_range` |
| Jaeger all-in-one | `jaegertracing/all-in-one:1.60.0` | 16686 (query API, UI), 14318 (OTLP/HTTP) | in-memory store |
| Databricks stand-in | built from `databricks-sim/` (Python + DuckDB) | 18180 | SQL Statement Execution, Jobs and Unity Catalog table APIs; tokens in `databricks-sim/sim.json`; a test double, see [its README](databricks-sim/README.md) |
| OpenSearch (`full` profile) | `opensearchproject/opensearch:2.16.0` | 19200 | security plugin off; `FULL=1` |

Why RustFS and not MinIO: MinIO's images are no longer published on Docker Hub or quay.io. RustFS
is an Apache-2.0, S3-compatible server that checks SigV4 signatures, so `pm.storage` is tested
against real signing (a wrong secret is refused). `kind = "minio"` and `kind = "s3"` both work.

## Memory

Docker Desktop on the reference machine has 8 GB. The memory limits of the default services add up
to about 5.9 GB (SQL Server alone is 2 GB, its minimum); in use the stack takes about 2.2 GB
(SQL Server about 1 GB, Kafka about 330 MB, Mongo about 300 MB). OpenSearch adds about 800 MB
(1 GB limit), so it is in the `full` profile:

```sh
FULL=1 scripts/test-services.sh up       # also start OpenSearch
FULL=1 scripts/test-services.sh test     # and run the OpenSearch pm.logs test
```

On a smaller machine start only what you need (`scripts/test-services.sh up postgres redis`); the
live tests of a service that is not running fail with a connection error, the others still pass.

## The demo collection (`collection/`)

| Folder | Items | What it shows |
|---|---|---|
| `01-sql` | Postgres, MySQL, SQL Server | a `db` item with a bound parameter (`$1`, `?`, `@P1`), `pm.db.query` / `pm.db.one` with params, the read-only guard refusing `DELETE` |
| `02-nosql` | MongoDB, Redis, DynamoDB | `find` / `aggregate`, `GET` and a raw `HGETALL`, `GetItem` and a filtered scan |
| `03-messaging` | Redis pub/sub, NATS, MQTT, RabbitMQ, Kafka x2 | listen, publish, `pm.messages.waitFor` on a unique marker; Kafka produce then consume by key |
| `04-storage` | S3 | an unsigned request is refused (403); `pm.storage` put, waitFor, get, head, exists, list, delete |
| `05-logs` | Loki | the request pushes a log line like an app would; `pm.logs.expectLine` and `expectNoErrors` |
| `06-traces` | Jaeger | with `--correlate` the request carries a `traceparent`; the test exports a span with that trace id over OTLP (standing in for the app) and finds it with `pm.traces.expectSpan({traceId: "current"})` |

Connection files are in `connections/databases/`, `connections/messaging/`, `connections/storage/` and `connections/observability/`; ports and the
throwaway passwords are variables of `environments/testenv.toml`. Connections are read-only (the
default); `seed` writes with `rigel db query --allow-writes`. Run it yourself:

```sh
scripts/test-services.sh seed
AWS_ACCESS_KEY_ID=testenv AWS_SECRET_ACCESS_KEY=testenv \
  rigel run testenv/collection -e testenv --correlate --trust
```

## Live test suites

`scripts/test-services.sh test` runs, with `RIGEL_TEST_SERVICES=1`:

| Suite | Covers |
|---|---|
| `cargo test -p rigel-db --features live-db live_tests` | Postgres, MySQL, SQL Server: query, row cap, write guard, schema; parameters whose type the server infers (`int4`, `numeric`) sent as numbers, text and floats |
| `cargo test -p rigel-db-nosql live_` | MongoDB driver: insert, find, count, update, aggregate, schema, delete |
| `cargo test -p rigel-integrations --test live` | S3 round trip (keys with spaces, binary bodies, metadata), wrong secret refused; Loki query and error scan; Jaeger span by trace id and by service; OpenSearch with `FULL=1` |
| `cargo test -p rigel-cli --test e2e_services` | Redis pub/sub, NATS, MQTT, RabbitMQ, Kafka (`pm.messages`, CLI consume, saved items); `pm.db` on Postgres, MySQL, SQL Server; each with a failing variant |
| `cargo test -p rigel-cli --test e2e_stack` | the demo collection (each service's item must pass), SQL params + schema browse through `rigel db`, failing variants for Mongo, Redis, DynamoDB, S3, Loki, Jaeger |
| `rigel run testenv/collection` | the demo, reports in `target/testenv/` (JUnit, JSON) |

The live tests are `#[ignore]`d: the default `cargo test --workspace` stays offline and lists them
as ignored, not passed. The script runs them with `--include-ignored`; run without
`RIGEL_TEST_SERVICES=1`, they fail. Every group and its command is in
[`docs/TESTING_STRATEGY.md`](../docs/TESTING_STRATEGY.md#tests-that-cannot-run).
