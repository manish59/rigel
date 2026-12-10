"""Shared plumbing for every ShopKit service: settings, connections, Kafka, JWT, auth, errors."""

import asyncio
import base64
import hashlib
import hmac
import json
import os
import secrets
import sys
import time
import uuid
from contextlib import asynccontextmanager
from datetime import datetime, timezone

import asyncpg
import jwt
import redis.asyncio as aioredis
from aiokafka import AIOKafkaConsumer, AIOKafkaProducer
from fastapi import FastAPI, Request
from fastapi.exceptions import RequestValidationError
from fastapi.responses import JSONResponse
from starlette.exceptions import HTTPException as StarletteHTTPException

# ---------------------------------------------------------------- settings


def env(name: str, default: str = "") -> str:
    """Read a setting from the environment."""
    return os.environ.get(name, default)


JWT_SECRET = env("JWT_SECRET", "shopkit-dev-jwt-secret-change-me")
INTERNAL_JWT_SECRET = env("INTERNAL_JWT_SECRET", "shopkit-internal-secret")
JWT_ISS = "shopkit-identity"
JWT_AUD = "shopkit"
ACCESS_TTL = 900

TOPIC_USER = "user-events"
TOPIC_CATALOG = "catalog-events"
TOPIC_ORDER = "order-events"
TOPIC_INVENTORY = "inventory-events"

SERVICE = "unknown"

# Connections, one process per service, filled by `create_app`.
pool: asyncpg.Pool | None = None
redis: aioredis.Redis | None = None
producer: AIOKafkaProducer | None = None


# ---------------------------------------------------------------- logging / time


def now() -> datetime:
    """Current UTC time."""
    return datetime.now(timezone.utc)


def iso(dt: datetime | None) -> str | None:
    """ISO-8601 UTC with milliseconds and a Z suffix."""
    if dt is None:
        return None
    return dt.astimezone(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")


def log(kind: str, **fields) -> None:
    """One structured JSON line on stdout."""
    line = {"ts": iso(now()), "service": SERVICE, "kind": kind, **fields}
    print(json.dumps(line, default=str), flush=True)


# ---------------------------------------------------------------- errors


class ApiError(Exception):
    """An error rendered as `{"error": {"code", "message"}}`."""

    def __init__(self, status: int, code: str, message: str, headers: dict | None = None):
        super().__init__(message)
        self.status = status
        self.code = code
        self.message = message
        self.headers = headers or {}


def error_response(status: int, code: str, message: str, headers: dict | None = None) -> JSONResponse:
    """Build the contract's error body."""
    return JSONResponse({"error": {"code": code, "message": message}}, status_code=status, headers=headers)


def unauthorized(challenge: str = "Bearer", message: str = "authentication required", code: str = "unauthorized") -> ApiError:
    """A 401 with a WWW-Authenticate challenge."""
    return ApiError(401, code, message, {"WWW-Authenticate": challenge})


def forbidden(message: str = "not allowed") -> ApiError:
    """A 403."""
    return ApiError(403, "forbidden", message)


def not_found(message: str = "not found") -> ApiError:
    """A 404."""
    return ApiError(404, "not_found", message)


def validation(message: str) -> ApiError:
    """A 422 validation error."""
    return ApiError(422, "validation_error", message)


# ---------------------------------------------------------------- passwords


def hash_secret(secret: str) -> str:
    """PBKDF2-SHA256 with a random salt, 10000 iterations (kept low so load tests stay fast)."""
    salt = secrets.token_bytes(16)
    digest = hashlib.pbkdf2_hmac("sha256", secret.encode(), salt, 10000)
    return f"pbkdf2_sha256$10000${salt.hex()}${digest.hex()}"


def verify_secret(secret: str, stored: str) -> bool:
    """Check a secret against a stored PBKDF2 hash."""
    try:
        _, iterations, salt, digest = stored.split("$")
        got = hashlib.pbkdf2_hmac("sha256", secret.encode(), bytes.fromhex(salt), int(iterations))
        return hmac.compare_digest(got.hex(), digest)
    except ValueError:
        return False


# ---------------------------------------------------------------- JWT


def make_token(claims: dict, ttl: int = ACCESS_TTL) -> str:
    """Sign an HS256 access token with the customer secret."""
    iat = int(time.time())
    payload = {"iss": JWT_ISS, "aud": JWT_AUD, "iat": iat, "exp": iat + ttl, **claims}
    return jwt.encode(payload, JWT_SECRET, algorithm="HS256")


def _decode(token: str, secret: str, iss: str, aud: str, require: list[str]) -> dict:
    try:
        return jwt.decode(
            token,
            secret,
            algorithms=["HS256"],
            audience=aud,
            issuer=iss,
            options={"require": require},
        )
    except jwt.ExpiredSignatureError:
        raise unauthorized('Bearer error="invalid_token"', "token expired", "token_expired")
    except jwt.PyJWTError:
        raise unauthorized('Bearer error="invalid_token"', "invalid token")


def bearer_token(request: Request) -> str:
    """Pull the Bearer token from the Authorization header."""
    header = request.headers.get("authorization", "")
    scheme, _, token = header.partition(" ")
    if scheme.lower() != "bearer" or not token.strip():
        raise unauthorized("Bearer")
    return token.strip()


async def access_claims(request: Request) -> dict:
    """Validated claims of a Bearer access token (customer or OAuth client)."""
    return _decode(bearer_token(request), JWT_SECRET, JWT_ISS, JWT_AUD, ["exp", "iss", "aud", "sub"])


async def current_customer(request: Request) -> dict:
    """Claims of a customer token; client tokens get 403."""
    claims = await access_claims(request)
    if claims.get("role") != "customer":
        raise forbidden("a customer token is required")
    return claims


def require_scope(claims: dict, scope: str) -> None:
    """403 unless a service token carries the scope."""
    if claims.get("role") != "service" or scope not in str(claims.get("scope", "")).split():
        raise forbidden(f"scope {scope} is required")


def internal_claims(request: Request) -> dict:
    """Validated warehouse token signed with INTERNAL_JWT_SECRET (exp checked when present)."""
    return _decode(bearer_token(request), INTERNAL_JWT_SECRET, "warehouse", "shopkit-internal", ["iss", "aud"])


def _basic(request: Request) -> tuple[str, str] | None:
    header = request.headers.get("authorization", "")
    scheme, _, value = header.partition(" ")
    if scheme.lower() != "basic":
        return None
    try:
        user, _, password = base64.b64decode(value.strip()).decode().partition(":")
    except Exception:
        return None
    return user, password


BASIC_CHALLENGE = 'Basic realm="shopkit"'


def basic_role(request: Request) -> str:
    """Return `admin` or `viewer` for valid Basic credentials, else 401."""
    creds = _basic(request)
    if creds is None:
        raise unauthorized(BASIC_CHALLENGE)
    user, password = creds
    for role, u, p in (
        ("admin", env("ADMIN_USER", "admin"), env("ADMIN_PASSWORD", "admin-pass")),
        ("viewer", env("VIEWER_USER", "viewer"), env("VIEWER_PASSWORD", "viewer-pass")),
    ):
        ok_user = hmac.compare_digest(user.encode(), u.encode())
        ok_pass = hmac.compare_digest(password.encode(), p.encode())
        if ok_user and ok_pass:
            return role
    raise unauthorized(BASIC_CHALLENGE, "invalid credentials")


async def require_admin(request: Request) -> str:
    """Basic auth as the catalog admin; the viewer gets 403."""
    role = basic_role(request)
    if role != "admin":
        raise forbidden("read-only credentials")
    return role


async def require_api_key(request: Request) -> None:
    """The partner API key in `X-API-Key`."""
    key = request.headers.get("x-api-key", "")
    if not key or not hmac.compare_digest(key.encode(), env("PARTNER_API_KEY", "partner-key-123").encode()):
        raise unauthorized('ApiKey realm="shopkit"', "a valid X-API-Key is required")


# ---------------------------------------------------------------- Kafka


async def publish(topic: str, key: str, etype: str, **fields) -> dict:
    """Publish an event (JSON value, key = aggregate id)."""
    event = {"type": etype, "event_id": str(uuid.uuid4()), "occurred_at": iso(now()), **fields}
    assert producer is not None
    await producer.send_and_wait(topic, json.dumps(event).encode(), key=str(key).encode())
    log("event_published", topic=topic, type=etype, key=str(key), event_id=event["event_id"])
    return event


class ConsumerHandle:
    """A running consumer task plus an event set once it has joined its group."""

    def __init__(self, task: asyncio.Task, ready: asyncio.Event):
        self.task = task
        self.ready = ready


def spawn_consumer(topics: list[str], group: str, handler) -> ConsumerHandle:
    """Run `handler(event)` for each message; restarts itself when the broker drops."""
    ready = asyncio.Event()
    bootstrap = env("KAFKA_BOOTSTRAP", "kafka:9092")

    async def runner():
        while True:
            consumer = AIOKafkaConsumer(
                *topics,
                bootstrap_servers=bootstrap,
                group_id=group,
                auto_offset_reset="earliest",
                enable_auto_commit=True,
                auto_commit_interval_ms=1000,
            )
            try:
                await consumer.start()
                ready.set()
                async for msg in consumer:
                    await _dispatch(msg, handler)
            except asyncio.CancelledError:
                await _quiet_stop(consumer)
                raise
            except Exception as exc:  # broker not ready yet, rebalance failure, ...
                log("consumer_error", group=group, error=repr(exc))
                await _quiet_stop(consumer)
                await asyncio.sleep(2)

    return ConsumerHandle(asyncio.create_task(runner()), ready)


async def _quiet_stop(consumer) -> None:
    try:
        await consumer.stop()
    except Exception:
        pass


async def _dispatch(msg, handler) -> None:
    try:
        event = json.loads(msg.value)
    except ValueError:
        log("event_invalid", topic=msg.topic, offset=msg.offset)
        return
    log(
        "event_consumed",
        topic=msg.topic,
        partition=msg.partition,
        type=event.get("type"),
        key=msg.key.decode() if msg.key else None,
        event_id=event.get("event_id"),
    )
    for attempt in range(1, 4):
        try:
            await handler(event)
            return
        except asyncio.CancelledError:
            raise
        except Exception as exc:
            log("event_failed", type=event.get("type"), attempt=attempt, error=repr(exc))
            await asyncio.sleep(0.5 * attempt)


async def first_time(conn, event: dict, id_field: str = "order_id") -> bool:
    """Record the event; False when its event_id or its (type, aggregate) was seen before."""
    keys = [event["event_id"], f"{event['type']}:{event.get(id_field)}"]
    rows = await conn.fetch(
        "INSERT INTO processed_events (key) SELECT unnest($1::text[]) ON CONFLICT DO NOTHING RETURNING key",
        keys,
    )
    return len(rows) == len(keys)


# ---------------------------------------------------------------- app factory


async def _retry(what: str, fn, attempts: int = 90):
    last = None
    for _ in range(attempts):
        try:
            return await fn()
        except Exception as exc:
            last = exc
            log("waiting", what=what, error=repr(exc))
            await asyncio.sleep(2)
    raise RuntimeError(f"{what} never became ready: {last!r}")


def create_app(service: str, prefix: str, *, database: str | None = None, kafka: bool = False, on_start=None, on_stop=None) -> FastAPI:
    """Build a FastAPI app with health routes, error handlers, request logging and connections."""
    global SERVICE
    SERVICE = service

    @asynccontextmanager
    async def lifespan(app: FastAPI):
        global pool, redis, producer
        handles: list[ConsumerHandle] = []
        if database:

            async def connect_db():
                async def init(conn):
                    await conn.set_type_codec("jsonb", encoder=json.dumps, decoder=json.loads, schema="pg_catalog")

                return await asyncpg.create_pool(
                    host=env("POSTGRES_HOST", "postgres"),
                    port=int(env("POSTGRES_PORT", "5432")),
                    user=env("POSTGRES_USER", "shop"),
                    password=env("POSTGRES_PASSWORD", "shop-pass"),
                    database=database,
                    min_size=2,
                    max_size=10,
                    init=init,
                )

            pool = await _retry("postgres", connect_db)

        async def connect_redis():
            client = aioredis.from_url(env("REDIS_URL", "redis://redis:6379/0"), decode_responses=True)
            await client.ping()
            return client

        redis = await _retry("redis", connect_redis)

        if kafka:

            async def connect_kafka():
                p = AIOKafkaProducer(bootstrap_servers=env("KAFKA_BOOTSTRAP", "kafka:9092"), acks="all")
                try:
                    await p.start()
                except Exception:
                    await _quiet_stop(p)
                    raise
                return p

            producer = await _retry("kafka", connect_kafka)

        if on_start:
            handles = await on_start(app) or []
        for h in handles:
            await asyncio.wait_for(h.ready.wait(), timeout=180)
        log("started")
        try:
            yield
        finally:
            for h in handles:
                h.task.cancel()
            if on_stop:
                await on_stop(app)
            if producer:
                await _quiet_stop(producer)
            if redis:
                await redis.aclose()
            if pool:
                await pool.close()

    app = FastAPI(title=f"ShopKit {service}", lifespan=lifespan, docs_url=None, redoc_url=None, openapi_url=None)

    async def health():
        return {"status": "ok", "service": service}

    app.add_api_route("/health", health, methods=["GET"])
    if prefix:
        app.add_api_route(f"/{prefix}/health", health, methods=["GET"])

    @app.exception_handler(ApiError)
    async def _api_error(request: Request, exc: ApiError):
        return error_response(exc.status, exc.code, exc.message, exc.headers)

    @app.exception_handler(RequestValidationError)
    async def _validation(request: Request, exc: RequestValidationError):
        parts = []
        for err in exc.errors():
            loc = ".".join(str(p) for p in err.get("loc", ()) if p not in ("body", "query", "path"))
            parts.append(f"{loc or 'request'}: {err.get('msg', 'invalid')}")
        return error_response(422, "validation_error", "; ".join(parts) or "invalid request")

    @app.exception_handler(StarletteHTTPException)
    async def _http(request: Request, exc: StarletteHTTPException):
        code = {404: "not_found", 405: "method_not_allowed"}.get(exc.status_code, "error")
        return error_response(exc.status_code, code, str(exc.detail))

    @app.exception_handler(Exception)
    async def _unhandled(request: Request, exc: Exception):
        log("unhandled_error", path=request.url.path, error=repr(exc))
        return error_response(500, "internal_error", "internal error")

    @app.middleware("http")
    async def _access_log(request: Request, call_next):
        start = time.perf_counter()
        status = 500
        try:
            response = await call_next(request)
            status = response.status_code
            return response
        finally:
            log(
                "request",
                method=request.method,
                path=request.url.path,
                status=status,
                ms=round((time.perf_counter() - start) * 1000, 1),
            )

    return app


# ---------------------------------------------------------------- misc helpers


def clean_email(email: str) -> str:
    """Lowercase and trim an email; 422 when it is not shaped like one."""
    value = email.strip().lower()
    local, at, domain = value.partition("@")
    if not at or not local or "." not in domain or " " in value or len(value) > 254:
        raise validation("email is not valid")
    return value


def read_json_default(value):
    """json.dumps default for UUID and datetime values."""
    if isinstance(value, uuid.UUID):
        return str(value)
    if isinstance(value, datetime):
        return iso(value)
    raise TypeError(type(value))


def stderr(*args) -> None:
    """Print to stderr."""
    print(*args, file=sys.stderr, flush=True)
