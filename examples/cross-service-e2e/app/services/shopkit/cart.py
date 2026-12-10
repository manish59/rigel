"""Cart service: one Redis hash per customer, prices read live from the catalog."""

import asyncio

import httpx
from fastapi import Depends
from fastapi.responses import Response
from pydantic import BaseModel, Field

from shopkit import common as c

http: httpx.AsyncClient | None = None


async def on_start(app):
    """Create the HTTP client used to read the catalog."""
    global http
    http = httpx.AsyncClient(base_url=c.env("CATALOG_URL", "http://catalog:8000"), timeout=5)
    return []


async def on_stop(app):
    """Close the HTTP client."""
    if http:
        await http.aclose()


app = c.create_app("cart", "cart", on_start=on_start, on_stop=on_stop)


async def product(sku: str) -> dict | None:
    """Read a product from the catalog; None when it is unknown or inactive."""
    try:
        resp = await http.get(f"/catalog/products/{sku}")
    except httpx.HTTPError as exc:
        raise c.ApiError(502, "upstream_error", f"catalog unreachable: {exc.__class__.__name__}")
    if resp.status_code == 404:
        return None
    if resp.status_code != 200:
        raise c.ApiError(502, "upstream_error", f"catalog answered {resp.status_code}")
    return resp.json()


def key(claims: dict) -> str:
    """Redis key of the caller's cart."""
    return f"cart:{claims['sub']}"


async def view(claims: dict) -> dict:
    """Render the cart with live prices, items sorted by sku."""
    lines = await c.redis.hgetall(key(claims))
    skus = sorted(lines)
    products = await asyncio.gather(*[product(s) for s in skus])
    items, subtotal = [], 0
    for sku, prod in zip(skus, products):
        if prod is None:
            continue
        qty = int(lines[sku])
        total = prod["price_cents"] * qty
        subtotal += total
        items.append(
            {"sku": sku, "name": prod["name"], "quantity": qty, "unit_price_cents": prod["price_cents"], "line_total_cents": total}
        )
    return {"items": items, "subtotal_cents": subtotal, "currency": "USD"}


async def save(claims: dict, sku: str, quantity: int) -> None:
    k = key(claims)
    if quantity <= 0:
        await c.redis.hdel(k, sku)
    else:
        await c.redis.hset(k, sku, quantity)
        await c.redis.expire(k, 7 * 86400)


@app.get("/cart")
async def get_cart(claims: dict = Depends(c.current_customer)):
    return await view(claims)


class AddItem(BaseModel):
    sku: str = Field(min_length=1)
    quantity: int = Field(ge=1)


@app.post("/cart/items", status_code=201)
async def add_item(body: AddItem, claims: dict = Depends(c.current_customer)):
    prod = await product(body.sku)
    if prod is None:
        raise c.not_found(f"product {body.sku} not found")
    current = int(await c.redis.hget(key(claims), body.sku) or 0)
    wanted = current + body.quantity
    if wanted > prod["stock"]:
        raise c.ApiError(409, "insufficient_stock", f"only {prod['stock']} of {body.sku} in stock")
    await save(claims, body.sku, wanted)
    return await view(claims)


class SetQuantity(BaseModel):
    quantity: int = Field(ge=0)


@app.patch("/cart/items/{sku}")
async def set_item(sku: str, body: SetQuantity, claims: dict = Depends(c.current_customer)):
    if not await c.redis.hexists(key(claims), sku):
        raise c.not_found(f"{sku} is not in the cart")
    if body.quantity > 0:
        prod = await product(sku)
        if prod is None:
            raise c.not_found(f"product {sku} not found")
        if body.quantity > prod["stock"]:
            raise c.ApiError(409, "insufficient_stock", f"only {prod['stock']} of {sku} in stock")
    await save(claims, sku, body.quantity)
    return await view(claims)


@app.delete("/cart/items/{sku}")
async def remove_item(sku: str, claims: dict = Depends(c.current_customer)):
    if not await c.redis.hdel(key(claims), sku):
        raise c.not_found(f"{sku} is not in the cart")
    return await view(claims)


@app.delete("/cart", status_code=204)
async def clear_cart(claims: dict = Depends(c.current_customer)):
    await c.redis.delete(key(claims))
    return Response(status_code=204)
