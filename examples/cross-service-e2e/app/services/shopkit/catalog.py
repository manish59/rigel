"""Catalog service: categories, products, stock, and the inventory side of the order saga."""

import json
import re

import asyncpg
from fastapi import Depends, Query, Request
from fastapi.responses import JSONResponse, Response
from pydantic import BaseModel, Field

from shopkit import common as c

SELECT = (
    "SELECT p.sku, p.name, p.description, cat.slug AS category, p.price_cents, p.stock, p.active, p.updated_at "
    "FROM products p JOIN categories cat ON cat.id = p.category_id"
)
SKU_RE = re.compile(r"^[A-Za-z0-9._-]{1,64}$")


async def on_start(app):
    """Defensive schema for the saga, then start the order-events consumer."""
    await c.pool.execute("CREATE TABLE IF NOT EXISTS processed_events (key text PRIMARY KEY, at timestamptz NOT NULL DEFAULT now())")
    return [c.spawn_consumer([c.TOPIC_ORDER], "catalog", handle_order_event)]


app = c.create_app("catalog", "catalog", database="catalog", kafka=True, on_start=on_start)


def product_json(row) -> dict:
    """Public shape of a product row."""
    return {
        "sku": row["sku"],
        "name": row["name"],
        "description": row["description"],
        "category": row["category"],
        "price_cents": row["price_cents"],
        "currency": "USD",
        "stock": row["stock"],
        "active": row["active"],
        "updated_at": c.iso(row["updated_at"]),
    }


async def invalidate(*skus: str) -> None:
    """Drop the product cache for these skus."""
    if skus:
        await c.redis.delete(*[f"product:{s}" for s in skus])


# ---------------------------------------------------------------- reads


@app.get("/catalog/categories")
async def categories():
    rows = await c.pool.fetch(
        "SELECT cat.slug, cat.name, count(p.sku) FILTER (WHERE p.active) AS n "
        "FROM categories cat LEFT JOIN products p ON p.category_id = cat.id GROUP BY cat.id ORDER BY cat.id"
    )
    return [{"slug": r["slug"], "name": r["name"], "product_count": r["n"]} for r in rows]


@app.get("/catalog/products")
async def list_products(
    category: str | None = None,
    q: str | None = None,
    min_price: int | None = Query(None, ge=0),
    max_price: int | None = Query(None, ge=0),
    sort: str = Query("name", pattern="^(name|price_asc|price_desc)$"),
    limit: int = Query(20, ge=1, le=100),
    offset: int = Query(0, ge=0),
):
    where, args = ["p.active"], []

    def add(clause: str, value):
        args.append(value)
        where.append(clause.replace("?", f"${len(args)}"))

    if category:
        add("cat.slug = ?", category)
    if q:
        escaped = q.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_")
        add("(p.name ILIKE ? OR p.description ILIKE ?)", f"%{escaped}%")
    if min_price is not None:
        add("p.price_cents >= ?", min_price)
    if max_price is not None:
        add("p.price_cents <= ?", max_price)
    order = {"name": "p.name, p.sku", "price_asc": "p.price_cents, p.sku", "price_desc": "p.price_cents DESC, p.sku"}[sort]
    clause = " AND ".join(where)
    total = await c.pool.fetchval(
        f"SELECT count(*) FROM products p JOIN categories cat ON cat.id = p.category_id WHERE {clause}", *args
    )
    rows = await c.pool.fetch(f"{SELECT} WHERE {clause} ORDER BY {order} LIMIT {limit} OFFSET {offset}", *args)
    return {"items": [product_json(r) for r in rows], "total": total, "limit": limit, "offset": offset}


@app.get("/catalog/products/{sku}")
async def get_product(sku: str):
    key = f"product:{sku}"
    cached = await c.redis.get(key)
    if cached:
        return Response(cached, media_type="application/json", headers={"X-Cache": "HIT"})
    row = await c.pool.fetchrow(f"{SELECT} WHERE p.sku = $1 AND p.active", sku)
    if row is None:
        raise c.not_found(f"product {sku} not found")
    body = json.dumps(product_json(row))
    await c.redis.set(key, body, ex=300)
    return Response(body, media_type="application/json", headers={"X-Cache": "MISS"})


@app.get("/catalog/inventory")
async def inventory(skus: str = Query(...), _: None = Depends(c.require_api_key)):
    wanted = [s for s in (x.strip() for x in skus.split(",")) if s]
    rows = await c.pool.fetch(
        "SELECT p.sku, p.stock, COALESCE(sum(r.quantity) FILTER (WHERE r.status = 'RESERVED'), 0) AS reserved "
        "FROM products p LEFT JOIN reservations r ON r.sku = p.sku WHERE p.sku = ANY($1::text[]) GROUP BY p.sku ORDER BY p.sku",
        wanted,
    )
    return [{"sku": r["sku"], "stock": r["stock"], "reserved": int(r["reserved"])} for r in rows]


# ---------------------------------------------------------------- admin writes


class NewProduct(BaseModel):
    sku: str
    name: str = Field(min_length=1, max_length=200)
    description: str = ""
    category: str
    price_cents: int = Field(gt=0)
    stock: int = Field(ge=0)


class ReplaceProduct(BaseModel):
    name: str = Field(min_length=1, max_length=200)
    description: str = ""
    category: str
    price_cents: int = Field(gt=0)
    stock: int = Field(ge=0)
    active: bool = True


class PatchProduct(BaseModel):
    name: str | None = Field(None, min_length=1, max_length=200)
    description: str | None = None
    price_cents: int | None = Field(None, gt=0)
    stock: int | None = Field(None, ge=0)
    active: bool | None = None


async def category_id(slug: str) -> int:
    cid = await c.pool.fetchval("SELECT id FROM categories WHERE slug = $1", slug)
    if cid is None:
        raise c.validation(f"unknown category {slug}")
    return cid


async def fetch(sku: str):
    row = await c.pool.fetchrow(f"{SELECT} WHERE p.sku = $1", sku)
    if row is None:
        raise c.not_found(f"product {sku} not found")
    return row


@app.post("/catalog/products", status_code=201)
async def create_product(body: NewProduct, _: str = Depends(c.require_admin)):
    if not SKU_RE.match(body.sku):
        raise c.validation("sku may only contain letters, digits, dot, dash and underscore")
    cid = await category_id(body.category)
    try:
        await c.pool.execute(
            "INSERT INTO products (sku, name, description, category_id, price_cents, stock) VALUES ($1,$2,$3,$4,$5,$6)",
            body.sku,
            body.name,
            body.description,
            cid,
            body.price_cents,
            body.stock,
        )
    except asyncpg.UniqueViolationError:
        raise c.ApiError(409, "sku_taken", f"sku {body.sku} already exists")
    await invalidate(body.sku)
    await c.publish(c.TOPIC_CATALOG, body.sku, "product.created", sku=body.sku, name=body.name, price_cents=body.price_cents, stock=body.stock)
    return JSONResponse(product_json(await fetch(body.sku)), status_code=201)


@app.put("/catalog/products/{sku}")
async def replace_product(sku: str, body: ReplaceProduct, _: str = Depends(c.require_admin)):
    old = await fetch(sku)
    cid = await category_id(body.category)
    await c.pool.execute(
        "UPDATE products SET name=$2, description=$3, category_id=$4, price_cents=$5, stock=$6, active=$7, updated_at=now() WHERE sku=$1",
        sku,
        body.name,
        body.description,
        cid,
        body.price_cents,
        body.stock,
        body.active,
    )
    await invalidate(sku)
    if old["price_cents"] != body.price_cents:
        await c.publish(c.TOPIC_CATALOG, sku, "price.changed", sku=sku, old_price_cents=old["price_cents"], new_price_cents=body.price_cents)
    return product_json(await fetch(sku))


@app.patch("/catalog/products/{sku}")
async def patch_product(sku: str, body: PatchProduct, _: str = Depends(c.require_admin)):
    old = await fetch(sku)
    changes = {k: v for k, v in body.model_dump(exclude_unset=True).items() if v is not None}
    if changes:
        sets = [f"{col} = ${i}" for i, col in enumerate(changes, start=2)]
        await c.pool.execute(f"UPDATE products SET {', '.join(sets)}, updated_at = now() WHERE sku = $1", sku, *changes.values())
    await invalidate(sku)
    new_price = changes.get("price_cents")
    if new_price is not None and new_price != old["price_cents"]:
        await c.publish(c.TOPIC_CATALOG, sku, "price.changed", sku=sku, old_price_cents=old["price_cents"], new_price_cents=new_price)
    return product_json(await fetch(sku))


@app.delete("/catalog/products/{sku}", status_code=204)
async def delete_product(sku: str, _: str = Depends(c.require_admin)):
    await fetch(sku)
    await c.pool.execute("DELETE FROM products WHERE sku = $1", sku)
    await invalidate(sku)
    await c.publish(c.TOPIC_CATALOG, sku, "product.deleted", sku=sku)
    return Response(status_code=204)


# ---------------------------------------------------------------- saga: order events


async def handle_order_event(event: dict) -> None:
    """React to order.placed (reserve stock) and order.payment_failed / order.cancelled (release)."""
    kind = event.get("type")
    if kind == "order.placed":
        await reserve(event)
    elif kind in ("order.payment_failed", "order.cancelled"):
        await release(event)


async def reserve(event: dict) -> None:
    order_id = event["order_id"]
    wanted: dict[str, int] = {}
    for item in event.get("items", []):
        wanted[item["sku"]] = wanted.get(item["sku"], 0) + int(item["quantity"])
    skus = sorted(wanted)
    short = None
    async with c.pool.acquire() as conn:
        async with conn.transaction():
            if not await c.first_time(conn, event):
                c.log("event_duplicate", type=event["type"], order_id=order_id)
                return
            rows = await conn.fetch("SELECT sku, stock FROM products WHERE sku = ANY($1::text[]) ORDER BY sku FOR UPDATE", skus)
            stock = {r["sku"]: r["stock"] for r in rows}
            for sku in skus:
                if stock.get(sku, -1) < wanted[sku]:
                    short = sku
                    break
            if short is None:
                for sku in skus:
                    await conn.execute("UPDATE products SET stock = stock - $2, updated_at = now() WHERE sku = $1", sku, wanted[sku])
                    await conn.execute(
                        "INSERT INTO reservations (order_id, sku, quantity, status) VALUES ($1::uuid,$2,$3,'RESERVED') ON CONFLICT DO NOTHING",
                        order_id,
                        sku,
                        wanted[sku],
                    )
    await invalidate(*skus)
    if short is None:
        await c.publish(c.TOPIC_INVENTORY, order_id, "inventory.reserved", order_id=order_id)
    else:
        await c.publish(c.TOPIC_INVENTORY, order_id, "inventory.rejected", order_id=order_id, reason="out_of_stock", sku=short)


async def release(event: dict) -> None:
    order_id = event["order_id"]
    async with c.pool.acquire() as conn:
        async with conn.transaction():
            if not await c.first_time(conn, event):
                c.log("event_duplicate", type=event["type"], order_id=order_id)
                return
            rows = await conn.fetch(
                "SELECT sku, quantity FROM reservations WHERE order_id = $1::uuid AND status = 'RESERVED' ORDER BY sku FOR UPDATE",
                order_id,
            )
            for r in rows:
                await conn.execute("UPDATE products SET stock = stock + $2, updated_at = now() WHERE sku = $1", r["sku"], r["quantity"])
            if rows:
                await conn.execute("UPDATE reservations SET status = 'RELEASED' WHERE order_id = $1::uuid AND status = 'RESERVED'", order_id)
    if rows:
        await invalidate(*[r["sku"] for r in rows])
        await c.publish(c.TOPIC_INVENTORY, order_id, "inventory.released", order_id=order_id)
