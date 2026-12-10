"""Identity service: signup, email verification, login (JWT), refresh, OAuth2 client credentials."""

import asyncio
import base64
import secrets
import uuid
from urllib.parse import parse_qs, unquote

import asyncpg
from fastapi import Depends, Query, Request
from fastapi.responses import JSONResponse, Response
from pydantic import BaseModel, Field

from shopkit import common as c

CLIENTS = {
    "backoffice": ("OAUTH_BACKOFFICE_SECRET", "backoffice-secret", "orders:read orders:admin"),
    "reporting": ("OAUTH_REPORTING_SECRET", "reporting-secret", "orders:read"),
}


async def seed() -> None:
    """Create customer01..50 and the OAuth clients when missing."""
    password = c.env("SEED_CUSTOMER_PASSWORD", "Passw0rd!")
    async with c.pool.acquire() as conn:
        for i in range(1, 51):
            email = f"customer{i:02d}@shop.test"
            exists = await conn.fetchval("SELECT 1 FROM users WHERE email = $1", email)
            if exists:
                continue
            pw = await asyncio.to_thread(c.hash_secret, password)
            await conn.execute(
                "INSERT INTO users (id, email, name, password_hash, verified, role) VALUES ($1,$2,$3,$4,true,'customer') ON CONFLICT DO NOTHING",
                uuid.uuid4(),
                email,
                f"Customer {i:02d}",
                pw,
            )
        for client_id, (env_name, default, scopes) in CLIENTS.items():
            exists = await conn.fetchval("SELECT 1 FROM oauth_clients WHERE client_id = $1", client_id)
            if not exists:
                digest = await asyncio.to_thread(c.hash_secret, c.env(env_name, default))
                await conn.execute(
                    "INSERT INTO oauth_clients (client_id, secret_hash, scopes) VALUES ($1,$2,$3) ON CONFLICT DO NOTHING",
                    client_id,
                    digest,
                    scopes,
                )
    c.log("seeded")


async def on_start(app):
    """Seed data once the connections are up."""
    await seed()
    return []


app = c.create_app("identity", "auth", database="identity", kafka=True, on_start=on_start)


def user_json(row) -> dict:
    """Public shape of a user row."""
    return {
        "id": str(row["id"]),
        "email": row["email"],
        "name": row["name"],
        "verified": row["verified"],
        "role": row["role"],
    }


def token_pair(user_id: str, email: str, name: str, role: str, refresh: str) -> dict:
    """Login response body."""
    access = c.make_token({"sub": user_id, "email": email, "name": name, "role": role, "scope": "customer"})
    return {"access_token": access, "refresh_token": refresh, "token_type": "Bearer", "expires_in": c.ACCESS_TTL}


async def issue_code(email: str) -> str:
    """Store a fresh 6-digit verification code for 15 minutes."""
    code = f"{secrets.randbelow(10**6):06d}"
    await c.redis.set(f"verify:{email}", code, ex=900)
    return code


# ---------------------------------------------------------------- signup / verify


class Signup(BaseModel):
    email: str
    password: str = Field(min_length=8, max_length=200)
    name: str = Field(min_length=1, max_length=200)


@app.post("/auth/signup", status_code=201)
async def signup(body: Signup):
    email = c.clean_email(body.email)
    pw = await asyncio.to_thread(c.hash_secret, body.password)
    user_id = uuid.uuid4()
    try:
        await c.pool.execute(
            "INSERT INTO users (id, email, name, password_hash) VALUES ($1,$2,$3,$4)",
            user_id,
            email,
            body.name.strip(),
            pw,
        )
    except asyncpg.UniqueViolationError:
        raise c.ApiError(409, "email_taken", "an account with this email already exists")
    await issue_code(email)
    await c.publish(c.TOPIC_USER, str(user_id), "user.registered", user_id=str(user_id), email=email, name=body.name.strip())
    return {"id": str(user_id), "email": email, "name": body.name.strip(), "verified": False}


class Verify(BaseModel):
    email: str
    code: str


async def do_verify(email: str, code: str) -> dict:
    email = email.strip().lower()
    stored = await c.redis.get(f"verify:{email}")
    if not stored or not secrets.compare_digest(stored, code.strip()):
        raise c.ApiError(400, "invalid_code", "the verification code is wrong or has expired")
    row = await c.pool.fetchrow("UPDATE users SET verified = true WHERE email = $1 RETURNING id", email)
    if row is None:
        raise c.ApiError(400, "invalid_code", "the verification code is wrong or has expired")
    await c.redis.delete(f"verify:{email}")
    await c.publish(c.TOPIC_USER, str(row["id"]), "user.verified", user_id=str(row["id"]), email=email)
    return {"id": str(row["id"]), "email": email, "verified": True}


@app.post("/auth/verify")
async def verify(body: Verify):
    return await do_verify(body.email, body.code)


@app.get("/auth/verify-link")
async def verify_link(email: str = Query(...), code: str = Query(...)):
    return await do_verify(email, code)


class Resend(BaseModel):
    email: str


@app.post("/auth/resend-verification", status_code=202)
async def resend(body: Resend):
    email = body.email.strip().lower()
    row = await c.pool.fetchrow("SELECT id, name, verified FROM users WHERE email = $1", email)
    if row is not None and not row["verified"]:
        await issue_code(email)
        await c.publish(c.TOPIC_USER, str(row["id"]), "user.registered", user_id=str(row["id"]), email=email, name=row["name"])
    return {}


# ---------------------------------------------------------------- login / refresh


class Login(BaseModel):
    email: str
    password: str


@app.post("/auth/login")
async def login(body: Login):
    email = body.email.strip().lower()
    fail_key = f"login_fail:{email}"
    fails = await c.redis.get(fail_key)
    if fails is not None and int(fails) >= 5:
        raise c.ApiError(429, "too_many_attempts", "too many failed logins, try again later", {"Retry-After": "600"})
    row = await c.pool.fetchrow("SELECT id, email, name, password_hash, verified, role FROM users WHERE email = $1", email)
    ok = row is not None and await asyncio.to_thread(c.verify_secret, body.password, row["password_hash"])
    if not ok:
        n = await c.redis.incr(fail_key)
        if n == 1:
            await c.redis.expire(fail_key, 600)
        raise c.unauthorized('Bearer error="invalid_credentials"', "invalid email or password", "invalid_credentials")
    if not row["verified"]:
        raise c.ApiError(403, "email_not_verified", "verify your email before logging in")
    await c.redis.delete(fail_key)
    refresh = secrets.token_urlsafe(32)
    await c.redis.set(f"refresh:{refresh}", str(row["id"]), ex=7 * 86400)
    return token_pair(str(row["id"]), row["email"], row["name"], row["role"], refresh)


class Refresh(BaseModel):
    refresh_token: str


@app.post("/auth/refresh")
async def refresh(body: Refresh):
    user_id = await c.redis.get(f"refresh:{body.refresh_token}")
    row = await c.pool.fetchrow("SELECT id, email, name, role FROM users WHERE id = $1", uuid.UUID(user_id)) if user_id else None
    if row is None:
        raise c.unauthorized('Bearer error="invalid_token"', "invalid refresh token", "invalid_refresh_token")
    return token_pair(str(row["id"]), row["email"], row["name"], row["role"], body.refresh_token)


# ---------------------------------------------------------------- me


async def load_me(claims: dict):
    try:
        uid = uuid.UUID(claims["sub"])
    except ValueError:
        raise c.unauthorized('Bearer error="invalid_token"', "invalid token")
    row = await c.pool.fetchrow("SELECT id, email, name, verified, role FROM users WHERE id = $1", uid)
    if row is None:
        raise c.unauthorized('Bearer error="invalid_token"', "account no longer exists")
    return row


@app.get("/auth/me")
async def me(claims: dict = Depends(c.current_customer)):
    return user_json(await load_me(claims))


class Patch(BaseModel):
    name: str = Field(min_length=1, max_length=200)


@app.patch("/auth/me")
async def patch_me(body: Patch, claims: dict = Depends(c.current_customer)):
    row = await load_me(claims)
    updated = await c.pool.fetchrow(
        "UPDATE users SET name = $2 WHERE id = $1 RETURNING id, email, name, verified, role", row["id"], body.name.strip()
    )
    return user_json(updated)


@app.delete("/auth/me", status_code=204)
async def delete_me(claims: dict = Depends(c.current_customer)):
    row = await load_me(claims)
    await c.pool.execute("DELETE FROM users WHERE id = $1", row["id"])
    await c.publish(c.TOPIC_USER, str(row["id"]), "user.deleted", user_id=str(row["id"]), email=row["email"])
    return Response(status_code=204)


# ---------------------------------------------------------------- OAuth2 client credentials


@app.post("/oauth/token")
async def oauth_token(request: Request):
    form = {k: v[0] for k, v in parse_qs((await request.body()).decode(errors="replace"), keep_blank_values=True).items()}
    client_id = client_secret = None
    header = request.headers.get("authorization", "")
    if header.lower().startswith("basic "):
        try:
            raw = base64.b64decode(header[6:].strip()).decode()
            client_id, _, client_secret = raw.partition(":")
            client_id, client_secret = unquote(client_id), unquote(client_secret)
        except Exception:
            pass
    if client_id is None:
        client_id, client_secret = form.get("client_id"), form.get("client_secret")
    row = await c.pool.fetchrow("SELECT secret_hash, scopes FROM oauth_clients WHERE client_id = $1", client_id or "")
    if row is None or not client_secret or not await asyncio.to_thread(c.verify_secret, client_secret, row["secret_hash"]):
        raise c.unauthorized('Basic realm="shopkit"', "invalid client credentials", "invalid_client")
    if form.get("grant_type") != "client_credentials":
        raise c.ApiError(400, "unsupported_grant_type", "only client_credentials is supported")
    allowed = row["scopes"].split()
    wanted = form.get("scope", "").split() or allowed
    if any(s not in allowed for s in wanted):
        raise c.ApiError(400, "invalid_scope", f"allowed scopes: {' '.join(allowed)}")
    scope = " ".join(wanted)
    token = c.make_token({"sub": client_id, "role": "service", "scope": scope})
    return JSONResponse(
        {"access_token": token, "token_type": "Bearer", "expires_in": c.ACCESS_TTL, "scope": scope},
        headers={"Cache-Control": "no-store"},
    )


# ---------------------------------------------------------------- admin listing


@app.get("/users")
async def list_users(
    limit: int = Query(20, ge=1, le=100),
    offset: int = Query(0, ge=0),
    _: str = Depends(c.require_admin),
):
    rows = await c.pool.fetch(
        "SELECT id, email, name, verified, role FROM users ORDER BY created_at, email LIMIT $1 OFFSET $2", limit, offset
    )
    total = await c.pool.fetchval("SELECT count(*) FROM users")
    return {"items": [user_json(r) for r in rows], "total": total}
