# ShopKit demo app

Small e-commerce microservices built to be tested end to end with Rigel. The exact contract
(endpoints, status codes, events, keys, schema) is `../CONTRACT.md`. All credentials below are
throwaway values, published on purpose.

## Start / stop

```sh
cd app
docker compose up -d --build --wait     # returns when every container is healthy
bash scripts/smoke.sh                   # signup -> verify -> cart -> order -> ship
docker compose down -v                  # stop and wipe all data
```

Needs Docker with Compose v2. Everything binds to `127.0.0.1` only. The compose file is
standalone and can be `include:`d by another compose file (service names `gateway`, `postgres`,
`redis`, `kafka` are stable, all services have healthchecks, no `container_name`).

## Ports and credentials

| Service | Host port | In network |
|---|---|---|
| gateway (nginx, use this one) | 18080 | `gateway:80` |
| identity / catalog / cart / orders | 18081 / 18082 / 18083 / 18084 | `<name>:8000` |
| notifications (health only) | 18085 | `notifications:8000` |
| postgres | 25432 | `postgres:5432` |
| redis | 26379 | `redis:6379` |
| kafka (advertised `127.0.0.1:29092`) | 29092 | `kafka:9092` |

| What | Value |
|---|---|
| Postgres | `shop` / `shop-pass`; databases `identity`, `catalog`, `orders` |
| Catalog admin (Basic) | `admin` / `admin-pass`; viewer (read only) `viewer` / `viewer-pass` |
| Partner API key (`X-API-Key`) | `partner-key-123` |
| JWT secret / internal (warehouse) secret | `shopkit-dev-jwt-secret-change-me` / `shopkit-internal-secret` |
| OAuth2 clients | `backoffice` / `backoffice-secret` (`orders:read orders:admin`), `reporting` / `reporting-secret` (`orders:read`) |
| Customers | `customer01@shop.test` ... `customer50@shop.test`, password `Passw0rd!` (verified) |
| Coupons | `WELCOME10` (10 %), `BIG20` (20 %, min $100), `EXPIRED5` (inactive) |
| Card tokens | `tok_visa`, `tok_mastercard` pay; `tok_declined` (or anything else) is declined |
| Special products | `ELEC-001` $49.99, `BOOK-001` $29.99, `TEST-LIMITED` (stock 3), `TEST-SOLDOUT` (stock 0) |

Settings live in `.env` (same as `.env.example`).

## Email

`notifications` sends mail over SMTP. `SMTP_HOSTS` (comma list of `host:port`, default
`rigel-runner:2525,host.docker.internal:2525`) is tried in order per mail with a short timeout;
the first host that accepts wins. So mail reaches the Rigel runner container when it is on the
network, else a catcher on your machine, e.g. `rigel capture serve --smtp 127.0.0.1:2525`.
Docker Desktop (macOS) delivers `host.docker.internal` to a listener bound on `127.0.0.1`. On
Linux, `host-gateway` points at the docker bridge, so bind the catcher to `0.0.0.0:2525` (with
`--allow-remote`). With no listener, the send is logged (`mail_failed`) and skipped. The
verification link is `http://localhost:18080/auth/verify-link?...`.

## Walkthrough

```sh
B=http://127.0.0.1:18080; H='Content-Type: application/json'
curl -s $B/auth/signup -H "$H" -d '{"email":"me+a@test.local","password":"Passw0rd!","name":"Me"}'
CODE=$(docker compose exec -T redis redis-cli --raw GET verify:me+a@test.local)
curl -s $B/auth/verify -H "$H" -d "{\"email\":\"me+a@test.local\",\"code\":\"$CODE\"}"
TOKEN=$(curl -s $B/auth/login -H "$H" -d '{"email":"me+a@test.local","password":"Passw0rd!"}' | python3 -c 'import sys,json;print(json.load(sys.stdin)["access_token"])')
curl -s $B/cart/items -H "Authorization: Bearer $TOKEN" -H "$H" -d '{"sku":"ELEC-001","quantity":2}'
curl -s $B/orders -H "Authorization: Bearer $TOKEN" -H "$H" -d '{"shipping_address":{"name":"Me","line1":"1 Main St","city":"Springfield","postal_code":"12345","country":"US"},"payment":{"card_token":"tok_visa"},"coupon":"WELCOME10"}'
# poll GET /orders/<id> until CONFIRMED; ship it with scripts/smoke.sh's warehouse JWT
```

## Architecture

```
client -> gateway (nginx) -> identity | catalog | cart | orders
identity      -> postgres(identity), redis (verify:, login_fail:, refresh:), kafka user-events
catalog       -> postgres(catalog), redis (product: cache), kafka catalog-events, inventory-events
cart          -> redis (cart:), HTTP catalog for prices and stock
orders        -> postgres(orders), redis (idem:, orders:audit), HTTP cart + catalog, kafka order-events
notifications <- kafka user-events, order-events -> SMTP
```

Order saga: `orders` publishes `order.placed`; `catalog` reserves stock in one transaction
(row locks) and publishes `inventory.reserved` or `inventory.rejected`; `orders` fakes the payment
and publishes `order.confirmed`, `order.payment_failed` or `order.rejected`; `catalog` releases
stock on `order.payment_failed` / `order.cancelled`. Consumers are idempotent (extra
`processed_events` tables and `notified:<event_id>` Redis keys, not in the contract). Every
service logs one JSON line per request and per consumed event (`docker compose logs -f orders`).

One image (`services/Dockerfile`, Python 3.12, FastAPI) runs all five services with a different
`command`. Code: `services/shopkit/{common,identity,catalog,cart,orders,notifications}.py`.
