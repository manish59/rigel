# 0031: Connections first: what, where, do, remember

Date: 2026-12-06. Status: **proposed** (owner's concept, to decide after beta 2). Builds on
[0027](0027-connections-default-values-and-environment-overrides.md) and
[0030](0030-projects-environments-only-and-secret-policy.md).

## The concept in four words

| Concept | Answers | Stored | Example |
|---|---|---|---|
| **Connections** | *What* does my app talk to? | files, in git | `orders-api` (http), `orders-db` (postgres), `events` (kafka), `cache` (redis), `bastion` (ssh) |
| **Environments** | *Where*: which deployment? | files, in git | local / staging / prod: name, colour, production flag, a few test values |
| **Requests** | *Do*: what to send and check | files, in git | `connection = "orders-api"`, `POST /orders`, scripts, tests |
| **Run values** | *Remember*: what happened in this test | memory only | `token`, `product_id`, `coupon_code`, `order_id` |

- A **connection** owns everything about a service: base URL, auth, headers, TLS, proxy,
  timeouts (HTTP); host, database, credentials by reference (databases); brokers, SASL, MSK IAM
  (Kafka); and can go `via` an **SSH** connection, which builds the tunnel and maps broker
  names (no `/etc/hosts`, no manual `ssh -L`).
- An **environment** is mostly a switch: it picks every connection's per-environment values at
  once (one grid, connections × environments) and turns the production guards on.
- A **request** names a connection and a path. A full URL with no connection still works for
  quick one-off calls.
- **Run values** are set by scripts and extract rules, read by any later request, database
  check or message wait, never written to files (optional "keep after restart" into the
  git-ignored `environments/.local/`). A **Values panel** shows each value, who set it and when,
  with edit, clear and reset.
- A **journey** is an ordered list of requests across collections (login → create product →
  create coupon → place order → check DB → check Kafka), saved at project level.
- **Functional test and load test are the same journey at a different scale**: each virtual
  user has its own run values; a setup step runs once per user (login); every check still runs
  under load; failures keep full samples. The answer is "checkout handles ~120 purchases/s with
  p95 < 500 ms", not only "endpoint X does N requests/s".

## Reuse, do not rebuild

| Needed | Already built (reuse) | New work |
|---|---|---|
| Connection files, Default + per-env overrides, grid | ADR 0027: `connection.rs` (overlay, env sections), Connections window grid | add `kind = "http"` and `kind = "ssh"`; `via` |
| Secrets by reference | keychain per project id, `*_var`, `RIGEL_SECRET_*` (ADR 0030) | none |
| DB, Kafka, Redis, queues, storage, logs | `rigel-db`, `rigel-stream` (incl. MSK IAM), `rigel-queues`, `rigel-integrations`, `pm.db`, `pm.messages` | pass MSK IAM region to scripts |
| Environments as the switch | ADR 0030 picker, grid, duplicate, key sync | shrink to name/colour/production + test values |
| Run values | ADR 0030 run-value layer (`Workspace.run`, runner scopes) | Values panel; optional keep in `.local` |
| Request auth, TLS, proxy | existing `Auth` schemes and request settings | move to the HTTP connection (request may override) |
| Journeys | collection runner (`Runner`), folders, `only` targets | project-level journey file across collections |
| Load tests | `rigel-engine::load` (VUs, iterations, arrival rate, stages, thresholds) | per-VU setup step, per-VU run values check, `load.debug-log` |
| Imports | Postman/Insomnia/Bruno importers | map `{{base_url}}` + collection auth to an HTTP connection |

## Consequences

- One mental model for every service and every kind of test.
- Variables shrink to test values; most "where" configuration moves into connections.
- A model change touching requests, runner, load, codegen and imports: after beta 2, in steps
  (HTTP connections first, then SSH `via`, then journeys).

## Open questions

- Does a request inherit its connection from its collection (`orders` collection →
  `orders-api`) so most requests name nothing?
- Per-environment test values: keep them in environment files, or as a "test data" connection?
