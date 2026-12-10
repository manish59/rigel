"""Orders service: checkout, pricing, the fake payment, the saga and shipping."""

import asyncio
import uuid

import httpx
from fastapi import Depends, Header, Query, Request
from fastapi.responses import JSONResponse
from pydantic import BaseModel, Field

from shopkit import common as c

http: httpx.AsyncClient | None = None
PAID_TOKENS = {"tok_visa", "tok_mastercard"}


async def on_start(app):
    """HTTP client, defensive schema, and the inventory-events consumer."""
    global http
    http = httpx.AsyncClient(timeout=5)
    await c.pool.execute("CREATE TABLE IF NOT EXISTS processed_events (key text PRIMARY KEY, at timestamptz NOT NULL DEFAULT now())")
    return [c.spawn_consumer([c.TOPIC_INVENTORY], "orders", handle_inventory_event)]


async def on_stop(app):
    """Close the HTTP client."""
    if http:
        await http.aclose()


app = c.create_app("orders", "orders", database="orders", kafka=True, on_start=on_start, on_stop=on_stop)


# ---------------------------------------------------------------- helpers


async def audit(order_id, status: str) -> None:
    """XADD one entry to the orders:audit stream."""
    await c.redis.xadd("orders:audit", {"order_id": str(order_id), "status": status, "at": c.iso(c.now())})


async def load_items(order_ids: list) -> dict:
    rows = await c.pool.fetch(
        "SELECT order_id, sku, name, quantity, unit_price_cents, line_total_cents FROM order_items WHERE order_id = ANY($1::uuid[]) ORDER BY sku",
        order_ids,
    )
    out: dict = {}
    for r in rows:
        out.setdefault(r["order_id"], []).append(
            {
                "sku": r["sku"],
                "name": r["name"],
                "quantity": r["quantity"],
                "unit_price_cents": r["unit_price_cents"],
                "line_total_cents": r["line_total_cents"],
            }
        )
    return out


def order_json(row, items: list) -> dict:
    """Public shape of an order row."""
    return {
        "id": str(row["id"]),
        "user_id": str(row["user_id"]),
        "email": row["email"],
        "status": row["status"],
        "payment_status": row["payment_status"],
        "items": items,
        "subtotal_cents": row["subtotal_cents"],
        "discount_cents": row["discount_cents"],
        "shipping_cents": row["shipping_cents"],
        "total_cents": row["total_cents"],
        "currency": row["currency"],
        "coupon": row["coupon"],
        "shipping_address": row["shipping_address"],
        "reason": row["reason"],
        "carrier": row["carrier"],
        "tracking_number": row["tracking_number"],
        "created_at": c.iso(row["created_at"]),
        "updated_at": c.iso(row["updated_at"]),
    }


async def render(rows) -> list[dict]:
    items = await load_items([r["id"] for r in rows]) if rows else {}
    return [order_json(r, items.get(r["id"], [])) for r in rows]


async def get_row(order_id: str, user_id: str | None = None):
    """Fetch an order row; 404 when missing or (with user_id) owned by someone else."""
    try:
        oid = uuid.UUID(order_id)
    except ValueError:
        raise c.not_found("order not found")
    row = await c.pool.fetchrow("SELECT * FROM orders WHERE id = $1", oid)
    if row is None or (user_id is not None and str(row["user_id"]) != user_id):
        raise c.not_found("order not found")
    return row


# ---------------------------------------------------------------- create


class Address(BaseModel):
    name: str = Field(min_length=1)
    line1: str = Field(min_length=1)
    city: str = Field(min_length=1)
    postal_code: str = Field(min_length=1)
    country: str = Field(min_length=1)


class Payment(BaseModel):
    card_token: str = Field(min_length=1)


class NewOrder(BaseModel):
    shipping_address: Address
    payment: Payment
    coupon: str | None = None


async def upstream(method: str, url: str, **kw) -> httpx.Response:
    try:
        return await http.request(method, url, **kw)
    except httpx.HTTPError as exc:
        raise c.ApiError(502, "upstream_error", f"{url} unreachable: {exc.__class__.__name__}")


@app.post("/orders")
async def create_order(
    body: NewOrder,
    request: Request,
    claims: dict = Depends(c.current_customer),
    idempotency_key: str | None = Header(None),
):
    user_id = claims["sub"]
    idem_key = f"idem:{user_id}:{idempotency_key}" if idempotency_key else None
    order_id = uuid.uuid4()
    if idem_key:
        if not await c.redis.set(idem_key, str(order_id), nx=True, ex=86400):
            return await replay(idem_key, user_id)
    try:
        return await place(body, request, claims, order_id)
    except BaseException:
        if idem_key:
            await c.redis.delete(idem_key)
        raise


async def replay(idem_key: str, user_id: str) -> JSONResponse:
    """The same Idempotency-Key was used before: return that order."""
    for _ in range(40):
        existing = await c.redis.get(idem_key)
        if existing:
            row = await c.pool.fetchrow("SELECT * FROM orders WHERE id = $1", uuid.UUID(existing))
            if row is not None:
                return JSONResponse((await render([row]))[0], status_code=200, headers={"Idempotent-Replay": "true"})
        else:
            raise c.ApiError(409, "idempotency_conflict", "the first request with this key failed, retry")
        await asyncio.sleep(0.1)
    raise c.ApiError(409, "idempotency_conflict", "the first request with this key is still running")


async def place(body: NewOrder, request: Request, claims: dict, order_id: uuid.UUID) -> JSONResponse:
    auth = {"Authorization": request.headers["authorization"]}
    cart_url = c.env("CART_URL", "http://cart:8000")
    catalog_url = c.env("CATALOG_URL", "http://catalog:8000")
    resp = await upstream("GET", f"{cart_url}/cart", headers=auth)
    if resp.status_code != 200:
        raise c.ApiError(502, "upstream_error", f"cart answered {resp.status_code}")
    lines = resp.json()["items"]
    if not lines:
        raise c.ApiError(400, "cart_empty", "the cart is empty")

    items, subtotal = [], 0
    results = await asyncio.gather(*[upstream("GET", f"{catalog_url}/catalog/products/{ln['sku']}") for ln in lines])
    for ln, r in zip(lines, results):
        if r.status_code != 200:
            raise c.ApiError(409, "product_unavailable", f"{ln['sku']} is no longer available")
        prod = r.json()
        line_total = prod["price_cents"] * ln["quantity"]
        subtotal += line_total
        items.append((ln["sku"], prod["name"], ln["quantity"], prod["price_cents"], line_total))

    coupon, discount = None, 0
    if body.coupon:
        code = body.coupon.strip().upper()
        row = await c.pool.fetchrow("SELECT percent_off, min_subtotal_cents, active FROM coupons WHERE code = $1", code)
        if row is None or not row["active"] or subtotal < row["min_subtotal_cents"]:
            raise c.ApiError(422, "invalid_coupon", f"coupon {body.coupon} cannot be applied")
        coupon = code
        discount = subtotal * row["percent_off"] // 100
    shipping = 0 if subtotal - discount >= 5000 else 499
    total = subtotal - discount + shipping

    async with c.pool.acquire() as conn:
        async with conn.transaction():
            row = await conn.fetchrow(
                "INSERT INTO orders (id, user_id, email, status, payment_status, subtotal_cents, discount_cents, shipping_cents, "
                "total_cents, currency, coupon, shipping_address, card_token) "
                "VALUES ($1,$2,$3,'PENDING','PENDING',$4,$5,$6,$7,'USD',$8,$9,$10) RETURNING *",
                order_id,
                uuid.UUID(claims["sub"]),
                claims["email"],
                subtotal,
                discount,
                shipping,
                total,
                coupon,
                body.shipping_address.model_dump(),
                body.payment.card_token,
            )
            await conn.executemany(
                "INSERT INTO order_items (order_id, sku, name, quantity, unit_price_cents, line_total_cents) VALUES ($1,$2,$3,$4,$5,$6)",
                [(order_id, *it) for it in items],
            )
    await upstream("DELETE", f"{cart_url}/cart", headers=auth)
    await audit(order_id, "PENDING")
    await c.publish(
        c.TOPIC_ORDER,
        str(order_id),
        "order.placed",
        order_id=str(order_id),
        user_id=claims["sub"],
        email=claims["email"],
        items=[{"sku": it[0], "quantity": it[2]} for it in items],
        total_cents=total,
    )
    return JSONResponse((await render([row]))[0], status_code=201)


# ---------------------------------------------------------------- customer reads / changes


@app.get("/orders")
async def list_orders(
    status: str | None = None,
    limit: int = Query(20, ge=1, le=100),
    offset: int = Query(0, ge=0),
    claims: dict = Depends(c.current_customer),
):
    uid = uuid.UUID(claims["sub"])
    args: list = [uid]
    where = "user_id = $1"
    if status:
        args.append(status.upper())
        where += " AND status = $2"
    total = await c.pool.fetchval(f"SELECT count(*) FROM orders WHERE {where}", *args)
    rows = await c.pool.fetch(f"SELECT * FROM orders WHERE {where} ORDER BY created_at DESC, id LIMIT {limit} OFFSET {offset}", *args)
    return {"items": await render(rows), "total": total}


@app.get("/orders/{order_id}")
async def get_order(order_id: str, claims: dict = Depends(c.current_customer)):
    row = await get_row(order_id, claims["sub"])
    return (await render([row]))[0]


class PatchOrder(BaseModel):
    shipping_address: Address


@app.patch("/orders/{order_id}")
async def patch_order(order_id: str, body: PatchOrder, claims: dict = Depends(c.current_customer)):
    row = await get_row(order_id, claims["sub"])
    async with c.pool.acquire() as conn:
        async with conn.transaction():
            row = await conn.fetchrow("SELECT * FROM orders WHERE id = $1 FOR UPDATE", row["id"])
            if row["status"] not in ("PENDING", "CONFIRMED"):
                raise c.ApiError(409, "invalid_state", f"order is {row['status']}")
            row = await conn.fetchrow(
                "UPDATE orders SET shipping_address = $2, updated_at = now() WHERE id = $1 RETURNING *",
                row["id"],
                body.shipping_address.model_dump(),
            )
    return (await render([row]))[0]


async def cancel(order_id) -> dict:
    """Cancel a PENDING or CONFIRMED order, refunding a paid one."""
    async with c.pool.acquire() as conn:
        async with conn.transaction():
            row = await conn.fetchrow("SELECT * FROM orders WHERE id = $1 FOR UPDATE", order_id)
            if row["status"] not in ("PENDING", "CONFIRMED"):
                raise c.ApiError(409, "invalid_state", f"order is {row['status']}")
            payment_status = row["payment_status"]
            if payment_status == "PAID":
                payment_status = "REFUNDED"
                await conn.execute("UPDATE payments SET status = 'REFUNDED' WHERE order_id = $1", order_id)
            row = await conn.fetchrow(
                "UPDATE orders SET status = 'CANCELLED', payment_status = $2, updated_at = now() WHERE id = $1 RETURNING *",
                order_id,
                payment_status,
            )
    await audit(order_id, "CANCELLED")
    await c.publish(c.TOPIC_ORDER, str(order_id), "order.cancelled", order_id=str(order_id), user_id=str(row["user_id"]), email=row["email"])
    return (await render([row]))[0]


@app.delete("/orders/{order_id}")
async def cancel_order(order_id: str, claims: dict = Depends(c.current_customer)):
    row = await get_row(order_id, claims["sub"])
    return await cancel(row["id"])


# ---------------------------------------------------------------- admin (OAuth client tokens)


async def read_scope(claims: dict = Depends(c.access_claims)) -> dict:
    c.require_scope(claims, "orders:read")
    return claims


async def admin_scope(claims: dict = Depends(c.access_claims)) -> dict:
    c.require_scope(claims, "orders:admin")
    return claims


@app.get("/admin/orders")
async def admin_list(
    status: str | None = None,
    email: str | None = None,
    limit: int = Query(20, ge=1, le=100),
    offset: int = Query(0, ge=0),
    _: dict = Depends(read_scope),
):
    args: list = []
    where = ["true"]
    if status:
        args.append(status.upper())
        where.append(f"status = ${len(args)}")
    if email:
        args.append(email.strip().lower())
        where.append(f"email = ${len(args)}")
    clause = " AND ".join(where)
    total = await c.pool.fetchval(f"SELECT count(*) FROM orders WHERE {clause}", *args)
    rows = await c.pool.fetch(f"SELECT * FROM orders WHERE {clause} ORDER BY created_at DESC, id LIMIT {limit} OFFSET {offset}", *args)
    return {"items": await render(rows), "total": total}


@app.post("/admin/orders/{order_id}/refund")
async def admin_refund(order_id: str, _: dict = Depends(admin_scope)):
    row = await get_row(order_id)
    return await cancel(row["id"])


# ---------------------------------------------------------------- internal (warehouse)


class Ship(BaseModel):
    carrier: str = Field(min_length=1)
    tracking_number: str = Field(min_length=1)


@app.post("/internal/orders/{order_id}/ship")
async def ship(order_id: str, body: Ship, request: Request):
    c.internal_claims(request)
    row = await get_row(order_id)
    async with c.pool.acquire() as conn:
        async with conn.transaction():
            row = await conn.fetchrow("SELECT * FROM orders WHERE id = $1 FOR UPDATE", row["id"])
            if row["status"] != "CONFIRMED":
                raise c.ApiError(409, "invalid_state", f"order is {row['status']}")
            row = await conn.fetchrow(
                "UPDATE orders SET status = 'SHIPPED', carrier = $2, tracking_number = $3, updated_at = now() WHERE id = $1 RETURNING *",
                row["id"],
                body.carrier,
                body.tracking_number,
            )
    await audit(row["id"], "SHIPPED")
    await c.publish(
        c.TOPIC_ORDER,
        str(row["id"]),
        "order.shipped",
        order_id=str(row["id"]),
        user_id=str(row["user_id"]),
        email=row["email"],
        carrier=body.carrier,
        tracking_number=body.tracking_number,
    )
    return (await render([row]))[0]


# ---------------------------------------------------------------- saga: inventory events


async def handle_inventory_event(event: dict) -> None:
    """Pay for reserved orders, reject the ones without stock."""
    kind = event.get("type")
    if kind not in ("inventory.reserved", "inventory.rejected"):
        return
    order_id = uuid.UUID(event["order_id"])
    outcome = None
    async with c.pool.acquire() as conn:
        async with conn.transaction():
            if not await c.first_time(conn, event):
                c.log("event_duplicate", type=kind, order_id=str(order_id))
                return
            row = await conn.fetchrow("SELECT * FROM orders WHERE id = $1 FOR UPDATE", order_id)
            if row is None or row["status"] != "PENDING":
                c.log("event_ignored", type=kind, order_id=str(order_id), status=row["status"] if row else None)
                return
            if kind == "inventory.rejected":
                row = await conn.fetchrow(
                    "UPDATE orders SET status='REJECTED', reason='out_of_stock', updated_at=now() WHERE id=$1 RETURNING *", order_id
                )
                outcome = ("order.rejected", "REJECTED", {"reason": "out_of_stock"})
            elif row["card_token"] in PAID_TOKENS:
                await conn.execute(
                    "INSERT INTO payments (id, order_id, amount_cents, status, card_token) VALUES ($1,$2,$3,'PAID',$4) ON CONFLICT DO NOTHING",
                    uuid.uuid4(),
                    order_id,
                    row["total_cents"],
                    row["card_token"],
                )
                row = await conn.fetchrow(
                    "UPDATE orders SET status='CONFIRMED', payment_status='PAID', updated_at=now() WHERE id=$1 RETURNING *", order_id
                )
                outcome = ("order.confirmed", "CONFIRMED", {"total_cents": row["total_cents"]})
            else:
                await conn.execute(
                    "INSERT INTO payments (id, order_id, amount_cents, status, card_token) VALUES ($1,$2,$3,'DECLINED',$4) ON CONFLICT DO NOTHING",
                    uuid.uuid4(),
                    order_id,
                    row["total_cents"],
                    row["card_token"],
                )
                row = await conn.fetchrow(
                    "UPDATE orders SET status='PAYMENT_FAILED', payment_status='DECLINED', reason='card_declined', updated_at=now() "
                    "WHERE id=$1 RETURNING *",
                    order_id,
                )
                outcome = ("order.payment_failed", "PAYMENT_FAILED", {"reason": "card_declined"})
    etype, status, extra = outcome
    await audit(order_id, status)
    await c.publish(
        c.TOPIC_ORDER,
        str(order_id),
        etype,
        order_id=str(order_id),
        user_id=str(row["user_id"]),
        email=row["email"],
        **extra,
    )
