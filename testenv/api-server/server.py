#!/usr/bin/env python3
"""Rigel test API: a local HTTP server for manual and scripted end-to-end testing.

Python 3 standard library only. Binds 127.0.0.1. State is in memory; POST /reset clears it.

    python3 -I testenv/api-server/server.py [--port 18080]

Every credential here is a throwaway value for this server only. Do not reuse them.
"""

import argparse
import base64
import hashlib
import hmac
import json
import math
import os
import re
import secrets
import sys
import threading
import time
import traceback
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qsl, quote, unquote, urlencode, urlsplit

# --------------------------------------------------------------------------------------
# Test credentials (throwaway, documented in README.md)
# --------------------------------------------------------------------------------------

REALM = "rigel-test"
USERS = {"alice": "wonderland"}
BEARER_TOKEN = "test-token-123"
API_KEY = "key-abc"
JWT_SECRET = b"rigel-test-secret"
JWT_ACCESS_TTL = 300
JWT_REFRESH_TTL = 86400
HMAC_KEY = b"rigel-hmac-key"
HMAC_MAX_SKEW = 300
SIGV4_KEYS = {"AKIDRIGELTEST": "rigel-sigv4-secret"}
SIGV4_MAX_SKEW = 900
OAUTH_SCOPES = ("read", "write")
OAUTH_TOKEN_TTL = 3600
OAUTH_CODE_TTL = 120
DEVICE_GRANT = "urn:ietf:params:oauth:grant-type:device_code"
OAUTH_CLIENTS = {
    # Confidential client: every grant.
    "rigel-client": {
        "secret": "rigel-secret",
        "grants": {"client_credentials", "password", "authorization_code", "refresh_token", DEVICE_GRANT},
    },
    # Public client (no secret): browser and device flows; PKCE is required.
    "rigel-public": {
        "secret": None,
        "grants": {"authorization_code", "refresh_token", DEVICE_GRANT},
    },
}

MAX_BODY = 10 * 1024 * 1024
MAX_DELAY_MS = 10_000
MAX_REDIRECTS = 20
DIGEST_NONCE_TTL = 300
NONCE_KEY = secrets.token_bytes(32)
STARTED = time.time()

# --------------------------------------------------------------------------------------
# In-memory state
# --------------------------------------------------------------------------------------

LOCK = threading.RLock()
STATE = {}


def reset_state():
    """Clear every store and re-seed the items."""
    now = iso_now()
    with LOCK:
        STATE.clear()
        STATE.update(
            items={
                1: {"id": 1, "name": "keyboard", "price": 49.99, "tags": ["hardware"],
                    "created_at": now, "updated_at": now, "version": 1},
                2: {"id": 2, "name": "mouse", "price": 19.5, "tags": [],
                    "created_at": now, "updated_at": now, "version": 1},
            },
            next_item_id=3,
            used_refresh_jti=set(),
            oauth_tokens={},  # access token -> info
            oauth_refresh={},  # refresh token -> info
            oauth_codes={},  # code -> info
            device_codes={},  # device_code -> info
            sessions={},  # session id -> {user, created}
        )


def iso_now():
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


# --------------------------------------------------------------------------------------
# Errors
# --------------------------------------------------------------------------------------


class ApiError(Exception):
    """An error turned into a JSON response."""

    def __init__(self, status, error, message, headers=None, extra=None):
        super().__init__(message)
        self.status = status
        self.error = error
        self.message = message
        self.headers = headers or {}
        self.extra = extra or {}

    def body(self):
        out = {"error": self.error, "message": self.message, "status": self.status}
        out.update(self.extra)
        return out


class OAuthError(ApiError):
    """RFC 6749 section 5.2 error: {"error", "error_description"}."""

    def body(self):
        return {"error": self.error, "error_description": self.message}


def unauthorized(message, challenge, error="unauthorized", extra=None):
    return ApiError(401, error, message, headers={"WWW-Authenticate": challenge}, extra=extra)


# --------------------------------------------------------------------------------------
# Small helpers
# --------------------------------------------------------------------------------------


def b64url(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def b64url_decode(text):
    text = text.strip()
    pad = "=" * (-len(text) % 4)
    return base64.urlsafe_b64decode(text + pad)


def sha256_hex(data):
    return hashlib.sha256(data).hexdigest()


def hmac_hex(key, data):
    return hmac.new(key, data, hashlib.sha256).hexdigest()


def same(a, b):
    """Constant-time string comparison."""
    return hmac.compare_digest(str(a).encode("utf-8"), str(b).encode("utf-8"))


def clean(text, limit=300):
    """Printable, bounded text for logs and messages."""
    text = "".join(c if c.isprintable() else "?" for c in str(text))
    return text if len(text) <= limit else text[:limit] + "..."


def strict_json(data):
    """json.loads that rejects NaN and Infinity (they are not JSON)."""

    def no_constants(name):
        raise ValueError(f"{name} is not valid JSON")

    return json.loads(data.decode("utf-8"), parse_constant=no_constants)


def parse_cookies(header):
    out = {}
    for part in (header or "").split(";"):
        if "=" in part:
            k, v = part.split("=", 1)
            k = k.strip()
            if k:
                out[k] = v.strip().strip('"')
    return out


def query_dict(pairs):
    """Query/form pairs to a dict; a repeated key becomes a list."""
    out = {}
    for k, v in pairs:
        if k in out:
            if not isinstance(out[k], list):
                out[k] = [out[k]]
            out[k].append(v)
        else:
            out[k] = v
    return out


def media_type(content_type):
    return (content_type or "").split(";", 1)[0].strip().lower()


def header_param(content_type, name):
    for part in (content_type or "").split(";")[1:]:
        if "=" in part:
            k, v = part.split("=", 1)
            if k.strip().lower() == name:
                return v.strip().strip('"')
    return None


def parse_multipart(body, content_type):
    """Parse multipart/form-data into (fields, files). Raises ApiError on malformed input."""
    boundary = header_param(content_type, "boundary")
    if not boundary:
        raise ApiError(400, "bad_multipart", "multipart body without a boundary parameter in Content-Type")
    delim = b"--" + boundary.encode("latin-1")
    if delim not in body:
        raise ApiError(400, "bad_multipart", "multipart boundary not found in the body")
    fields, files = {}, []
    for chunk in body.split(delim)[1:]:
        if chunk.startswith(b"--"):
            break  # closing delimiter
        if chunk.startswith(b"\r\n"):
            chunk = chunk[2:]
        head, sep, content = chunk.partition(b"\r\n\r\n")
        if not sep:
            raise ApiError(400, "bad_multipart", "multipart part without a header/body separator")
        if content.endswith(b"\r\n"):
            content = content[:-2]
        headers = {}
        for line in head.decode("utf-8", "replace").split("\r\n"):
            if ":" in line:
                k, v = line.split(":", 1)
                headers[k.strip().lower()] = v.strip()
        disp = headers.get("content-disposition", "")
        name = header_param("x;" + disp.split(";", 1)[-1], "name") if ";" in disp else None
        filename = header_param("x;" + disp.split(";", 1)[-1], "filename") if ";" in disp else None
        if name is None:
            raise ApiError(400, "bad_multipart", "multipart part without a Content-Disposition name")
        if filename is not None:
            files.append({
                "field": name,
                "filename": filename,
                "content_type": headers.get("content-type", "application/octet-stream"),
                "size": len(content),
                "sha256": sha256_hex(content),
            })
        else:
            value = content.decode("utf-8", "replace")
            if name in fields:
                if not isinstance(fields[name], list):
                    fields[name] = [fields[name]]
                fields[name].append(value)
            else:
                fields[name] = value
    return fields, files


# --------------------------------------------------------------------------------------
# JWT (HS256)
# --------------------------------------------------------------------------------------


def jwt_encode(claims):
    header = b64url(json.dumps({"alg": "HS256", "typ": "JWT"}, separators=(",", ":")).encode())
    payload = b64url(json.dumps(claims, separators=(",", ":")).encode())
    signing_input = f"{header}.{payload}".encode("ascii")
    sig = b64url(hmac.new(JWT_SECRET, signing_input, hashlib.sha256).digest())
    return f"{header}.{payload}.{sig}"


def jwt_decode(token):
    """Verify an HS256 JWT and return its claims; raise ValueError with a reason otherwise."""
    parts = token.split(".")
    if len(parts) != 3:
        raise ValueError("token is not a JWT (expected three dot-separated parts)")
    try:
        header = json.loads(b64url_decode(parts[0]))
        claims = json.loads(b64url_decode(parts[1]))
        sig = b64url_decode(parts[2])
    except Exception:
        raise ValueError("token is not valid base64url JSON")
    if not isinstance(header, dict) or not isinstance(claims, dict):
        raise ValueError("token header and payload must be JSON objects")
    if header.get("alg") != "HS256":
        raise ValueError(f"algorithm {clean(header.get('alg'), 20)!s} is not accepted (only HS256)")
    expect = hmac.new(JWT_SECRET, f"{parts[0]}.{parts[1]}".encode("ascii"), hashlib.sha256).digest()
    if not hmac.compare_digest(sig, expect):
        raise ValueError("signature does not match (secret is rigel-test-secret)")
    exp = claims.get("exp")
    if not isinstance(exp, (int, float)) or isinstance(exp, bool) or not math.isfinite(exp):
        raise ValueError("token has no numeric exp claim")
    if exp <= time.time():
        raise ValueError(f"token expired {int(time.time() - exp)}s ago")
    return claims


def issue_jwt_pair(user):
    now = int(time.time())
    access = jwt_encode({"sub": user, "iat": now, "exp": now + JWT_ACCESS_TTL, "typ": "access",
                         "iss": REALM, "jti": secrets.token_hex(8)})
    refresh = jwt_encode({"sub": user, "iat": now, "exp": now + JWT_REFRESH_TTL, "typ": "refresh",
                          "iss": REALM, "jti": secrets.token_hex(8)})
    return {"access_token": access, "refresh_token": refresh, "token_type": "Bearer",
            "expires_in": JWT_ACCESS_TTL}


# --------------------------------------------------------------------------------------
# Digest (RFC 7616, MD5, qop=auth)
# --------------------------------------------------------------------------------------


def md5_hex(text):
    return hashlib.md5(text.encode("utf-8")).hexdigest()


def digest_nonce():
    ts = str(int(time.time()))
    mac = hmac_hex(NONCE_KEY, ts.encode())[:32]
    return b64url(f"{ts}:{mac}".encode())


def digest_nonce_state(nonce):
    """'ok', 'stale' or 'bad'."""
    try:
        ts, mac = b64url_decode(nonce).decode().split(":", 1)
        if not same(mac, hmac_hex(NONCE_KEY, ts.encode())[:32]):
            return "bad"
        return "ok" if time.time() - int(ts) <= DIGEST_NONCE_TTL else "stale"
    except Exception:
        return "bad"


def digest_challenge(stale=False):
    c = f'Digest realm="{REALM}", qop="auth", algorithm=MD5, nonce="{digest_nonce()}", opaque="{b64url(REALM.encode())}"'
    return c + (", stale=true" if stale else "")


DIGEST_PARAM = re.compile(r'([A-Za-z0-9_-]+)\s*=\s*(?:"((?:[^"\\]|\\.)*)"|([^,\s]*))')


def parse_auth_params(text):
    return {m.group(1).lower(): (m.group(2) if m.group(2) is not None else m.group(3))
            for m in DIGEST_PARAM.finditer(text)}


# --------------------------------------------------------------------------------------
# SigV4
# --------------------------------------------------------------------------------------


def aws_encode(text, safe="-_.~"):
    return quote(text, safe=safe)


def sigv4_canonical_query(raw):
    pairs = []
    for part in raw.split("&") if raw else []:
        if not part:
            continue
        k, _, v = part.partition("=")
        pairs.append((aws_encode(unquote(k)), aws_encode(unquote(v))))
    pairs.sort()
    return "&".join(f"{k}={v}" for k, v in pairs)


def sigv4_signing_key(secret, date, region, service):
    k = hmac.new(f"AWS4{secret}".encode(), date.encode(), hashlib.sha256).digest()
    k = hmac.new(k, region.encode(), hashlib.sha256).digest()
    k = hmac.new(k, service.encode(), hashlib.sha256).digest()
    return hmac.new(k, b"aws4_request", hashlib.sha256).digest()


# --------------------------------------------------------------------------------------
# OAuth 2.0
# --------------------------------------------------------------------------------------


def is_loopback_redirect(uri):
    try:
        u = urlsplit(uri)
    except ValueError:
        return False
    return u.scheme in ("http", "https") and (u.hostname or "") in ("127.0.0.1", "localhost", "::1")


def normalize_scope(requested):
    if requested is None or not requested.strip():
        return " ".join(OAUTH_SCOPES)
    scopes = requested.split()
    bad = [s for s in scopes if s not in OAUTH_SCOPES]
    if bad:
        raise OAuthError(400, "invalid_scope", f"unknown scope {clean(bad[0], 40)}; allowed: {' '.join(OAUTH_SCOPES)}")
    return " ".join(dict.fromkeys(scopes))


def issue_oauth(client_id, scope, subject, grant, with_refresh=True):
    access = "at_" + secrets.token_urlsafe(24)
    info = {"client_id": client_id, "scope": scope, "sub": subject, "grant": grant,
            "exp": time.time() + OAUTH_TOKEN_TTL}
    out = {"access_token": access, "token_type": "Bearer", "expires_in": OAUTH_TOKEN_TTL, "scope": scope}
    with LOCK:
        STATE["oauth_tokens"][access] = info
        if with_refresh:
            refresh = "rt_" + secrets.token_urlsafe(24)
            STATE["oauth_refresh"][refresh] = {"client_id": client_id, "scope": scope, "sub": subject}
            out["refresh_token"] = refresh
    return out


# --------------------------------------------------------------------------------------
# Request handler
# --------------------------------------------------------------------------------------

ROUTES = []


def route(methods, pattern):
    """Register a handler; methods None means any method."""

    def deco(fn):
        ROUTES.append((None if methods is None else set(methods.split()), re.compile(pattern + r"\Z"), fn))
        return fn

    return deco


class Handler(BaseHTTPRequestHandler):
    server_version = "RigelTestAPI/1.0"
    sys_version = ""
    protocol_version = "HTTP/1.1"

    # Any method name (GET, PURGE, PROPFIND, ...) goes to the same dispatcher.
    def __getattr__(self, name):
        if name.startswith("do_"):
            return self._dispatch
        raise AttributeError(name)

    def handle(self):
        try:
            super().handle()
        except (ConnectionResetError, BrokenPipeError, TimeoutError):
            pass

    def version_string(self):
        return self.server_version

    def log_message(self, fmt, *args):  # silence the default access log; we log in _dispatch
        pass

    def send_error(self, code, message=None, explain=None):
        """Malformed request lines/headers: answer in JSON like everything else."""
        self.close_connection = True
        body = json.dumps({"error": "bad_request", "message": clean(message or explain or "bad request"),
                           "status": code}).encode()
        try:
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Connection", "close")
            self.end_headers()
            if getattr(self, "command", None) != "HEAD" and code >= 200 and code not in (204, 304):
                self.wfile.write(body)
        except OSError:
            pass
        print(f"{iso_now()} {clean(getattr(self, 'command', None) or '-')} "
              f"{clean(getattr(self, 'path', None) or '-')} -> {code} (rejected: {clean(message or '')})", flush=True)

    # ---- request parsing ------------------------------------------------------------

    def _read_body(self):
        te = (self.headers.get("Transfer-Encoding") or "").lower()
        if "chunked" in te:
            data = bytearray()
            while True:
                line = self.rfile.readline(1024)
                try:
                    size = int(line.split(b";", 1)[0].strip(), 16)
                except ValueError:
                    self.close_connection = True
                    raise ApiError(400, "bad_request", "malformed chunked body")
                if size == 0:
                    while self.rfile.readline(1024) not in (b"\r\n", b"\n", b""):
                        pass
                    break
                if len(data) + size > MAX_BODY:
                    self.close_connection = True
                    raise ApiError(413, "payload_too_large", f"body exceeds {MAX_BODY} bytes")
                data += self.rfile.read(size)
                self.rfile.readline(1024)
            return bytes(data)
        length = self.headers.get("Content-Length")
        if length is None:
            return b""
        try:
            n = int(length)
            if n < 0:
                raise ValueError
        except ValueError:
            self.close_connection = True
            raise ApiError(400, "bad_request", "Content-Length is not a non-negative integer")
        if n > MAX_BODY:
            self.close_connection = True
            raise ApiError(413, "payload_too_large", f"body exceeds {MAX_BODY} bytes")
        return self.rfile.read(n) if n else b""

    def json_body(self, required=True):
        """Parse the body as a JSON value (400 on malformed JSON, 415 on a non-JSON type)."""
        if not self.body:
            if required:
                raise ApiError(400, "empty_body", "a JSON body is required")
            return None
        mt = media_type(self.headers.get("Content-Type"))
        if mt and not (mt == "application/json" or mt.endswith("+json")):
            raise ApiError(415, "unsupported_media_type",
                           f"expected Content-Type application/json, got {clean(mt, 80)}")
        try:
            return strict_json(self.body)
        except (UnicodeDecodeError, ValueError) as e:
            raise ApiError(400, "invalid_json", f"body is not valid JSON: {clean(e, 120)}")

    def form_or_json(self):
        """Credentials posted as JSON or as an urlencoded form."""
        mt = media_type(self.headers.get("Content-Type"))
        if mt == "application/x-www-form-urlencoded":
            return dict(parse_qsl(self.body.decode("utf-8", "replace"), keep_blank_values=True))
        data = self.json_body()
        if not isinstance(data, dict):
            raise ApiError(400, "invalid_body", "body must be a JSON object")
        return data

    def form_body(self):
        mt = media_type(self.headers.get("Content-Type"))
        if mt != "application/x-www-form-urlencoded":
            raise OAuthError(400, "invalid_request",
                             "token requests must be application/x-www-form-urlencoded")
        return dict(parse_qsl(self.body.decode("utf-8", "replace"), keep_blank_values=True))

    def cookies(self):
        return parse_cookies(self.headers.get("Cookie"))

    def bearer(self):
        auth = self.headers.get("Authorization") or ""
        scheme, _, value = auth.partition(" ")
        return value.strip() if scheme.lower() == "bearer" and value.strip() else None

    # ---- responses ------------------------------------------------------------------

    def send(self, status, body=None, headers=None, content_type="application/json"):
        if isinstance(body, (dict, list)):
            data = json.dumps(body, indent=2).encode("utf-8") + b"\n"
        elif isinstance(body, str):
            data = body.encode("utf-8")
        else:
            data = body or b""
        no_body = status in (204, 304) or status < 200
        self.send_response(status)
        if not no_body:
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(data)))
        for k, v in (headers or {}).items():
            for one in v if isinstance(v, list) else [v]:
                self.send_header(k, one)
        if self.close_connection:
            self.send_header("Connection", "close")
        self.end_headers()
        if self.command != "HEAD" and not no_body:
            self.wfile.write(data)
        self._status = status

    # ---- dispatch -------------------------------------------------------------------

    def _dispatch(self):
        start = time.monotonic()
        self._status = 0
        self.body = b""
        try:
            try:
                split = urlsplit(self.path)
            except ValueError:
                raise ApiError(400, "bad_request", "request target is not a valid URL")
            self.url_path = split.path or "/"
            self.raw_query = split.query
            self.query = query_dict(parse_qsl(split.query, keep_blank_values=True))
            self.body = self._read_body()
            allowed = set()
            for methods, pattern, fn in ROUTES:
                m = pattern.match(self.url_path)
                if not m:
                    continue
                if methods is not None and self.command not in methods and not (
                        self.command == "HEAD" and "GET" in methods):
                    allowed |= methods
                    continue
                fn(self, *m.groups())
                break
            else:
                if allowed:
                    raise ApiError(405, "method_not_allowed",
                                   f"{clean(self.command, 20)} is not allowed on {clean(self.url_path)}; "
                                   f"use {', '.join(sorted(allowed))}",
                                   headers={"Allow": ", ".join(sorted(allowed))})
                raise ApiError(404, "not_found", f"no route for {clean(self.url_path)}; GET / lists every endpoint")
        except ApiError as e:
            if not self._status:
                self.send(e.status, e.body(), headers=e.headers)
        except (ConnectionResetError, BrokenPipeError):
            self.close_connection = True
        except Exception as e:
            traceback.print_exc()
            if not self._status:
                self.close_connection = True
                self.send(500, {"error": "internal_error", "message": clean(f"{type(e).__name__}: {e}"),
                                "status": 500})
        ms = (time.monotonic() - start) * 1000
        print(f"{iso_now()} {clean(self.command, 20)} {clean(self.path)} -> {self._status} "
              f"({ms:.1f} ms, {len(self.body)} B in)", flush=True)


# --------------------------------------------------------------------------------------
# Public endpoints
# --------------------------------------------------------------------------------------


@route("GET", r"/")
def index(h):
    h.send(200, {"name": "Rigel test API", "docs": "testenv/api-server/README.md",
                 "openapi": "/openapi.yaml", "endpoints": ENDPOINTS})


@route("GET", r"/health")
def health(h):
    h.send(200, {"status": "ok", "uptime_s": round(time.time() - STARTED, 1), "time": iso_now()})


@route("GET", r"/openapi\.yaml")
def openapi(h):
    path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "openapi.yaml")
    try:
        with open(path, "r", encoding="utf-8") as f:
            text = f.read()
    except OSError as e:
        raise ApiError(500, "openapi_missing", f"cannot read openapi.yaml: {e}")
    base = f"http://127.0.0.1:{h.server.server_address[1]}"
    h.send(200, text.replace("http://127.0.0.1:18080", base), content_type="application/yaml")


@route("POST", r"/reset")
def reset(h):
    reset_state()
    h.send(200, {"reset": True, "items": 2})


@route(None, r"/echo(/.*)?")
def echo(h, _rest):
    ct = h.headers.get("Content-Type") or ""
    mt = media_type(ct)
    out = {
        "method": h.command,
        "path": h.url_path,
        "query": h.query,
        "headers": {k: v for k, v in h.headers.items()},
        "cookies": h.cookies(),
        "body": h.body.decode("utf-8", "replace") if len(h.body) <= 64 * 1024 else None,
        "body_size": len(h.body),
        "body_sha256": sha256_hex(h.body),
        "json": None,
        "form": None,
        "multipart": None,
    }
    if h.body and (mt == "application/json" or mt.endswith("+json")):
        try:
            out["json"] = strict_json(h.body)
        except (UnicodeDecodeError, ValueError) as e:
            out["json_error"] = clean(e, 120)
    elif mt == "application/x-www-form-urlencoded":
        out["form"] = query_dict(parse_qsl(h.body.decode("utf-8", "replace"), keep_blank_values=True))
    elif mt == "multipart/form-data":
        fields, files = parse_multipart(h.body, ct)
        out["multipart"] = {"fields": fields, "files": files}
    h.send(200, out)


@route("GET", r"/status/([^/]+)")
def status(h, code):
    try:
        n = int(code)
    except ValueError:
        raise ApiError(400, "bad_status", f"status code must be a number, got {clean(code, 20)}")
    if not 200 <= n <= 599:
        raise ApiError(400, "bad_status", "status code must be between 200 and 599")
    headers = {}
    if n == 401:
        headers["WWW-Authenticate"] = f'Bearer realm="{REALM}"'
    if n == 405:
        headers["Allow"] = "GET"
    if n in (429, 503):
        headers["Retry-After"] = "1"
    loc = h.query.get("location")
    if 300 <= n < 400 and isinstance(loc, str) and loc.startswith("/"):
        headers["Location"] = loc
    h.send(n, {"status": n, "message": f"you asked for {n}"}, headers=headers)


@route("GET", r"/delay/([^/]+)")
def delay(h, ms):
    try:
        n = int(ms)
    except ValueError:
        raise ApiError(400, "bad_delay", f"delay must be whole milliseconds, got {clean(ms, 20)}")
    if not 0 <= n <= MAX_DELAY_MS:
        raise ApiError(400, "bad_delay", f"delay must be between 0 and {MAX_DELAY_MS} ms")
    time.sleep(n / 1000)
    h.send(200, {"delayed_ms": n})


@route("GET", r"/headers")
def headers(h):
    h.send(200, {"headers": {k: v for k, v in h.headers.items()}})


@route("GET", r"/redirect/([^/]+)")
def redirect(h, n):
    try:
        k = int(n)
    except ValueError:
        raise ApiError(400, "bad_redirect", f"redirect count must be a number, got {clean(n, 20)}")
    if not 0 <= k <= MAX_REDIRECTS:
        raise ApiError(400, "bad_redirect", f"redirect count must be between 0 and {MAX_REDIRECTS}")
    code = h.query.get("status", "302")
    if code not in ("301", "302", "303", "307", "308"):
        raise ApiError(400, "bad_redirect", "status must be one of 301 302 303 307 308")
    if k == 0:
        h.send(200, {"redirect_chain": "done", "path": h.url_path})
        return
    nxt = f"/redirect/{k - 1}" + (f"?status={code}" if code != "302" else "")
    h.send(int(code), {"redirecting_to": nxt}, headers={"Location": nxt})


@route("GET", r"/cookies/set")
def cookies_set(h):
    pairs = parse_qsl(h.raw_query, keep_blank_values=True)
    if not pairs:
        raise ApiError(400, "no_cookies", "pass cookies as query parameters: /cookies/set?name=value")
    sets = [f"{quote(k, safe='')}={quote(v, safe='')}; Path=/" for k, v in pairs]
    h.send(200, {"set": dict(pairs)}, headers={"Set-Cookie": sets})


@route("GET", r"/cookies/delete")
def cookies_delete(h):
    names = [k for k, _ in parse_qsl(h.raw_query, keep_blank_values=True)]
    sets = [f"{quote(k, safe='')}=; Path=/; Max-Age=0" for k in names]
    h.send(200, {"deleted": names}, headers={"Set-Cookie": sets} if sets else None)


@route("GET", r"/cookies")
def cookies(h):
    h.send(200, {"cookies": h.cookies()})


@route("POST", r"/upload")
def upload(h):
    ct = h.headers.get("Content-Type") or ""
    if media_type(ct) != "multipart/form-data":
        raise ApiError(415, "unsupported_media_type", "upload needs Content-Type multipart/form-data")
    fields, files = parse_multipart(h.body, ct)
    if not files:
        raise ApiError(422, "no_files", "the multipart body has no file parts", extra={"fields": fields})
    h.send(200, {"files": files, "fields": fields, "total_bytes": sum(f["size"] for f in files)})


@route("POST", r"/form")
def form(h):
    if media_type(h.headers.get("Content-Type")) != "application/x-www-form-urlencoded":
        raise ApiError(415, "unsupported_media_type", "form needs Content-Type application/x-www-form-urlencoded")
    h.send(200, {"form": query_dict(parse_qsl(h.body.decode("utf-8", "replace"), keep_blank_values=True))})


# --------------------------------------------------------------------------------------
# CRUD: /items
# --------------------------------------------------------------------------------------

ITEM_FIELDS = {"name", "price", "tags"}
ITEM_READONLY = {"id", "created_at", "updated_at", "version"}


def validate_item(data, partial):
    if not isinstance(data, dict):
        raise ApiError(400, "invalid_body", "body must be a JSON object")
    errors = []
    for k in data:
        if k not in ITEM_FIELDS and k not in ITEM_READONLY:
            errors.append({"field": k, "message": "unknown field"})
    if "name" in data:
        v = data["name"]
        if not isinstance(v, str) or not v.strip():
            errors.append({"field": "name", "message": "must be a non-empty string"})
        elif len(v) > 100:
            errors.append({"field": "name", "message": "must be at most 100 characters"})
    elif not partial:
        errors.append({"field": "name", "message": "is required"})
    if "price" in data:
        v = data["price"]
        if isinstance(v, bool) or not isinstance(v, (int, float)) or not math.isfinite(v) or v < 0:
            errors.append({"field": "price", "message": "must be a number >= 0"})
    elif not partial:
        errors.append({"field": "price", "message": "is required"})
    if "tags" in data:
        v = data["tags"]
        if not isinstance(v, list) or not all(isinstance(t, str) for t in v):
            errors.append({"field": "tags", "message": "must be a list of strings"})
    if errors:
        raise ApiError(422, "validation_failed", f"{len(errors)} field(s) are invalid", extra={"errors": errors})
    return {k: v for k, v in data.items() if k in ITEM_FIELDS}


def item_etag(item):
    return f'"{item["id"]}-{item["version"]}"'


def etag_matches(header, etag):
    if header is None:
        return False
    if header.strip() == "*":
        return True
    tags = [t.strip() for t in header.split(",")]
    return etag in tags or ("W/" + etag) in tags


def find_item(item_id):
    try:
        n = int(item_id)
    except ValueError:
        raise ApiError(400, "bad_id", f"item id must be an integer, got {clean(item_id, 40)}")
    item = STATE["items"].get(n)
    if item is None:
        raise ApiError(404, "not_found", f"item {n} does not exist")
    return item


def check_duplicate(name, except_id=None):
    for other in STATE["items"].values():
        if other["id"] != except_id and other["name"].strip().lower() == name.strip().lower():
            raise ApiError(409, "conflict", f"an item named {clean(name, 100)!r} already exists",
                           extra={"existing_id": other["id"]})


@route("GET POST", r"/items")
def items(h):
    if h.command == "POST":
        data = validate_item(h.json_body(), partial=False)
        with LOCK:
            check_duplicate(data["name"])
            n = STATE["next_item_id"]
            STATE["next_item_id"] += 1
            now = iso_now()
            item = {"id": n, "name": data["name"].strip(), "price": data["price"], "tags": data.get("tags", []),
                    "created_at": now, "updated_at": now, "version": 1}
            STATE["items"][n] = item
            h.send(201, item, headers={"Location": f"/items/{n}", "ETag": item_etag(item)})
        return
    try:
        limit = int(h.query.get("limit", "20"))
        offset = int(h.query.get("offset", "0"))
    except (TypeError, ValueError):
        raise ApiError(400, "bad_query", "limit and offset must be integers")
    if not 1 <= limit <= 100 or offset < 0:
        raise ApiError(400, "bad_query", "limit must be 1..100 and offset >= 0")
    q = h.query.get("q")
    with LOCK:
        rows = sorted(STATE["items"].values(), key=lambda i: i["id"])
    if isinstance(q, str) and q:
        rows = [r for r in rows if q.lower() in r["name"].lower()]
    h.send(200, {"items": rows[offset:offset + limit], "total": len(rows), "limit": limit, "offset": offset})


@route("GET PUT PATCH DELETE", r"/items/([^/]+)")
def item(h, item_id):
    with LOCK:
        it = find_item(item_id)
        etag = item_etag(it)
        if h.command in ("GET", "HEAD"):
            if etag_matches(h.headers.get("If-None-Match"), etag):
                h.send(304, headers={"ETag": etag})
            else:
                h.send(200, it, headers={"ETag": etag})
            return
        if_match = h.headers.get("If-Match")
        if if_match is not None and not etag_matches(if_match, etag):
            raise ApiError(412, "precondition_failed", f"If-Match {clean(if_match, 60)} does not match current ETag {etag}",
                           headers={"ETag": etag})
        if h.command == "DELETE":
            del STATE["items"][it["id"]]
            h.send(204)
            return
        data = validate_item(h.json_body(), partial=h.command == "PATCH")
        if "name" in data:
            check_duplicate(data["name"], except_id=it["id"])
        if h.command == "PUT":
            it["tags"] = []
        for k, v in data.items():
            it[k] = v.strip() if k == "name" else v
        it["version"] += 1
        it["updated_at"] = iso_now()
        h.send(200, it, headers={"ETag": item_etag(it)})


# --------------------------------------------------------------------------------------
# Auth: one protected /auth/<kind>/me per scheme
# --------------------------------------------------------------------------------------


def me(h, kind, user, **extra):
    body = {"authenticated": True, "auth": kind, "user": user}
    body.update(extra)
    h.send(200, body)


@route("GET", r"/auth/basic/me")
def auth_basic(h):
    challenge = f'Basic realm="{REALM}", charset="UTF-8"'
    auth = h.headers.get("Authorization") or ""
    scheme, _, value = auth.partition(" ")
    if scheme.lower() != "basic" or not value.strip():
        raise unauthorized("send Authorization: Basic base64(alice:wonderland)", challenge)
    try:
        user, sep, password = base64.b64decode(value.strip(), validate=True).decode("utf-8").partition(":")
    except Exception:
        raise unauthorized("Basic credentials are not valid base64 of user:password", challenge)
    if not sep or user not in USERS or not same(password, USERS[user]):
        raise unauthorized("wrong username or password (try alice / wonderland)", challenge,
                           error="invalid_credentials")
    me(h, "basic", user)


@route("GET", r"/auth/digest/me")
def auth_digest(h):
    auth = h.headers.get("Authorization") or ""
    scheme, _, rest = auth.partition(" ")
    if scheme.lower() != "digest":
        raise unauthorized("Digest authentication required (MD5, qop=auth); answer the challenge",
                           digest_challenge())
    p = parse_auth_params(rest)
    missing = [k for k in ("username", "realm", "nonce", "uri", "response") if not p.get(k)]
    if missing:
        raise unauthorized(f"Digest header is missing {', '.join(missing)}", digest_challenge())
    algo = (p.get("algorithm") or "MD5").upper()
    if algo != "MD5":
        raise unauthorized(f"algorithm {clean(algo, 20)} is not supported (MD5 only)", digest_challenge())
    if p["realm"] != REALM:
        raise unauthorized(f"realm must be {REALM}", digest_challenge())
    if p["uri"] != h.path:
        raise unauthorized(f"Digest uri {clean(p['uri'], 100)!r} does not match the request target "
                           f"{clean(h.path, 100)!r}", digest_challenge())
    state = digest_nonce_state(p["nonce"])
    if state == "bad":
        raise unauthorized("nonce was not issued by this server", digest_challenge())
    if state == "stale":
        raise unauthorized("nonce expired; retry with the new one", digest_challenge(stale=True))
    user = p["username"]
    if user not in USERS:
        raise unauthorized("wrong username or password (try alice / wonderland)", digest_challenge(),
                           error="invalid_credentials")
    ha1 = md5_hex(f"{user}:{REALM}:{USERS[user]}")
    ha2 = md5_hex(f"{h.command}:{p['uri']}")
    qop = p.get("qop")
    if qop:
        if qop != "auth" or not p.get("nc") or not p.get("cnonce"):
            raise unauthorized("qop=auth needs nc and cnonce", digest_challenge())
        expect = md5_hex(f"{ha1}:{p['nonce']}:{p['nc']}:{p['cnonce']}:auth:{ha2}")
    else:
        expect = md5_hex(f"{ha1}:{p['nonce']}:{ha2}")
    if not same(expect, p["response"].lower()):
        raise unauthorized("wrong username or password (try alice / wonderland)", digest_challenge(),
                           error="invalid_credentials")
    me(h, "digest", user, qop=qop or "none")


@route("GET", r"/auth/bearer/me")
def auth_bearer(h):
    token = h.bearer()
    if token is None:
        raise unauthorized("send Authorization: Bearer test-token-123", f'Bearer realm="{REALM}"')
    if not same(token, BEARER_TOKEN):
        raise unauthorized("unknown bearer token (the static token is test-token-123)",
                           f'Bearer realm="{REALM}", error="invalid_token"', error="invalid_token")
    me(h, "bearer", "alice")


@route("GET", r"/auth/apikey/me")
def auth_apikey(h):
    challenge = f'ApiKey realm="{REALM}", header="X-API-Key", query="api_key"'
    header = h.headers.get("X-API-Key")
    query = h.query.get("api_key")
    if isinstance(query, list):
        query = query[0]
    if header is None and query is None:
        raise unauthorized("send header X-API-Key: key-abc or query ?api_key=key-abc", challenge)
    value, via = (header, "header") if header is not None else (query, "query")
    if not same(value, API_KEY):
        raise unauthorized(f"wrong API key in the {via} (the key is key-abc)", challenge, error="invalid_api_key")
    me(h, "api_key", "alice", via=via)


@route("POST", r"/auth/jwt/login")
def jwt_login(h):
    data = h.form_or_json()
    user, password = data.get("username"), data.get("password")
    if not isinstance(user, str) or not isinstance(password, str) or not user or not password:
        raise ApiError(400, "invalid_body", "send {\"username\": ..., \"password\": ...}")
    if user not in USERS or not same(password, USERS[user]):
        raise unauthorized("wrong username or password (try alice / wonderland)", f'Bearer realm="{REALM}"',
                           error="invalid_credentials")
    h.send(200, issue_jwt_pair(user), headers={"Cache-Control": "no-store"})


@route("POST", r"/auth/jwt/refresh")
def jwt_refresh(h):
    data = h.form_or_json()
    token = data.get("refresh_token")
    challenge = f'Bearer realm="{REALM}", error="invalid_token"'
    if not isinstance(token, str) or not token:
        raise ApiError(400, "invalid_body", "send {\"refresh_token\": ...}")
    try:
        claims = jwt_decode(token)
    except ValueError as e:
        raise unauthorized(f"refresh token rejected: {e}", challenge, error="invalid_token")
    if claims.get("typ") != "refresh":
        raise unauthorized("that is an access token; send the refresh_token", challenge, error="invalid_token")
    jti = claims.get("jti")
    with LOCK:
        if jti in STATE["used_refresh_jti"]:
            raise unauthorized("refresh token already used (they are single-use; log in again)", challenge,
                               error="invalid_token")
        STATE["used_refresh_jti"].add(jti)
    h.send(200, issue_jwt_pair(claims.get("sub")), headers={"Cache-Control": "no-store"})


@route("GET", r"/auth/jwt/me")
def auth_jwt(h):
    token = h.bearer()
    if token is None:
        raise unauthorized("send Authorization: Bearer <access_token from POST /auth/jwt/login>",
                           f'Bearer realm="{REALM}"')
    try:
        claims = jwt_decode(token)
    except ValueError as e:
        raise unauthorized(f"JWT rejected: {e}", f'Bearer realm="{REALM}", error="invalid_token"',
                           error="invalid_token")
    if claims.get("typ") == "refresh":
        raise unauthorized("that is a refresh token; send the access_token",
                           f'Bearer realm="{REALM}", error="invalid_token"', error="invalid_token")
    me(h, "jwt", claims.get("sub"), claims=claims, expires_in=int(claims["exp"] - time.time()))


# ---- OAuth 2.0 authorization server --------------------------------------------------


@route("GET", r"/\.well-known/oauth-authorization-server")
def oauth_metadata(h):
    base = f"http://127.0.0.1:{h.server.server_address[1]}"
    h.send(200, {
        "issuer": base,
        "authorization_endpoint": base + "/oauth/authorize",
        "token_endpoint": base + "/oauth/token",
        "device_authorization_endpoint": base + "/oauth/device_authorization",
        "scopes_supported": list(OAUTH_SCOPES),
        "response_types_supported": ["code", "token"],
        "grant_types_supported": ["client_credentials", "password", "authorization_code", "refresh_token",
                                  "implicit", DEVICE_GRANT],
        "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post", "none"],
        "code_challenge_methods_supported": ["S256"],
    })


def oauth_client(h, form):
    """Authenticate the client (Basic header or body). Returns the client id."""
    challenge = f'Basic realm="{REALM}"'
    auth = h.headers.get("Authorization") or ""
    scheme, _, value = auth.partition(" ")
    if scheme.lower() == "basic" and value.strip():
        if form.get("client_secret"):
            raise OAuthError(400, "invalid_request", "send client credentials in the Basic header or the body, not both")
        try:
            cid, sep, csecret = base64.b64decode(value.strip(), validate=True).decode("utf-8").partition(":")
            cid, csecret = unquote(cid.replace("+", " ")), unquote(csecret.replace("+", " "))
        except Exception:
            raise OAuthError(401, "invalid_client", "Basic client credentials are not valid base64",
                             headers={"WWW-Authenticate": challenge})
    else:
        cid, csecret = form.get("client_id"), form.get("client_secret")
    client = OAUTH_CLIENTS.get(cid or "")
    if client is None:
        raise OAuthError(401, "invalid_client", f"unknown client {clean(cid or '(none)', 60)}; "
                         "use rigel-client / rigel-secret (or public rigel-public)",
                         headers={"WWW-Authenticate": challenge})
    if client["secret"] is not None and not same(csecret or "", client["secret"]):
        raise OAuthError(401, "invalid_client", "wrong client secret for rigel-client (it is rigel-secret)",
                         headers={"WWW-Authenticate": challenge})
    return cid


@route("POST", r"/oauth/token")
def oauth_token(h):
    form = h.form_body()
    grant = form.get("grant_type")
    if not grant:
        raise OAuthError(400, "invalid_request", "grant_type is required")
    cid = oauth_client(h, form)
    if grant not in OAUTH_CLIENTS[cid]["grants"]:
        known = grant in OAUTH_CLIENTS["rigel-client"]["grants"]
        raise OAuthError(400, "unauthorized_client" if known else "unsupported_grant_type",
                         f"grant {clean(grant, 60)} is not allowed for {cid}")
    no_store = {"Cache-Control": "no-store", "Pragma": "no-cache"}

    if grant == "client_credentials":
        scope = normalize_scope(form.get("scope"))
        h.send(200, issue_oauth(cid, scope, cid, grant, with_refresh=False), headers=no_store)
    elif grant == "password":
        user, password = form.get("username"), form.get("password")
        if not user or not password:
            raise OAuthError(400, "invalid_request", "password grant needs username and password")
        if user not in USERS or not same(password, USERS[user]):
            raise OAuthError(400, "invalid_grant", "wrong resource-owner username or password (alice / wonderland)")
        h.send(200, issue_oauth(cid, normalize_scope(form.get("scope")), user, grant), headers=no_store)
    elif grant == "refresh_token":
        token = form.get("refresh_token") or ""
        with LOCK:
            info = STATE["oauth_refresh"].get(token)
        if info is None or info["client_id"] != cid:
            raise OAuthError(400, "invalid_grant", "unknown refresh token (or issued to another client)")
        scope = info["scope"]
        if form.get("scope"):
            asked = normalize_scope(form.get("scope"))
            if not set(asked.split()) <= set(scope.split()):
                raise OAuthError(400, "invalid_scope", f"refresh can only narrow the scope ({scope})")
            scope = asked
        out = issue_oauth(cid, scope, info["sub"], grant, with_refresh=False)
        out["refresh_token"] = token  # not rotated: the same refresh token keeps working
        h.send(200, out, headers=no_store)
    elif grant == "authorization_code":
        code = form.get("code") or ""
        with LOCK:
            info = STATE["oauth_codes"].pop(code, None)
        if info is None:
            raise OAuthError(400, "invalid_grant", "unknown or already used authorization code")
        if time.time() > info["exp"]:
            raise OAuthError(400, "invalid_grant", "authorization code expired")
        if info["client_id"] != cid:
            raise OAuthError(400, "invalid_grant", "code was issued to another client")
        if form.get("redirect_uri") != info["redirect_uri"]:
            raise OAuthError(400, "invalid_grant", "redirect_uri does not match the one sent to /oauth/authorize")
        if info["challenge"]:
            verifier = form.get("code_verifier")
            if not verifier:
                raise OAuthError(400, "invalid_grant", "code_verifier is required (PKCE)")
            if not same(b64url(hashlib.sha256(verifier.encode("ascii", "replace")).digest()), info["challenge"]):
                raise OAuthError(400, "invalid_grant", "code_verifier does not match code_challenge (S256)")
        h.send(200, issue_oauth(cid, info["scope"], info["sub"], grant), headers=no_store)
    elif grant == DEVICE_GRANT:
        dc = form.get("device_code") or ""
        with LOCK:
            info = STATE["device_codes"].get(dc)
            if info is None or info["client_id"] != cid:
                raise OAuthError(400, "invalid_grant", "unknown device_code")
            if time.time() > info["exp"]:
                STATE["device_codes"].pop(dc, None)
                raise OAuthError(400, "expired_token", "device code expired")
            if not info["approved"]:
                raise OAuthError(400, "authorization_pending",
                                 f"open {info['verification_uri_complete']} to approve")
            STATE["device_codes"].pop(dc, None)
        h.send(200, issue_oauth(cid, info["scope"], "alice", "device_code"), headers=no_store)


@route("GET", r"/oauth/authorize")
def oauth_authorize(h):
    """Auto-approves as alice and redirects back. ?deny=1 simulates the user refusing."""
    q = {k: (v[0] if isinstance(v, list) else v) for k, v in h.query.items()}
    cid, redirect_uri = q.get("client_id"), q.get("redirect_uri")
    if cid not in OAUTH_CLIENTS:
        raise ApiError(400, "invalid_client", f"unknown client_id {clean(cid or '(none)', 60)}")
    if not redirect_uri or not is_loopback_redirect(redirect_uri):
        raise ApiError(400, "invalid_redirect_uri",
                       "redirect_uri is required and must be an http(s) loopback URL (127.0.0.1, localhost, [::1])")
    response_type = q.get("response_type")
    frag = response_type == "token"
    sep_char = "#" if frag else ("&" if "?" in redirect_uri else "?")

    def back(params):
        if q.get("state") is not None:
            params["state"] = q["state"]
        h.send(302, {"redirecting_to": redirect_uri}, headers={"Location": redirect_uri + sep_char + urlencode(params)})

    if response_type not in ("code", "token"):
        return back({"error": "unsupported_response_type", "error_description": "use response_type=code (or token)"})
    if q.get("deny"):
        return back({"error": "access_denied", "error_description": "the user denied the request"})
    try:
        scope = normalize_scope(q.get("scope"))
    except OAuthError as e:
        return back({"error": e.error, "error_description": e.message})
    if frag:
        tok = issue_oauth(cid, scope, "alice", "implicit", with_refresh=False)
        return back({"access_token": tok["access_token"], "token_type": "Bearer",
                     "expires_in": str(OAUTH_TOKEN_TTL), "scope": scope})
    challenge, method = q.get("code_challenge"), q.get("code_challenge_method")
    if challenge and (method or "plain") != "S256":
        return back({"error": "invalid_request", "error_description": "code_challenge_method must be S256"})
    if not challenge and OAUTH_CLIENTS[cid]["secret"] is None:
        return back({"error": "invalid_request", "error_description": "public clients must use PKCE (code_challenge)"})
    code = "ac_" + secrets.token_urlsafe(18)
    with LOCK:
        STATE["oauth_codes"][code] = {"client_id": cid, "redirect_uri": redirect_uri, "scope": scope, "sub": "alice",
                                      "challenge": challenge, "exp": time.time() + OAUTH_CODE_TTL}
    back({"code": code})


@route("GET", r"/oauth/callback")
def oauth_callback(h):
    """A redirect target for manual and scripted flows: shows what the authorize step sent back."""
    h.send(200, {"callback": True, "params": h.query})


@route("POST", r"/oauth/device_authorization")
def oauth_device_authorization(h):
    form = h.form_body()
    cid = oauth_client(h, form)
    if DEVICE_GRANT not in OAUTH_CLIENTS[cid]["grants"]:
        raise OAuthError(400, "unauthorized_client", "device flow not allowed for this client")
    scope = normalize_scope(form.get("scope"))
    base = f"http://127.0.0.1:{h.server.server_address[1]}"
    dc, uc = "dc_" + secrets.token_urlsafe(18), secrets.token_hex(3).upper()
    info = {"client_id": cid, "scope": scope, "user_code": uc, "approved": False, "exp": time.time() + 300,
            "verification_uri_complete": f"{base}/oauth/device?user_code={uc}"}
    with LOCK:
        STATE["device_codes"][dc] = info
    h.send(200, {"device_code": dc, "user_code": uc, "verification_uri": f"{base}/oauth/device",
                 "verification_uri_complete": info["verification_uri_complete"], "expires_in": 300, "interval": 1})


@route("GET", r"/oauth/device")
def oauth_device(h):
    """Visiting the verification URL with ?user_code= approves the device as alice."""
    uc = h.query.get("user_code")
    if not isinstance(uc, str) or not uc:
        raise ApiError(400, "missing_user_code", "open the verification_uri_complete link, or add ?user_code=")
    with LOCK:
        for info in STATE["device_codes"].values():
            if info["user_code"] == uc.upper():
                info["approved"] = True
                break
        else:
            raise ApiError(404, "unknown_user_code", f"no pending device login with code {clean(uc, 20)}")
    h.send(200, "<!doctype html><meta charset=utf-8><title>Rigel test API</title>"
                "<p>Device approved as alice. Return to Rigel.</p>", content_type="text/html; charset=utf-8")


def oauth_access(h, need_scope=None):
    token = h.bearer()
    if token is None:
        raise unauthorized("send Authorization: Bearer <access_token from POST /oauth/token>",
                           f'Bearer realm="{REALM}"')
    with LOCK:
        info = STATE["oauth_tokens"].get(token)
    if info is None:
        raise unauthorized("unknown access token (server restarted or /reset?)",
                           f'Bearer realm="{REALM}", error="invalid_token"', error="invalid_token")
    if time.time() > info["exp"]:
        raise unauthorized("access token expired", f'Bearer realm="{REALM}", error="invalid_token"',
                           error="invalid_token")
    if need_scope and need_scope not in info["scope"].split():
        raise ApiError(403, "insufficient_scope", f"this endpoint needs scope {need_scope!r}; token has {info['scope']!r}",
                       headers={"WWW-Authenticate": f'Bearer realm="{REALM}", error="insufficient_scope", scope="{need_scope}"'})
    return info


@route("GET", r"/auth/oauth/me")
def auth_oauth(h):
    info = oauth_access(h)
    me(h, "oauth2", info["sub"], client_id=info["client_id"], scope=info["scope"], grant=info["grant"],
       expires_in=int(info["exp"] - time.time()))


@route("GET", r"/auth/oauth/admin")
def auth_oauth_admin(h):
    info = oauth_access(h, need_scope="write")
    me(h, "oauth2", info["sub"], admin=True, scope=info["scope"], grant=info["grant"])


# ---- Session cookie ------------------------------------------------------------------


@route("POST", r"/auth/session/login")
def session_login(h):
    data = h.form_or_json()
    user, password = data.get("username"), data.get("password")
    if not isinstance(user, str) or not isinstance(password, str) or not user or not password:
        raise ApiError(400, "invalid_body", "send {\"username\": ..., \"password\": ...}")
    if user not in USERS or not same(password, USERS[user]):
        raise unauthorized("wrong username or password (try alice / wonderland)", f'Session realm="{REALM}"',
                           error="invalid_credentials")
    sid = secrets.token_urlsafe(24)
    with LOCK:
        STATE["sessions"][sid] = {"user": user, "created": iso_now()}
    h.send(200, {"logged_in": True, "user": user},
           headers={"Set-Cookie": f"session={sid}; Path=/; HttpOnly; SameSite=Lax; Max-Age=3600"})


@route("GET", r"/auth/session/me")
def session_me(h):
    sid = h.cookies().get("session")
    challenge = f'Session realm="{REALM}", login="/auth/session/login"'
    if not sid:
        raise unauthorized("no session cookie; POST /auth/session/login first", challenge)
    with LOCK:
        s = STATE["sessions"].get(sid)
    if s is None:
        raise unauthorized("session expired or logged out; log in again", challenge, error="invalid_session")
    me(h, "session", s["user"], since=s["created"])


@route("POST", r"/auth/session/logout")
def session_logout(h):
    sid = h.cookies().get("session")
    with LOCK:
        existed = STATE["sessions"].pop(sid, None) is not None if sid else False
    h.send(200, {"logged_out": existed},
           headers={"Set-Cookie": "session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"})


# ---- HMAC request signing ------------------------------------------------------------


@route(None, r"/auth/hmac/me")
def auth_hmac(h):
    challenge = f'HMAC-SHA256 realm="{REALM}", headers="X-Timestamp X-Signature"'
    sig, ts = h.headers.get("X-Signature"), h.headers.get("X-Timestamp")
    signed = f"{h.command}\n{h.url_path}\n".encode("utf-8") + h.body
    hint = {"string_to_sign": signed.decode("utf-8", "replace"),
            "recipe": "hex(hmac_sha256('rigel-hmac-key', METHOD + '\\n' + PATH + '\\n' + BODY))"}
    if not sig or not ts:
        raise unauthorized("send X-Timestamp (unix seconds) and X-Signature", challenge, extra=hint)
    try:
        t = int(ts)
    except ValueError:
        raise unauthorized("X-Timestamp must be unix seconds", challenge, extra=hint)
    skew = abs(time.time() - t)
    if skew > HMAC_MAX_SKEW:
        raise unauthorized(f"X-Timestamp is {int(skew)}s away from server time (max {HMAC_MAX_SKEW}s)", challenge,
                           error="stale_timestamp", extra=hint)
    if not same(sig.strip().lower(), hmac_hex(HMAC_KEY, signed)):
        raise unauthorized("X-Signature does not match", challenge, error="invalid_signature", extra=hint)
    me(h, "hmac", "alice", method=h.command, signed_bytes=len(signed))


# ---- AWS Signature Version 4 ---------------------------------------------------------


@route(None, r"/auth/sigv4/me")
def auth_sigv4(h):
    challenge = f'AWS4-HMAC-SHA256 realm="{REALM}"'
    auth = h.headers.get("Authorization") or ""
    if not auth.startswith("AWS4-HMAC-SHA256 "):
        raise unauthorized("send an AWS SigV4 Authorization header (access key AKIDRIGELTEST)", challenge)
    p = {k.strip(): v.strip() for k, _, v in
         (part.partition("=") for part in auth[len("AWS4-HMAC-SHA256 "):].split(","))}
    cred = p.get("Credential", "").split("/")
    signed_headers = p.get("SignedHeaders", "")
    signature = p.get("Signature", "")
    if len(cred) != 5 or cred[4] != "aws4_request" or not signed_headers or not signature:
        raise unauthorized("malformed SigV4 Authorization header", challenge)
    akid, date, region, service, _ = cred
    secret = SIGV4_KEYS.get(akid)
    if secret is None:
        raise unauthorized(f"unknown access key {clean(akid, 40)} (use AKIDRIGELTEST)", challenge,
                           error="invalid_access_key")
    amz_date = h.headers.get("X-Amz-Date") or ""
    try:
        t = datetime.strptime(amz_date, "%Y%m%dT%H%M%SZ").replace(tzinfo=timezone.utc).timestamp()
    except ValueError:
        raise unauthorized("X-Amz-Date header missing or not YYYYMMDDTHHMMSSZ", challenge)
    if abs(time.time() - t) > SIGV4_MAX_SKEW or amz_date[:8] != date:
        raise unauthorized("request time too far from server time, or date differs from the credential scope",
                           challenge, error="stale_request")
    names = signed_headers.split(";")
    if "host" not in names or "x-amz-date" not in names:
        raise unauthorized("SignedHeaders must include host and x-amz-date", challenge)
    canon_headers = ""
    for n in names:
        vals = h.headers.get_all(n) or []
        canon_headers += n + ":" + ",".join(" ".join(v.split()) for v in vals) + "\n"
    payload_hash = h.headers.get("X-Amz-Content-Sha256") or sha256_hex(h.body)
    if payload_hash != "UNSIGNED-PAYLOAD" and payload_hash != sha256_hex(h.body):
        raise unauthorized("X-Amz-Content-Sha256 does not match the body", challenge)
    canon_uri = "/".join(aws_encode(unquote(seg)) for seg in h.url_path.split("/")) or "/"
    canonical = "\n".join([h.command, canon_uri, sigv4_canonical_query(h.raw_query), canon_headers,
                           signed_headers, payload_hash])
    scope = f"{date}/{region}/{service}/aws4_request"
    sts = f"AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{sha256_hex(canonical.encode('utf-8'))}"
    expect = hmac_hex(sigv4_signing_key(secret, date, region, service), sts.encode("utf-8"))
    if not same(signature.lower(), expect):
        raise unauthorized("signature does not match (secret key is rigel-sigv4-secret)", challenge,
                           error="invalid_signature", extra={"canonical_request": canonical})
    me(h, "aws_sigv4", akid, region=region, service=service)


# --------------------------------------------------------------------------------------
# Startup
# --------------------------------------------------------------------------------------

ENDPOINTS = [
    "GET  /                       this list",
    "GET  /health                 liveness",
    "GET  /openapi.yaml           OpenAPI 3 description (import it into Rigel)",
    "POST /reset                  clear all state, re-seed items",
    "ANY  /echo[/...]             echo method, query, headers, cookies, body, json/form/multipart",
    "GET  /status/{code}          respond with that status (?location=/x for 3xx)",
    "GET  /delay/{ms}             respond after ms (max 10000)",
    "GET  /headers                request headers",
    "GET  /redirect/{n}           n redirects then 200 (?status=301|302|303|307|308)",
    "GET  /cookies/set?k=v        set cookies;  GET /cookies  read;  GET /cookies/delete?k",
    "POST /upload                 multipart: file names, sizes, sha256",
    "POST /form                   urlencoded form",
    "GET|POST /items              list (?q, limit, offset) / create",
    "GET|PUT|PATCH|DELETE /items/{id}   ETag, If-None-Match 304, If-Match 412, 404, 409, 422",
    "GET  /auth/basic/me          Basic alice / wonderland",
    "GET  /auth/digest/me         Digest (MD5, qop=auth) alice / wonderland",
    "GET  /auth/bearer/me         Bearer test-token-123",
    "GET  /auth/apikey/me         X-API-Key: key-abc  or  ?api_key=key-abc",
    "POST /auth/jwt/login         {username,password} -> access_token (5 min), refresh_token",
    "POST /auth/jwt/refresh       {refresh_token} -> new pair (refresh tokens are single-use)",
    "GET  /auth/jwt/me            Bearer <HS256 JWT signed with rigel-test-secret, exp required>",
    "POST /oauth/token            client_credentials | password | authorization_code | refresh_token | device_code",
    "GET  /oauth/authorize        auto-approves as alice; PKCE S256; ?deny=1 refuses",
    "POST /oauth/device_authorization   device flow; GET /oauth/device?user_code= approves",
    "GET  /oauth/callback         shows the code/state a redirect delivered",
    "GET  /auth/oauth/me          Bearer <OAuth access token>",
    "GET  /auth/oauth/admin       same, needs scope write (403 otherwise)",
    "POST /auth/session/login     sets the session cookie;  GET /auth/session/me;  POST /auth/session/logout",
    "ANY  /auth/hmac/me           X-Timestamp + X-Signature = hex(hmac_sha256(key, METHOD\\nPATH\\nBODY))",
    "ANY  /auth/sigv4/me          AWS SigV4 (any region/service)",
]

CREDENTIALS = [
    "Basic / Digest / password grant / JWT / session   alice / wonderland",
    "Bearer                                            test-token-123",
    "API key                                           X-API-Key: key-abc  (or ?api_key=key-abc)",
    "JWT HS256 secret                                  rigel-test-secret",
    "OAuth2 confidential client                        rigel-client / rigel-secret   scopes: read write",
    "OAuth2 public client (PKCE)                       rigel-public (no secret)",
    "HMAC key                                          rigel-hmac-key",
    "AWS SigV4                                         AKIDRIGELTEST / rigel-sigv4-secret",
]


def main():
    ap = argparse.ArgumentParser(description="Rigel test API (local only)")
    ap.add_argument("--port", type=int, default=18080, help="port on 127.0.0.1 (default 18080, 0 = any free port)")
    args = ap.parse_args()
    reset_state()
    try:
        server = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    except OSError as e:
        print(f"cannot listen on 127.0.0.1:{args.port}: {e}", file=sys.stderr)
        return 1
    server.daemon_threads = True
    port = server.server_address[1]
    print(f"Rigel test API listening on http://127.0.0.1:{port}  (Ctrl-C to stop)\n")
    print("Endpoints:")
    for e in ENDPOINTS:
        print("  " + e)
    print("\nTest credentials (throwaway, this server only):")
    for c in CREDENTIALS:
        print("  " + c)
    print("", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        print("\nstopped")
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
