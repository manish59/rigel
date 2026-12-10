# ShopKit contract (app <-> Rigel tests)

ShopKit is a small e-commerce system built only to be tested end to end with Rigel. This file is
the single source of truth for both halves: `app/` (the microservices + Docker Compose) and
`project/` (the Rigel project that tests it). If the code and this file disagree, the code is wrong.

Every credential below is a throwaway value for this local demo. They are published on purpose.

## Topology

| Container | What | Host port (127.0.0.1) | In-network |
|---|---|---|---|
| `gateway` | nginx, routes by path prefix | 18080 | `gateway:80` |
| `identity` | users, signup, email verification, login (JWT), OAuth2 client credentials | 18081 | `identity:8000` |
| `catalog` | categories, products, prices, stock, inventory reservations | 18082 | `catalog:8000` |
| `cart` | carts in Redis | 18083 | `cart:8000` |
| `orders` | orders, coupons, payments (fake), saga, shipping | 18084 | `orders:8000` |
| `notifications` | Kafka consumer that sends email over SMTP | 18085 (health only) | `notifications:8000` |
| `postgres` | PostgreSQL 16, databases `identity`, `catalog`, `orders` | 25432 | `postgres:5432` |
| `redis` | Redis 7 | 26379 | `redis:6379` |
| `kafka` | Apache Kafka 3.8 KRaft single node | 29092 (advertised `127.0.0.1:29092`) | `kafka:9092` |
| `kafka-init` | creates the topics, then exits | - | - |

Gateway routes (prefix kept, no rewriting): `/auth/`, `/oauth/`, `/users` -> identity;
`/catalog/` -> catalog; `/cart` -> cart; `/orders`, `/admin/orders`, `/internal/orders` -> orders.
`GET /health` on the gateway answers `{"status":"ok","service":"gateway"}`.

Every service answers `GET /health` and `GET /<prefix>/health` (`/auth/health`, `/catalog/health`,
`/cart/health`, `/orders/health`) with `{"status":"ok","service":"<name>"}` (200), after its
Postgres/Redis/Kafka connections are up.

## Credentials (all in `app/.env`, published on purpose)

| What | Value |
|---|---|
| Postgres | user `shop`, password `shop-pass`, databases `identity`, `catalog`, `orders` |
| Redis | no password |
| Kafka | plaintext, no auth |
| Catalog admin (HTTP Basic) | `admin` / `admin-pass` (read + write) |
| Catalog viewer (HTTP Basic) | `viewer` / `viewer-pass` (read only: writes get 403) |
| Partner API key (header `X-API-Key`) | `partner-key-123` |
| Customer JWT secret (HS256) | `JWT_SECRET=shopkit-dev-jwt-secret-change-me` |
| Internal JWT secret (HS256, warehouse -> orders) | `INTERNAL_JWT_SECRET=shopkit-internal-secret` |
| OAuth2 client `backoffice` | secret `backoffice-secret`, scopes `orders:read orders:admin` |
| OAuth2 client `reporting` | secret `reporting-secret`, scope `orders:read` |
| Seeded customers | `customer01@shop.test` ... `customer50@shop.test`, password `Passw0rd!`, verified |
| SMTP (outgoing) | `SMTP_HOST=host.docker.internal`, `SMTP_PORT=2525`, no TLS, no auth |

## Conventions

- JSON in and out. Money is integer cents (`*_cents`), currency always `"USD"`.
- Errors: `{"error": {"code": "<snake_case>", "message": "<human text>"}}` with the status below.
  Validation errors: 422 with code `validation_error`. Missing/invalid auth: 401 with code
  `unauthorized` and a `WWW-Authenticate` header (`Bearer` or `Basic realm="shopkit"`).
  Authenticated but not allowed: 403 `forbidden`.
- Emails are compared lowercase. Addresses with `+` (e.g. `run-ab12cd34+alice@test.local`) must
  be accepted: Rigel uses them for per-run inboxes.
- IDs are UUID strings. Timestamps are ISO-8601 UTC.
- Kafka events: JSON value, key = the aggregate id (user_id, order_id or sku). Every event has
  `type`, `event_id` (uuid), `occurred_at`, plus the fields listed.

## Kafka topics (3 partitions each, created by `kafka-init`)

| Topic | Producer | Events |
|---|---|---|
| `user-events` | identity | `user.registered {user_id, email, name}`, `user.verified {user_id, email}`, `user.deleted {user_id, email}` |
| `catalog-events` | catalog | `product.created {sku, name, price_cents, stock}`, `price.changed {sku, old_price_cents, new_price_cents}`, `product.deleted {sku}` |
| `order-events` | orders | `order.placed {order_id, user_id, email, items:[{sku, quantity}], total_cents}`, `order.confirmed {order_id, user_id, email, total_cents}`, `order.rejected {order_id, user_id, email, reason}`, `order.payment_failed {order_id, user_id, email, reason}`, `order.cancelled {order_id, user_id, email}`, `order.shipped {order_id, user_id, email, carrier, tracking_number}` |
| `inventory-events` | catalog | `inventory.reserved {order_id}`, `inventory.rejected {order_id, reason:"out_of_stock", sku}`, `inventory.released {order_id}` |

Consumer groups: `catalog` (order-events), `orders` (inventory-events), `notifications`
(user-events, order-events). `auto_offset_reset = earliest`. Consumers are idempotent per
`order_id` / `event_id` (a replayed event changes nothing).

## Redis keys

| Key | Type | Owner | Meaning |
|---|---|---|---|
| `verify:<email>` | string, TTL 900 s | identity | the 6-digit verification code |
| `login_fail:<email>` | counter, TTL 600 s | identity | failed logins; 5 or more -> 429 `too_many_attempts`; deleted on success |
| `refresh:<token>` | string (user_id), TTL 7 d | identity | refresh tokens |
| `product:<sku>` | string (product JSON), TTL 300 s | catalog | cache of `GET /catalog/products/<sku>`; deleted on any change to that product or its stock |
| `cart:<user_id>` | hash sku -> quantity, TTL 7 d | cart | the cart |
| `idem:<user_id>:<Idempotency-Key>` | string (order_id), TTL 24 h | orders | idempotent order creation |
| `orders:audit` | stream | orders | one `XADD` per order status change: fields `order_id`, `status`, `at` |

## Postgres schema

Database `identity`:
- `users(id uuid pk, email text unique, name text, password_hash text, verified bool default false, role text default 'customer', created_at timestamptz)`
- `oauth_clients(client_id text pk, secret_hash text, scopes text)` (seeded from env)

Database `catalog`:
- `categories(id serial pk, slug text unique, name text)`
- `products(sku text pk, name text, description text, category_id int fk, price_cents int, stock int check (stock >= 0), active bool default true, created_at, updated_at)`
- `reservations(order_id uuid, sku text, quantity int, status text  -- RESERVED | RELEASED, created_at, pk(order_id, sku))`

Database `orders`:
- `orders(id uuid pk, user_id uuid, email text, status text, payment_status text, subtotal_cents int, discount_cents int, shipping_cents int, total_cents int, currency text, coupon text null, shipping_address jsonb, card_token text, reason text null, carrier text null, tracking_number text null, created_at, updated_at)`
- `order_items(order_id uuid fk, sku text, name text, quantity int, unit_price_cents int, line_total_cents int, pk(order_id, sku))`
- `payments(id uuid pk, order_id uuid unique, amount_cents int, status text  -- PAID | DECLINED | REFUNDED, card_token text, created_at)`
- `coupons(code text pk, percent_off int, min_subtotal_cents int default 0, active bool)`

Order `status`: `PENDING -> CONFIRMED -> SHIPPED`, or `PENDING -> REJECTED` (out of stock), or
`PENDING -> PAYMENT_FAILED`, or `PENDING|CONFIRMED -> CANCELLED`.
`payment_status`: `PENDING | PAID | DECLINED | REFUNDED`.

### Seed data

- Categories (6): `electronics`, `books`, `home`, `toys`, `sports`, `grocery`.
- Products (48, 8 per category) with realistic names, descriptions and prices between 199 and
  149999 cents, stock 100000 (so load tests never run out). SKU format `<CAT>-<NNN>`:
  `ELEC-001`..`ELEC-008`, `BOOK-001`.., `HOME-`, `TOYS-`, `SPRT-`, `GROC-`.
  Fixed for tests: `ELEC-001` "Wireless Earbuds" 4999 cents; `BOOK-001` "The Pragmatic Tester" 2999 cents.
- Plus `TEST-LIMITED` (stock 3, 1000 cents, category `toys`) and `TEST-SOLDOUT` (stock 0, 500 cents, category `toys`).
- Coupons: `WELCOME10` (10 %, min 0, active), `BIG20` (20 %, min 10000, active), `EXPIRED5` (5 %, inactive).
- Customers: identity seeds `customer01..50@shop.test` (password `Passw0rd!`, verified) on startup if missing.
- OAuth clients: identity seeds `backoffice` and `reporting` on startup.

## Pricing rules (orders)

`subtotal = sum(unit_price * quantity)` using the catalog's current price at order time.
Coupon: unknown, inactive or under `min_subtotal_cents` -> 422 `invalid_coupon`;
`discount = floor(subtotal * percent_off / 100)`. `shipping = 0` when `subtotal - discount >= 5000`,
else `499`. `total = subtotal - discount + shipping`.

## Endpoints

### identity

| Method + path | Auth | Request | Response |
|---|---|---|---|
| `POST /auth/signup` | none | `{email, password (>= 8 chars), name}` | 201 `{id, email, name, verified:false}`; 409 `email_taken`; 422. Side effects: users row; Redis `verify:<email>`; Kafka `user.registered` |
| `POST /auth/verify` | none | `{email, code}` | 200 `{id, email, verified:true}`; 400 `invalid_code`. Deletes `verify:<email>`; Kafka `user.verified` |
| `GET /auth/verify-link?email=&code=` | none | - | same as `POST /auth/verify` (the link in the email) |
| `POST /auth/resend-verification` | none | `{email}` | 202 `{}` (new code, new `user.registered` event) |
| `POST /auth/login` | none | `{email, password}` | 200 `{access_token, refresh_token, token_type:"Bearer", expires_in:900}`; 401 `invalid_credentials`; 403 `email_not_verified`; 429 `too_many_attempts` |
| `POST /auth/refresh` | none | `{refresh_token}` | 200 same shape as login; 401 |
| `GET /auth/me` | Bearer (customer) | - | 200 `{id, email, name, verified, role}` |
| `PATCH /auth/me` | Bearer | `{name}` | 200 updated user |
| `DELETE /auth/me` | Bearer | - | 204; Kafka `user.deleted` (used by test teardown) |
| `POST /oauth/token` | client id/secret in Basic header **or** form body | form `grant_type=client_credentials[&scope=...]` | 200 `{access_token, token_type:"Bearer", expires_in:900, scope}`; 401 `invalid_client`; 400 `invalid_scope` / `unsupported_grant_type` |
| `GET /users?limit=&offset=` | Basic `admin` | - | 200 `{items:[user], total}` |

Customer access token (HS256, `JWT_SECRET`): `sub`=user_id, `email`, `name`, `role`="customer",
`scope`="customer", `iss`="shopkit-identity", `aud`="shopkit", `iat`, `exp` (+900 s).
Client token: `sub`=client_id, `role`="service", `scope`=granted scopes (space separated), same iss/aud.
Every Bearer-protected service validates signature, `iss`, `aud` and `exp` (expired -> 401 code `token_expired`).

### catalog

| Method + path | Auth | Request | Response |
|---|---|---|---|
| `GET /catalog/categories` | none | - | 200 `[{slug, name, product_count}]` |
| `GET /catalog/products` | none | query `category, q (name/description contains, case-insensitive), min_price, max_price, sort=name|price_asc|price_desc, limit (1..100, default 20), offset` | 200 `{items:[product], total, limit, offset}` (active only) |
| `GET /catalog/products/{sku}` | none | - | 200 product, header `X-Cache: HIT|MISS`; 404 `not_found` |
| `POST /catalog/products` | Basic admin | `{sku, name, description, category (slug), price_cents > 0, stock >= 0}` | 201 product; 409 `sku_taken`; 422; Kafka `product.created` |
| `PUT /catalog/products/{sku}` | Basic admin | full body as POST minus `sku` | 200 product; cache deleted |
| `PATCH /catalog/products/{sku}` | Basic admin | any of `name, description, price_cents, stock, active` | 200 product; cache deleted; Kafka `price.changed` when the price changed |
| `DELETE /catalog/products/{sku}` | Basic admin | - | 204; cache deleted; Kafka `product.deleted` |
| `GET /catalog/inventory?skus=A,B` | `X-API-Key` | - | 200 `[{sku, stock, reserved}]` (`reserved` = sum of RESERVED reservations); 401 without/with a wrong key |

Product: `{sku, name, description, category, price_cents, currency, stock, active, updated_at}`.
`viewer` Basic credentials get 403 on POST/PUT/PATCH/DELETE; wrong Basic credentials get 401.

Catalog consumes `order-events`:
- `order.placed` -> in one transaction lock the rows, and if every item has `stock >= quantity`
  decrement stock, insert reservations (RESERVED), publish `inventory.reserved`; otherwise change
  nothing and publish `inventory.rejected {order_id, reason:"out_of_stock", sku:<first short sku>}`.
  Delete `product:<sku>` for every touched sku.
- `order.payment_failed` or `order.cancelled` -> restore stock of that order's RESERVED
  reservations, mark them RELEASED, publish `inventory.released`. Delete the product caches.

### cart (Bearer customer token)

| Method + path | Request | Response |
|---|---|---|
| `GET /cart` | - | 200 cart |
| `POST /cart/items` | `{sku, quantity >= 1}` | 201 cart (adds to an existing line); 404 `not_found` (unknown/inactive sku, asked from catalog over HTTP); 409 `insufficient_stock` when the new line quantity > stock |
| `PATCH /cart/items/{sku}` | `{quantity >= 0}` (0 removes) | 200 cart; 404 when the line is not in the cart; 409 `insufficient_stock` |
| `DELETE /cart/items/{sku}` | - | 200 cart; 404 when not in the cart |
| `DELETE /cart` | - | 204 |

Cart: `{items:[{sku, name, quantity, unit_price_cents, line_total_cents}], subtotal_cents, currency}`,
items sorted by sku, prices read live from catalog.

### orders

| Method + path | Auth | Request | Response |
|---|---|---|---|
| `POST /orders` | Bearer customer; optional `Idempotency-Key` header | `{shipping_address:{name, line1, city, postal_code, country}, payment:{card_token}, coupon?}` | 201 order (status `PENDING`). Reads the cart from the cart service with the caller's token, prices from catalog, clears the cart, publishes `order.placed`, XADD `orders:audit`. 400 `cart_empty`; 422 `invalid_coupon`. Same key again -> 200, same order, header `Idempotent-Replay: true` |
| `GET /orders?status=&limit=&offset=` | Bearer customer | - | 200 `{items:[order], total}` (own orders, newest first) |
| `GET /orders/{id}` | Bearer customer | - | 200 order; 404 `not_found` when it is another user's (never 403: no leak) |
| `PATCH /orders/{id}` | Bearer customer | `{shipping_address}` | 200; 409 `invalid_state` unless PENDING or CONFIRMED |
| `DELETE /orders/{id}` | Bearer customer | - | 200 order with status `CANCELLED` (payment `REFUNDED` if it was PAID, refunds row update); publishes `order.cancelled`; 409 `invalid_state` unless PENDING or CONFIRMED |
| `GET /admin/orders?status=&email=&limit=` | Bearer client token with scope `orders:read` | - | 200 `{items:[order], total}` all users; 403 for customer tokens or missing scope |
| `POST /admin/orders/{id}/refund` | Bearer client token with scope `orders:admin` | - | 200 order (CANCELLED/REFUNDED); 403 with only `orders:read` |
| `POST /internal/orders/{id}/ship` | JWT HS256 signed with `INTERNAL_JWT_SECRET`, claims `iss`="warehouse", `aud`="shopkit-internal" (`exp` checked when present) | `{carrier, tracking_number}` | 200 order `SHIPPED`; publishes `order.shipped`; 409 `invalid_state` unless CONFIRMED; 401 for a bad signature/iss/aud |

Order: `{id, user_id, email, status, payment_status, items:[{sku, name, quantity, unit_price_cents, line_total_cents}], subtotal_cents, discount_cents, shipping_cents, total_cents, currency, coupon, shipping_address, reason, carrier, tracking_number, created_at, updated_at}`.

Fake payment, on `inventory.reserved`: `card_token` `tok_visa` or `tok_mastercard` -> payments row
PAID, order `CONFIRMED`/`PAID`, publish `order.confirmed`. `tok_declined` (or anything else) ->
payments row DECLINED, order `PAYMENT_FAILED`/`DECLINED`, reason `card_declined`, publish
`order.payment_failed`. On `inventory.rejected` -> order `REJECTED`, reason `out_of_stock`, publish
`order.rejected`. Every status change XADDs `orders:audit`.

### notifications (Kafka -> SMTP)

From `SMTP_FROM="ShopKit <no-reply@shopkit.test>"`, plain text and HTML parts, to the event's email:

| Event | Subject | Body must contain |
|---|---|---|
| `user.registered` | `Verify your ShopKit account` | `Your verification code is <6 digits>` and the link `http://localhost:18080/auth/verify-link?email=<urlencoded>&code=<code>` (code read from Redis `verify:<email>`) |
| `order.confirmed` | `Order confirmed: <order_id>` | the order id and `Total: $<dollars>.<cents>` |
| `order.payment_failed` | `Payment failed for order <order_id>` | the order id |
| `order.shipped` | `Your order has shipped: <order_id>` | carrier and tracking number |

A failed SMTP send is logged and skipped (it never blocks the consumer).
