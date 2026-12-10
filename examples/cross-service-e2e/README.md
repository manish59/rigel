# ShopKit: cross-service end-to-end tests with Rigel

ShopKit is a small shop built from five microservices, Postgres, Redis and Kafka. This
project tests it the way a real user and a real operator would: every scenario drives the
**HTTP API**, then looks **inside** at the databases, the Redis keys, the Kafka events the
services publish, and the **e-mails** the app sends, all in one run, all in one language
(Rigel TOML + Python). It covers every HTTP method and every auth type the app uses, and it
shows the same project doing end-to-end tests, test-data generation and load tests.

## Quick start (any computer with Docker: macOS, Linux, Windows)

```sh
docker compose -f examples/cross-service-e2e/docker-compose.yml run --build --rm --use-aliases e2e
```

(PowerShell, cmd and bash all accept that line.) The same thing from a shell:

```sh
examples/cross-service-e2e/run.sh test
```

This starts the whole app, waits until every container is healthy, builds the Rigel CLI from
this repository into a runner image, runs the suite inside the compose network and writes
reports to `examples/cross-service-e2e/reports/` (`e2e.html`, `e2e.xml`, `e2e.json`). The exit
code is the test result. The first run compiles Rigel (several minutes); later runs reuse the
cached image. `./run.sh down` stops everything and deletes the data.

Other commands:

| Command | What it does |
|---|---|
| `./run.sh test` | End-to-end suite (`collections/e2e`) |
| `./run.sh fake-data [N]` | Generate N customers, products and orders (`FAKE_CLEANUP=1` removes them afterwards; `SEED=7` changes the seed) |
| `./run.sh load [browse\|checkout]` | Load test profile |
| `./run.sh down` | Stop the app and delete the data |
| `./run.sh up`, `e2e-host`, `fake-data-host`, `load-host`, `validate` | Host mode: use a `rigel` on your machine (`RIGEL=/path/to/rigel`), the app from `up`, environment `local` |

## What this proves

One scenario crosses every layer. For example, placing an order: the request goes through the
nginx gateway to the orders service, which reads the cart from Redis through the cart service
and prices it from the catalog; the row appears in PostgreSQL with exactly the totals the
pricing rules give; `order.placed` appears on Kafka; the catalog consumes it, reserves stock
and publishes `inventory.reserved`; orders takes a (fake) payment, confirms the order and
publishes `order.confirmed`; notifications turn that into an e-mail that Rigel captures and
reads. Rigel checks every hop, not just the final HTTP answer.

```
                         Rigel (this project)
        HTTP            SQL          Kafka          Redis        SMTP (capture)
          |              |             |              |               ^
          v              |             |              |               |
     +---------+         |             |              |               |
     | gateway |         |             |              |               |
     +----+----+         v             v              v               |
   /auth  | /catalog /cart /orders   +---------------------------+     |
     +----+-----+------+------+-----> postgres  redis   kafka     |    |
     |identity|catalog| cart |orders|  +---------------------------+    |
     +--------+-------+------+------+            ^                      |
                         user-events, catalog-events,                   |
                         order-events, inventory-events                 |
                                     v                                  |
                              +---------------+   SMTP                  |
                              | notifications +-------------------------+
                              +---------------+
```

## Credentials (published on purpose, throwaway demo values)

| What | Value |
|---|---|
| Postgres | user `shop`, password `shop-pass`, databases `identity`, `catalog`, `orders` (host port 25432) |
| Redis | no password (host port 26379) |
| Kafka | plaintext, no auth (host port 29092) |
| Catalog admin (HTTP Basic) | `admin` / `admin-pass` (read + write) |
| Catalog viewer (HTTP Basic) | `viewer` / `viewer-pass` (read only: writes get 403) |
| Partner API key (header `X-API-Key`) | `partner-key-123` |
| Customer JWT secret (HS256) | `shopkit-dev-jwt-secret-change-me` |
| Internal JWT secret (HS256, warehouse to orders) | `shopkit-internal-secret` |
| OAuth2 client `backoffice` | secret `backoffice-secret`, scopes `orders:read orders:admin` |
| OAuth2 client `reporting` | secret `reporting-secret`, scope `orders:read` |
| Seeded customers | `customer01@shop.test` ... `customer50@shop.test`, password `Passw0rd!`, verified |
| SMTP (outgoing) | `host.docker.internal:2525` (host mode) or `rigel-runner:2525` (compose), no TLS, no auth |

None of these values are in the Rigel project files: the files hold only names (rule: no
secret values in files). They are supplied at run time (see "Secrets" below).

## The tests (`project/collections/e2e`)

| Folder | Story | HTTP | DB | Kafka | Redis | Mail |
|---|---|---|---|---|---|---|
| `01-smoke` | Every service is healthy; every datastore holds its seed data | gateway + 5 service health checks, categories | seeded users, OAuth clients, 48 products, coupons | all 4 topics reachable | PING | |
| `02-signup-email-verification` | Sign up, verify by code, verify by link, log in, profile | POST signup/verify/login/refresh, GET/PATCH `/auth/me`, GET verify-link, Basic `/users` | unverified then verified row, hashed password | `user.registered`, `user.verified` | `verify:<email>` exists with TTL, then is gone; `refresh:<token>` | "Verify your ShopKit account": code and link |
| `03-catalog-admin` | Admin manages a product; cache and events follow | POST/GET/PATCH/PUT/DELETE; Basic admin and viewer, wrong password, API key | product row, join to category | `product.created`, `price.changed`, `product.deleted` | `product:<sku>` cache MISS then HIT, TTL, deleted on change | |
| `04-place-order` | **The headline test**: browse, cart, order, saga, payment, ship | filters and sort, cart POST/PATCH/DELETE, order + idempotent replay, PATCH address, OAuth2 admin list, Rigel-signed JWT ship | order row with exactly the computed totals, items, stock decrement, reservations, payment PAID | `order.placed`, `inventory.reserved`, `order.confirmed`, `order.shipped` | `cart:<user_id>` hash, `idem:` key, `orders:audit` stream | "Order confirmed" with total, "Your order has shipped" |
| `05-unhappy-paths` | Things that must fail cleanly | 409 insufficient stock, 400 empty cart, 422 coupons, 409 invalid state | REJECTED with stock unchanged, DECLINED payment, stock restored, REFUNDED | `inventory.rejected`, `order.rejected`, `order.payment_failed`, `inventory.released`, `order.cancelled` | | "Payment failed for order" |
| `06-security` | Who may do what | no/garbage/wrong-secret/expired/wrong-audience tokens, IDOR, scopes, OAuth2 errors, internal JWT errors, SQL-looking input, 429 after bad logins | order untouched after IDOR attempts; refund visible | | `login_fail:<email>` counter | |

Every folder uses run-unique data (`pm.run.email`, a SKU containing the run id), cleans up
through the API in its teardown (which always runs) and a final database sweep of the run's own
rows, so runs can repeat and run in parallel. Scripts share helpers in
`collections/e2e/scripts/lib/shop.py`.

## Fake data (`project/collections/fake-data`)

Generators driven by `pm.faker` and the run seed. One iteration creates a customer (signup,
verified through the captured mail), a product with a random category, price and stock, and a
random order for a random seeded customer (random card incl. `tok_declined`, optional coupon).

```sh
./run.sh fake-data 25            # = rigel run ... -n 25 --seed 42
SEED=7 ./run.sh fake-data 100
FAKE_CLEANUP=1 ./run.sh fake-data 10   # remove what the run created afterwards
```

The same seed gives the same names, prices and orders; the report prints the seed.

## Load tests (`project/collections/load`)

Profiles live in `load/*.load.toml`:

* `browse`: catalog reads (list, search, detail from the Redis cache, categories), 20 virtual
  users, thresholds `p95<400ms`, `error_rate<1%`.
* `checkout`: a journey per virtual user: log in a seeded customer (`data/customers.csv`), add
  random seeded products, place an order with `tok_visa`, read it back; thresholds
  `p95<1500ms`, `error_rate<1%`. Seeded products have stock 100000, so the run never runs out.

```sh
./run.sh load browse
./run.sh load checkout
```

Reports: `reports/load-<profile>.html` and `.json`. The exit code is 1 when a threshold fails.
Load runs create many orders; `./run.sh down` resets everything.

## Secrets

`environments/local.toml` and `docker.toml` list every password, key and secret as a
`secret = true` variable with an empty value. A run supplies them as `RIGEL_SECRET_<NAME>`
(the variable name in capitals), for example `RIGEL_SECRET_ADMIN_PASSWORD`. `run.sh` and the
runner container export them from `app/.env` (the published demo values); in the Rigel desktop
app you can type them once into the environment editor (they go to the OS keychain).

## Explore it in the desktop app

```sh
./desktop-setup.sh
```

starts the stack, stores every secret of the `local` environment in the macOS keychain and
prints the remaining steps (open the project, trust it, start **Test services**). The project's
`services/services.toml` makes the mail catcher listen on port 2525, the port the app mails to,
so verification and order mails show up in the Inbox and `pm.mail` works. Then click any
folder of `e2e` on its own: every folder's setup creates what it needs (products, a verified
customer), so no folder depends on another one's run. For CLI runs in host mode the webhook
catcher uses `--http 127.0.0.1:18025` (8025 is often taken); `run.sh` already does that.

## Open it in the Rigel desktop app (manual steps)

1. Start the app: `./run.sh up`.
2. In Rigel choose **Open project** and pick `examples/cross-service-e2e/project`.
3. Select the environment `local` and fill the secret values from the table above (or from
   `app/.env`).
4. Open **Test services**: the project's `services/services.toml` makes the mail catcher
   listen on port **2525**, the same port the app mails to (`SMTP_PORT` in `app/.env`); the CLI
   (`./run.sh e2e-host`) uses the same port. `rigel run --capture` attaches to a running
   services set if one is up.
5. Run a folder or the whole `e2e` collection; every step shows its HTTP, database, Kafka,
   Redis and mail timeline.

## Layout

```
run.sh  README.md  CONTRACT.md  docker-compose.yml  runner/  app/  reports/
project/
  rigel-project.toml
  environments/        local.toml (host ports)   docker.toml (compose service names)
  connections/         databases/{identity,catalog,orders}-db, cache   messaging/events
  services/services.toml
  collections/{e2e, fake-data, load}
```
