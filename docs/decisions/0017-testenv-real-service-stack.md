# 0017: One local Docker stack for the live suites; RustFS stands in for MinIO

- Status: accepted
- Date: 2026-12-03

## Context

Rigel's drivers and integrations (SQL and NoSQL databases, brokers, object storage, logs,
traces) were tested against fakes: wiremock, a fake RESP server, published vectors. Fakes miss
what real servers do. The live run on 2026-12-03 found a Postgres bug that no fake could show:
parameters were encoded with their own type while the cached statement declared the type the
server inferred, so `id = $1` failed and `price > $1` returned wrong rows.

The catalog row `test.services-stack` asked for MinIO. MinIO's images are no longer published on
Docker Hub or quay.io, so the compose file cannot pull them.

## Decision

- `testenv/docker-compose.yml` runs every service Rigel talks to from official images at pinned
  tags, bound to 127.0.0.1 on high ports, with memory limits and health checks.
  `scripts/test-services.sh` starts it, seeds it through Rigel's own write path, and runs every
  live suite plus the demo collection (`testenv/collection`).
- Live tests are gated on `RIGEL_TEST_SERVICES=1`. Without it they skip, so `cargo test
  --workspace` stays offline (the "no network in tests" rule).
- The S3 server is RustFS (Apache-2.0, S3-compatible, verifies SigV4). `pm.storage` needs no
  change: it speaks the S3 API, and `kind = "minio"` still works.
- Services too heavy for an 8 GB Docker VM next to the rest (OpenSearch) go in the compose
  `full` profile (`FULL=1`).

## Consequences

- A catalog row gets `verify = "live"` only when a test in these suites exercises it.
- Elasticsearch, Tempo, NATS JetStream, Redis streams, real AWS and Azure Blob are not in the
  stack. Their rows keep the evidence they had.
- SQL Server has no arm64 image. On Apple Silicon it runs under Rosetta (`platform:
  linux/amd64`) and needs 2 GB.
