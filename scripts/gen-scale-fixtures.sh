#!/usr/bin/env bash
# Scale fixtures for scripts/bench-scale.sh (never committed: they go under a
# scratch directory, by default target/scale-fixtures).
#
#   scripts/gen-scale-fixtures.sh                 # everything
#   OUT=/tmp/scale ONLY="coll10k responses" scripts/gen-scale-fixtures.sh
#
# Creates, under $OUT:
#   coll10k/, coll50k/   one collection with 10,000 / 50,000 requests in folders
#                        5 levels deep (long names; JSON/raw/form/GraphQL bodies,
#                        headers, test scripts, bearer/basic/API-key auth), plus
#                        environments/big.toml with 5,000 variables
#   monorepo/            1,000 collections of 50 requests each under
#                        services/<team>/<svc>/api (as a cloned monorepo looks),
#                        with source and node_modules noise next to them
#   env5k.toml           a standalone environment with 5,000 variables
#   responses/           1 MB, 50 MB, 200 MB pretty, deeply nested JSON and one
#                        50 MB single-line JSON (resp-1mb.json, resp-50mb.json,
#                        resp-200mb.json, resp-50mb-oneline.json)
#   data100k.csv         a runner data file with 100,000 rows
#
# Generation is deterministic (fixed seed) and idempotent: a part whose marker
# file exists is skipped (FORCE=1 regenerates). Requests point at {{base}}, so a
# run can target any local server (scripts/bench-scale.sh uses bench_server).
# Env: OUT, ONLY (space-separated: coll10k coll50k monorepo env responses data),
#      BASE (default http://127.0.0.1:9), FORCE.
set -euo pipefail
cd "$(dirname "$0")/.."

OUT=${OUT:-target/scale-fixtures}
ONLY=${ONLY:-"coll10k coll50k monorepo env responses data"}
BASE=${BASE:-http://127.0.0.1:9}
mkdir -p "$OUT"

exec python3 -I - "$OUT" "$ONLY" "$BASE" "${FORCE:-}" <<'PY'
import os, random, sys, json

out, only, base, force = sys.argv[1], sys.argv[2].split(), sys.argv[3], sys.argv[4] == "1"
rng = random.Random(0x5EED)

WORDS = ("customer account invoice payment shipment warehouse inventory catalogue "
         "subscription notification webhook session identity permission audit report "
         "analytics checkout refund coupon loyalty partner tenant region cluster").split()

def long_name(i, n=6):
    r = random.Random(i)
    return " ".join(r.choice(WORDS) for _ in range(n)).capitalize() + f" #{i}"

def slug(s):
    return "".join(c if c.isalnum() else "-" for c in s.lower()).strip("-")[:60]

def tq(s):
    # TOML basic string.
    return json.dumps(s)

def request_toml(i, base_var="base"):
    r = random.Random(i * 7919)
    kind = i % 6
    method = ["GET", "POST", "PUT", "PATCH", "DELETE", "GET"][kind]
    lines = [f"name = {tq(long_name(i))}", f"seq = {i % 1000}",
             f'method = "{method}"',
             f'url = "{{{{{base_var}}}}}/api/v2/{WORDS[i % len(WORDS)]}/{i}?page={{{{page}}}}&q={slug(long_name(i, 2))}"']
    for h in range(r.randint(1, 6)):
        lines += ["", "[[headers]]", f'key = "X-Bench-{h}"', f'value = "{{{{token}}}}-{i}-{h}"']
    if method in ("POST", "PUT", "PATCH"):
        b = i % 4
        if b == 0:
            obj = {"id": i, "name": long_name(i), "tags": [WORDS[(i + k) % len(WORDS)] for k in range(8)],
                   "nested": {"a": {"b": {"c": [1, 2, 3], "d": "x" * r.randint(10, 400)}}}}
            lines += ["", "[body]", 'type = "json"', "text = '''", json.dumps(obj, indent=2), "'''"]
        elif b == 1:
            lines += ["", "[body]", 'type = "raw"', 'content_type = "text/plain"', "text = '''",
                      ("lorem ipsum " * r.randint(5, 200)).strip(), "'''"]
        elif b == 2:
            lines += ["", "[body]", 'type = "form_urlencoded"']
            for f in range(5):
                lines += ["", "[[body.fields]]", f'key = "field{f}"', f'value = "{{{{v{f}}}}}"']
        else:
            lines += ["", "[body]", 'type = "graphql"',
                      "query = '''\nquery Q($id: ID!) { node(id: $id) { id ... on User { name email } } }\n'''",
                      'variables = \'{"id": "%d"}\'' % i]
    a = i % 5
    if a == 1:
        lines += ["", "[auth]", 'type = "bearer"', 'token = "{{token}}"']
    elif a == 2:
        lines += ["", "[auth]", 'type = "basic"', 'username = "user"', 'password = "{{password}}"']
    elif a == 3:
        lines += ["", "[auth]", 'type = "api_key"', 'key = "X-Api-Key"', 'value = "{{api_key}}"', 'location = "header"']
    if i % 3 == 0:
        lines += ["", "[scripts.tests]", "code = '''",
                  'pm.test("status is 200", () => pm.response.to.have.status(200));',
                  'pm.test("body has ok", () => pm.expect(pm.response.json().ok).to.equal(true));',
                  "'''"]
    if i % 7 == 0:
        lines += ["", "[scripts.pre_request]", "code = '''",
                  f'pm.variables.set("page", String({i} % 10));', "'''"]
    return "\n".join(lines) + "\n"

def marker(path):
    return os.path.join(path, ".gen-done")

def done(path):
    return not force and os.path.exists(marker(path))

def finish(path):
    open(marker(path), "w").close()

def env_toml(name, n):
    parts = [f"name = {tq(name)}", ""]
    for k in range(n):
        parts += ["[[variables]]", f'key = "var_{k:05d}"', f'value = "value-{k}-{"z" * (k % 40)}"', ""]
    parts += ["[[variables]]", 'key = "base"', f"value = {tq(base)}", ""]
    for k in ("token", "password", "api_key"):
        parts += ["[[variables]]", f'key = "{k}"', 'value = "bench-secret-value"', ""]
    return "\n".join(parts)

def collection(path, name, total, fan=(4, 4, 4, 4), base_var="base", start=0):
    """`total` requests spread over folders `len(fan)+1` levels deep."""
    os.makedirs(path, exist_ok=True)
    with open(os.path.join(path, "rigel.toml"), "w") as f:
        f.write(f"name = {tq(name)}\nformat = 1\n\n[[variables]]\nkey = \"{base_var}\"\nvalue = {tq(base)}\n"
                "\n[[variables]]\nkey = \"page\"\nvalue = \"1\"\n")
    leaves = []
    def mk(dirpath, level, prefix):
        if level == len(fan):
            leaves.append(dirpath)
            return
        for k in range(fan[level]):
            label = f"{k + 1:02d} {long_name(hash((prefix, level, k)) & 0xffff, 4)} level {level + 1}"
            d = os.path.join(dirpath, f"{k + 1:02d}-{slug(label)}")
            os.makedirs(d, exist_ok=True)
            with open(os.path.join(d, "folder.toml"), "w") as f:
                f.write(f"name = {tq(label)}\nseq = {k + 1}\n")
            mk(d, level + 1, f"{prefix}/{k}")
    mk(path, 0, "")
    per = -(-total // len(leaves))
    i = 0
    for leaf in leaves:
        for _ in range(per):
            if i >= total:
                break
            gid = start + i
            fn = f"{i % per + 1:04d}-{slug(long_name(gid, 4))}.req.toml"
            with open(os.path.join(leaf, fn), "w") as f:
                f.write(request_toml(gid, base_var))
            i += 1
    return i

def big(nm, total):
    path = os.path.join(out, nm)
    if done(path):
        print(f"{nm}: exists"); return
    n = collection(path, f"Scale {total}", total)
    os.makedirs(os.path.join(path, "environments"), exist_ok=True)
    with open(os.path.join(path, "environments", "big.toml"), "w") as f:
        f.write(env_toml("big", 5000))
    finish(path)
    print(f"{nm}: {n} requests")

def monorepo():
    path = os.path.join(out, "monorepo")
    if done(path):
        print("monorepo: exists"); return
    teams = 20
    for c in range(1000):
        team = f"team-{c % teams:02d}"
        svc = f"svc-{c:04d}-{slug(long_name(c, 2))}"
        root = os.path.join(path, "services", team, svc)
        collection(os.path.join(root, "api"), f"{svc} API", 50, fan=(5,), start=c * 50)
        os.makedirs(os.path.join(root, "src"), exist_ok=True)
        with open(os.path.join(root, "src", "main.rs"), "w") as f:
            f.write("fn main() {}\n")
        if c % 10 == 0:
            nm = os.path.join(root, "node_modules", "left-pad")
            os.makedirs(nm, exist_ok=True)
            with open(os.path.join(nm, "index.js"), "w") as f:
                f.write("module.exports = 1;\n")
    finish(path)
    print("monorepo: 1000 collections x 50 requests")

def env5k():
    p = os.path.join(out, "env5k.toml")
    if os.path.exists(p) and not force:
        print("env5k.toml: exists"); return
    with open(p, "w") as f:
        f.write(env_toml("env5k", 5000))
    print("env5k.toml: 5000 variables")

def record(i, depth=6):
    r = random.Random(i)
    node = {"id": i, "name": long_name(i, 3), "ok": True, "score": r.random(),
            "tags": [WORDS[(i + k) % len(WORDS)] for k in range(4)]}
    cur = node
    for d in range(depth):
        nxt = {"level": d, "value": r.randint(0, 1 << 30), "label": WORDS[(i + d) % len(WORDS)]}
        cur["child"] = nxt
        cur = nxt
    return node

def write_json(p, target, pretty):
    if os.path.exists(p) and os.path.getsize(p) >= target and not force:
        print(f"{os.path.basename(p)}: exists"); return
    with open(p, "w") as f:
        f.write("[" + ("\n" if pretty else ""))
        size, i = 2, 0
        while size < target:
            s = json.dumps(record(i), indent=2 if pretty else None)
            if i:
                s = ("," + ("\n" if pretty else "")) + s
            f.write(s)
            size += len(s)
            i += 1
        f.write(("\n" if pretty else "") + "]\n")
    print(f"{os.path.basename(p)}: {os.path.getsize(p) / 1048576:.1f} MiB, {i} records")

def responses():
    d = os.path.join(out, "responses")
    os.makedirs(d, exist_ok=True)
    MB = 1 << 20
    write_json(os.path.join(d, "resp-1mb.json"), 1 * MB, True)
    write_json(os.path.join(d, "resp-50mb.json"), 50 * MB, True)
    write_json(os.path.join(d, "resp-200mb.json"), 200 * MB, True)
    write_json(os.path.join(d, "resp-50mb-oneline.json"), 50 * MB, False)

def data():
    p = os.path.join(out, "data100k.csv")
    if os.path.exists(p) and not force:
        print("data100k.csv: exists"); return
    with open(p, "w") as f:
        f.write("id,user,email,amount,region\n")
        for i in range(100_000):
            f.write(f"{i},user{i},user{i}@example.test,{(i * 37) % 10000 / 100:.2f},{WORDS[i % len(WORDS)]}\n")
    print("data100k.csv: 100000 rows")

for part in only:
    {"coll10k": lambda: big("coll10k", 10_000), "coll50k": lambda: big("coll50k", 50_000),
     "monorepo": monorepo, "env": env5k, "responses": responses, "data": data}[part]()
PY
