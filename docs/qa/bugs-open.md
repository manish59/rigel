# Open bugs

Bugs reported by the owner or testers that are not fixed yet (fixed ones are in `results.md`, "Fixed bugs"). When one is fixed, move it to
the suite's results file with the regression test that keeps it fixed.

## BUG-017: reconnecting to a database, Redis or Kafka is slow on every run

- **Reported:** 2026-12-09 by the owner: re-running a db/redis item reconnects and takes long.
- **Measure:** CLI `rigel run examples/cross-service-e2e/project/collections/e2e --folder
  01-smoke --trust` (12 requests against local Docker) takes about 16 s.
- **Suspects:** pools opened and closed per run (and per item in the desktop), keychain reads
  per run (BUG-016), `localhost` trying `::1` first while Docker binds `127.0.0.1` only, Kafka
  metadata/consumer setup per listen.
- **Done when:** in the desktop a second run of a db/redis item reuses the connection (cached
  for the session, keyed by the resolved connection settings, dropped when they change); the
  smoke folder runs in a few seconds; timings are shown per step.
- **Status 2026-12-13 (release/1.0-fixes):** reuse is implemented and unit-tested (commits
  4f9cd646, ede746c1): DB session pool for Postgres, MySQL/MariaDB (allow-list, fail-safe),
  Mongo, DynamoDB and Redis; kept publish clients for Redis, MQTT, AMQP, NATS and the Kafka
  producer; localhost address probe for Kafka; per-step "connect N ms / connection reused, run
  N ms". **Still open:** the "smoke folder runs in a few seconds" measurement against local
  Docker has not been taken. Close this bug after timing it.

## Note for BUG-017 (Kafka from the macOS host)

`localhost` brokers failed intermittently from the host with `BrokerTransportFailure`
(`::1:29092` refused, `127.0.0.1:29092` fine, Docker binds IPv4 only); the example now
advertises and uses `127.0.0.1:29092`. Rigel could try every resolved address (or prefer IPv4
for `localhost`) and say which address failed instead of a bare transport failure.
