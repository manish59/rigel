#!/usr/bin/env python3
"""databricks-sim: a local stand-in for the Databricks REST APIs that Rigel tests call.

The answers use Databricks' JSON shapes; the data lives in DuckDB. It is a test double for
running Rigel's Databricks tests offline (laptop, CI): it checks Rigel and the tests, not
Databricks. Run the same tests against a real workspace before relying on them.

    POST /api/2.0/sql/statements                     run SQL (INLINE + JSON_ARRAY)
    GET  /api/2.0/sql/statements/{id}                poll a statement
    POST /api/2.0/sql/statements/{id}/cancel         cancel it
    GET  /api/2.1/jobs/get?job_id=N                  a job's settings
    GET  /api/2.1/unity-catalog/tables/{full_name}   a table's metadata
    GET  /sim/health                                 200 when ready
    POST /sim/reset   {"seed": "good" | "broken"}   reload the data (no auth: local only)

Tokens map to principals with read/write grants (sim.json), so "a principal without the grant
is denied" can be tested. Throwaway values; never a real token.

    python3 server.py [--port 8080] [--config sim.json] [--seed good]
"""

import argparse
import datetime as dt
import decimal
import fnmatch
import json
import re
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, unquote, urlparse

import duckdb

HERE = Path(__file__).resolve().parent
MAX_DELAY_S = 120

# ---------------------------------------------------------------- SQL translation


def _outside_quotes(sql):
    """Yield (is_code, text) segments: string literals and quoted identifiers are not code."""
    i, start, n = 0, 0, len(sql)
    while i < n:
        ch = sql[i]
        if ch in ("'", '"', "`"):
            if start < i:
                yield True, sql[start:i]
            j = i + 1
            while j < n:
                if sql[j] == ch:
                    if j + 1 < n and sql[j + 1] == ch:  # doubled quote escapes itself
                        j += 2
                        continue
                    break
                j += 1
            yield False, sql[i : j + 1]
            i = start = j + 1
        else:
            i += 1
    if start < n:
        yield True, sql[start:]


_INFO = re.compile(r"\b([A-Za-z_]\w*)\.information_schema\.(\w+)\b", re.I)
_CATALOG_COL = {"schemata": "catalog_name"}
_PARAM = re.compile(r"(?<![:\w]):([A-Za-z_]\w*)")
_NOARG_FN = re.compile(r"\b(current_timestamp|current_date)\s*\(\s*\)", re.I)


def translate(sql):
    """Databricks SQL -> DuckDB SQL, for the constructs validation tests use."""
    out = []
    for code, text in _outside_quotes(sql):
        if code:
            text = _INFO.sub(
                lambda m: "(SELECT * FROM information_schema.{v} WHERE {c} = '{cat}') AS {v}".format(
                    v=m.group(2),
                    c=_CATALOG_COL.get(m.group(2).lower(), "table_catalog"),
                    cat=m.group(1),
                ),
                text,
            )
            text = _NOARG_FN.sub(lambda m: m.group(1), text)
            text = _PARAM.sub(lambda m: "$" + m.group(1), text)  # :name -> $name
            text = text.replace("`", '"')
        out.append(text)
    return "".join(out)


_TABLE = re.compile(r"\b([A-Za-z_]\w*)\.([A-Za-z_]\w*)\.([A-Za-z_]\w*)\b")
_WRITE = re.compile(r"^\s*(insert|update|delete|merge|create|drop|alter|truncate|replace|copy)\b", re.I)
_DELAY = re.compile(r"/\*\s*sim:delay_s\s*=\s*(\d+(?:\.\d+)?)\s*\*/")


def tables_in(sql):
    """Three-part names (catalog.schema.table) the statement mentions, outside strings."""
    found = set()
    for code, text in _outside_quotes(sql):
        if code:
            for m in _TABLE.finditer(text):
                found.add(".".join(p.lower() for p in m.groups()))
    return found


# ---------------------------------------------------------------- results in Databricks' shape

_TYPES = {
    "BIGINT": "LONG", "INTEGER": "INT", "SMALLINT": "SHORT", "TINYINT": "BYTE",
    "HUGEINT": "DECIMAL", "UBIGINT": "DECIMAL", "VARCHAR": "STRING", "DOUBLE": "DOUBLE",
    "FLOAT": "FLOAT", "BOOLEAN": "BOOLEAN", "DATE": "DATE", "TIMESTAMP": "TIMESTAMP",
    "TIMESTAMP WITH TIME ZONE": "TIMESTAMP", "BLOB": "BINARY", "INTERVAL": "INTERVAL",
}


def type_name(duck_type):
    t = str(duck_type).upper()
    if t.startswith("DECIMAL"):
        return "DECIMAL", t
    name = _TYPES.get(t, "STRING")
    return name, {"LONG": "BIGINT", "INT": "INT", "STRING": "STRING"}.get(name, name)


def cell(v):
    """Databricks JSON_ARRAY sends every value as a string (null stays null)."""
    if v is None:
        return None
    if isinstance(v, bool):
        return "true" if v else "false"
    if isinstance(v, dt.datetime):
        if v.tzinfo is not None:
            v = v.astimezone(dt.timezone.utc).replace(tzinfo=None)
        return v.isoformat(timespec="milliseconds") + "Z"
    if isinstance(v, (dt.date, dt.time)):
        return v.isoformat()
    if isinstance(v, decimal.Decimal):
        return format(v, "f")
    if isinstance(v, (bytes, bytearray)):
        return v.hex()
    return str(v)


def succeeded(sid, cols, types, rows):
    columns = []
    for i, (c, t) in enumerate(zip(cols, types)):
        name, text = type_name(t)
        columns.append({"name": c, "type_text": text, "type_name": name, "position": i})
    n = len(rows)
    return {
        "statement_id": sid,
        "status": {"state": "SUCCEEDED"},
        "manifest": {
            "format": "JSON_ARRAY",
            "schema": {"column_count": len(columns), "columns": columns},
            "total_chunk_count": 1,
            "chunks": [{"chunk_index": 0, "row_offset": 0, "row_count": n}],
            "total_row_count": n,
            "truncated": False,
        },
        "result": {
            "chunk_index": 0,
            "row_offset": 0,
            "row_count": n,
            "data_array": [[cell(v) for v in r] for r in rows],
        },
    }


def failed(sid, code, message, state="FAILED"):
    return {"statement_id": sid, "status": {"state": state, "error": {"error_code": code, "message": message}}}


# ---------------------------------------------------------------- the simulated workspace


class Workspace:
    def __init__(self, config, seed):
        self.config = config
        self.lock = threading.Lock()
        self.statements = {}  # id -> (ready_at, final answer, cancelled flag)
        self.reset(seed)

    def reset(self, seed):
        seed_dir = HERE / "seed"
        sql = (seed_dir / f"{seed}.sql").read_text()
        jobs_file = seed_dir / f"{seed}.jobs.json"
        with self.lock:
            self.db = duckdb.connect()
            for cat in self.config.get("catalogs", ["gxp"]):
                self.db.execute(f"ATTACH ':memory:' AS {cat}")
            self.db.execute(sql)
            self.jobs = json.loads(jobs_file.read_text()) if jobs_file.exists() else {}
            self.statements.clear()
            self.seed = seed

    def principal(self, headers):
        auth = headers.get("Authorization", "")
        if not auth.lower().startswith("bearer "):
            return None
        return self.config["principals"].get(auth[7:].strip())

    @staticmethod
    def allowed(principal, table, write):
        grants = principal.get("write" if write else "read", [])
        if not write:
            grants = grants + principal.get("write", [])
        return any(fnmatch.fnmatch(table, g.lower()) for g in grants)

    def run(self, principal, body):
        sid = "01" + uuid.uuid4().hex[:30]
        statement = body.get("statement")
        warehouse = body.get("warehouse_id")
        if not statement or not warehouse:
            return 400, {"error_code": "INVALID_PARAMETER_VALUE", "message": "statement and warehouse_id are required"}
        if warehouse not in self.config.get("warehouses", []):
            return 404, {"error_code": "RESOURCE_DOES_NOT_EXIST", "message": f"Warehouse {warehouse} does not exist."}
        fmt = body.get("format", "JSON_ARRAY")
        if fmt != "JSON_ARRAY" or body.get("disposition", "INLINE") != "INLINE":
            return 400, {"error_code": "INVALID_PARAMETER_VALUE", "message": "databricks-sim answers INLINE + JSON_ARRAY only"}
        wait = parse_wait(body.get("wait_timeout", "10s"))
        if wait is None:
            return 400, {"error_code": "INVALID_PARAMETER_VALUE", "message": "wait_timeout must be 0s or 5s to 50s"}

        write = bool(_WRITE.match(statement))
        for t in sorted(tables_in(statement)):
            if t.split(".")[1] == "information_schema":
                continue
            if not self.allowed(principal, t, write):
                what = "MODIFY" if write else "SELECT"
                return 200, failed(
                    sid,
                    "PERMISSION_DENIED",
                    f"[INSUFFICIENT_PERMISSIONS] Insufficient privileges: User does not have {what} on Table '{t}'.",
                )

        params = {}
        for p in body.get("parameters", []):
            params[p["name"]] = p.get("value")
        delay = 0.0
        m = _DELAY.search(statement)
        if m:
            delay = min(float(m.group(1)), MAX_DELAY_S)
        try:
            with self.lock:
                cur = self.db.execute(translate(statement), params or None)
                if cur.description is None:
                    answer = succeeded(sid, [], [], [])
                else:
                    cols = [d[0] for d in cur.description]
                    types = [d[1] for d in cur.description]
                    answer = succeeded(sid, cols, types, cur.fetchall())
        except duckdb.Error as e:
            answer = failed(sid, "BAD_REQUEST", f"[{type(e).__name__}] {str(e).splitlines()[0]}")

        if wait == 0:  # asynchronous: the caller polls GET /statements/{id}
            self.statements[sid] = (time.time() + delay, answer)
            return 200, {"statement_id": sid, "status": {"state": "PENDING"}}
        if delay <= wait:
            time.sleep(delay)
            self.statements[sid] = (0, answer)
            return 200, answer
        time.sleep(wait)
        if body.get("on_wait_timeout", "CONTINUE") == "CANCEL":
            gone = failed(sid, "CANCELED", "The statement was canceled after wait_timeout.", state="CANCELED")
            self.statements[sid] = (0, gone)
            return 200, {"statement_id": sid, "status": {"state": "CANCELED"}}
        self.statements[sid] = (time.time() + delay - wait, answer)
        return 200, {"statement_id": sid, "status": {"state": "RUNNING"}}

    def poll(self, sid):
        entry = self.statements.get(sid)
        if entry is None:
            return 404, {"error_code": "RESOURCE_DOES_NOT_EXIST", "message": f"Statement {sid} not found."}
        ready_at, answer = entry
        if time.time() < ready_at:
            return 200, {"statement_id": sid, "status": {"state": "RUNNING"}}
        return 200, answer

    def cancel(self, sid):
        if sid not in self.statements:
            return 404, {"error_code": "RESOURCE_DOES_NOT_EXIST", "message": f"Statement {sid} not found."}
        ready_at, answer = self.statements[sid]
        if time.time() < ready_at:
            self.statements[sid] = (0, failed(sid, "CANCELED", "Canceled by the caller.", state="CANCELED"))
        return 200, {}

    def job(self, job_id):
        j = self.jobs.get(str(job_id))
        if j is None:
            return 400, {"error_code": "INVALID_PARAMETER_VALUE", "message": f"Job {job_id} does not exist."}
        return 200, j

    def table(self, principal, full_name):
        parts = full_name.lower().split(".")
        if len(parts) != 3:
            return 400, {"error_code": "INVALID_PARAMETER_VALUE", "message": "full_name is catalog.schema.table"}
        if not self.allowed(principal, full_name.lower(), False):
            return 403, {"error_code": "PERMISSION_DENIED", "message": f"User does not have USE/SELECT on Table '{full_name}'."}
        cat, sch, tbl = parts
        with self.lock:
            rows = self.db.execute(
                "SELECT column_name, data_type, ordinal_position, is_nullable FROM information_schema.columns "
                "WHERE table_catalog = ? AND table_schema = ? AND table_name = ? ORDER BY ordinal_position",
                [cat, sch, tbl],
            ).fetchall()
        if not rows:
            return 404, {"error_code": "TABLE_DOES_NOT_EXIST", "message": f"Table '{full_name}' does not exist."}
        columns = []
        for name, dtype, pos, nullable in rows:
            tname, ttext = type_name(dtype)
            columns.append({"name": name, "type_text": ttext.lower(), "type_name": tname, "position": pos - 1, "nullable": nullable == "YES"})
        return 200, {
            "name": tbl, "catalog_name": cat, "schema_name": sch, "full_name": f"{cat}.{sch}.{tbl}",
            "table_type": "MANAGED", "data_source_format": "DELTA", "columns": columns,
            "owner": "data-platform-admins",
        }


def parse_wait(v):
    m = re.fullmatch(r"\s*(\d+)\s*s\s*", str(v))
    if not m:
        return None
    s = int(m.group(1))
    return s if s == 0 or 5 <= s <= 50 else None


# ---------------------------------------------------------------- HTTP


def make_handler(ws):
    class Handler(BaseHTTPRequestHandler):
        server_version = "databricks-sim/1"

        def log_message(self, fmt, *args):
            print(f"{self.command} {self.path} -> {args[1] if len(args) > 1 else ''}", flush=True)

        def send(self, code, obj):
            data = json.dumps(obj).encode()
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def body(self):
            n = int(self.headers.get("Content-Length") or 0)
            if not n:
                return {}
            try:
                return json.loads(self.rfile.read(n))
            except ValueError:
                return None

        def who(self):
            p = ws.principal(self.headers)
            if p is None:
                # Databricks answers a missing or wrong token with 401 or 403 depending on the
                # endpoint; tests should accept "not 200".
                self.send(401, {"error_code": "UNAUTHENTICATED", "message": "Credential was not sent or was invalid."})
            return p

        def do_GET(self):
            u = urlparse(self.path)
            if u.path == "/sim/health":
                return self.send(200, {"ok": True, "seed": ws.seed})
            p = self.who()
            if p is None:
                return
            m = re.fullmatch(r"/api/2\.0/sql/statements/([\w-]+)", u.path)
            if m:
                return self.send(*ws.poll(m.group(1)))
            if u.path == "/api/2.1/jobs/get":
                return self.send(*ws.job(parse_qs(u.query).get("job_id", [""])[0]))
            m = re.fullmatch(r"/api/2\.1/unity-catalog/tables/([^/]+)", u.path)
            if m:
                return self.send(*ws.table(p, unquote(m.group(1))))
            self.send(404, {"error_code": "ENDPOINT_NOT_FOUND", "message": f"No API found for 'GET {u.path}'"})

        def do_POST(self):
            u = urlparse(self.path)
            body = self.body()
            if body is None:
                return self.send(400, {"error_code": "MALFORMED_REQUEST", "message": "body is not JSON"})
            if u.path == "/sim/reset":
                seed = body.get("seed", "good")
                if not re.fullmatch(r"[a-z0-9_-]+", seed) or not (HERE / "seed" / f"{seed}.sql").exists():
                    return self.send(400, {"error_code": "INVALID_PARAMETER_VALUE", "message": f"no seed {seed!r}"})
                ws.reset(seed)
                return self.send(200, {"ok": True, "seed": seed})
            p = self.who()
            if p is None:
                return
            if u.path == "/api/2.0/sql/statements":
                return self.send(*ws.run(p, body))
            m = re.fullmatch(r"/api/2\.0/sql/statements/([\w-]+)/cancel", u.path)
            if m:
                return self.send(*ws.cancel(m.group(1)))
            self.send(404, {"error_code": "ENDPOINT_NOT_FOUND", "message": f"No API found for 'POST {u.path}'"})

    return Handler


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=8080)
    ap.add_argument("--config", default=str(HERE / "sim.json"))
    ap.add_argument("--seed", default="good")
    a = ap.parse_args()
    ws = Workspace(json.loads(Path(a.config).read_text()), a.seed)
    srv = ThreadingHTTPServer((a.host, a.port), make_handler(ws))
    print(f"databricks-sim on http://{a.host}:{srv.server_port} (seed {a.seed})", flush=True)
    srv.serve_forever()


if __name__ == "__main__":
    main()
