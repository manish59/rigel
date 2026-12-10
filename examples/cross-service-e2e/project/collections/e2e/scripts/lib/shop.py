# Shared helpers for the ShopKit scripts: `from lib import shop`.
# The Python sandbox has no standard library, so base64 is written out here.
_B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
CATEGORIES = ["electronics", "books", "home", "toys", "sports", "grocery"]


def b64(text):
    data = [ord(c) for c in text]
    out = []
    for i in range(0, len(data), 3):
        chunk = data[i:i + 3]
        n = len(chunk)
        v = (chunk[0] << 16) | ((chunk[1] if n > 1 else 0) << 8) | (chunk[2] if n > 2 else 0)
        out.append(_B64[(v >> 18) & 63])
        out.append(_B64[(v >> 12) & 63])
        out.append(_B64[(v >> 6) & 63] if n > 1 else "=")
        out.append(_B64[v & 63] if n > 2 else "=")
    return "".join(out)


def var(name):
    return pm.variables.get(name)


def base():
    return var("base_url")


def admin_auth():
    return "Basic " + b64(var("admin_user") + ":" + var("admin_password"))


def bearer(token):
    return "Bearer " + token


def call(method, path, body=None, auth=None, headers=None):
    """One HTTP call through the gateway (counts toward the script's 20 sends)."""
    h = {"Accept": "application/json"}
    if auth:
        h["Authorization"] = auth
    if headers:
        h.update(headers)
    req = {"method": method, "url": base() + path, "headers": h}
    if body is not None:
        req["json"] = body
    return pm.send_request(req)


def need(resp, code, what):
    assert resp.code == code, what + ": expected " + str(code) + ", got " + str(resp.code) + " " + resp.text()
    return resp


def create_product(sku, name, category, price, stock, description="A Rigel test product"):
    r = call("POST", "/catalog/products", {
        "sku": sku, "name": name, "description": description,
        "category": category, "price_cents": price, "stock": stock}, auth=admin_auth())
    need(r, 201, "create product " + sku)
    return r.json()


def delete_product(sku):
    return call("DELETE", "/catalog/products/" + sku, auth=admin_auth())


def mail_code(email):
    """Wait for the verification mail of `email` and return (code, link)."""
    m = pm.mail.wait_for({"to": email, "subject": "^Verify your ShopKit account"}, timeout=20000)
    code = m.otp(6)
    assert code, "no 6-digit code in the verification mail"
    link = m.link("/auth/verify-link")
    return code, link


def signup(email, name, password):
    r = call("POST", "/auth/signup", {"email": email, "password": password, "name": name})
    need(r, 201, "signup " + email)
    return r.json()


def login(email, password):
    r = call("POST", "/auth/login", {"email": email, "password": password})
    need(r, 200, "login " + email)
    return r.json()["access_token"]


def make_customer(label, name=None):
    """Sign up a run-unique customer, verify through the captured mail, log in."""
    email = pm.run.email(label)
    name = name or pm.faker.name()
    password = "Pw-" + pm.faker.string(12)
    user = signup(email, name, password)
    code, link = mail_code(email)
    need(call("POST", "/auth/verify", {"email": email, "code": code}), 200, "verify " + email)
    token = login(email, password)
    return {"email": email, "name": name, "password": password, "id": user["id"], "token": token}


def delete_user(token):
    if token:
        return call("DELETE", "/auth/me", auth=bearer(token))


def totals(lines, percent=0):
    """The contract's pricing rules. lines = [(unit_price_cents, quantity), ...]."""
    subtotal = 0
    for unit, qty in lines:
        subtotal += unit * qty
    discount = subtotal * percent // 100
    net = subtotal - discount
    shipping = 0 if net >= 5000 else 499
    return {"subtotal": subtotal, "discount": discount, "shipping": shipping, "total": net + shipping}


def money(cents):
    return "$" + str(cents // 100) + "." + ("0" if cents % 100 < 10 else "") + str(cents % 100)


def address(name="Rigel Tester"):
    return {"name": name, "line1": pm.faker.address(), "city": pm.faker.city(),
            "postal_code": pm.faker.digits(5), "country": "US"}


def add_to_cart(token, sku, qty):
    return call("POST", "/cart/items", {"sku": sku, "quantity": qty}, auth=bearer(token))


def place_order(token, card="tok_visa", coupon=None, key=None):
    body = {"shipping_address": address(), "payment": {"card_token": card}}
    if coupon:
        body["coupon"] = coupon
    return call("POST", "/orders", body, auth=bearer(token),
                headers={"Idempotency-Key": key or ("idem-" + pm.faker.uuid())})


def order_row(order_id):
    return pm.db.one("orders-db", "SELECT status, payment_status, reason, total_cents FROM orders WHERE id = $1", [order_id])


def wait_status_db(order_id, status, timeout=15000):
    """Poll the orders database until the order reaches `status` (no HTTP sends used)."""
    def check():
        row = order_row(order_id)
        assert row["status"] == status, "order status is " + str(row["status"]) + ", waiting for " + status
        return row
    return pm.eventually(check, timeout=timeout, interval=500)


def stock_of(sku):
    return int(pm.db.one("catalog-db", "SELECT stock FROM products WHERE sku = $1", [sku])["stock"])


def wait_stock(sku, want, timeout=15000):
    def check():
        got = stock_of(sku)
        assert got == want, "stock of " + sku + " is " + str(got) + ", waiting for " + str(want)
    pm.eventually(check, timeout=timeout, interval=500)


def run_sku(suffix):
    return "E2E-" + pm.run.id.upper() + "-" + suffix


def sweep_run():
    """Remove everything this run created in the databases (a safety net after API cleanup)."""
    like = "run-" + pm.run.id + "+%"
    sku_like = "E2E-" + pm.run.id.upper() + "-%"
    pm.db.exec("orders-db", "DELETE FROM payments WHERE order_id IN (SELECT id FROM orders WHERE email LIKE $1)", [like])
    pm.db.exec("orders-db", "DELETE FROM order_items WHERE order_id IN (SELECT id FROM orders WHERE email LIKE $1)", [like])
    pm.db.exec("orders-db", "DELETE FROM orders WHERE email LIKE $1", [like])
    pm.db.exec("catalog-db", "DELETE FROM reservations WHERE sku LIKE $1", [sku_like])
    pm.db.exec("catalog-db", "DELETE FROM products WHERE sku LIKE $1", [sku_like])
    pm.db.exec("identity-db", "DELETE FROM users WHERE email LIKE $1", [like])


def hash_rows(rows):
    """Turn the rows of a Redis HGETALL into a dict (flat list or row objects)."""
    d = {}
    if rows and isinstance(rows[0], dict) and all(("value" in r and len(r) == 1) for r in rows):
        rows = [r["value"] for r in rows]
    if rows and isinstance(rows[0], dict):
        for r in rows:
            if "field" in r and "value" in r:
                d[str(r["field"])] = r["value"]
            else:
                d.update(r)
    else:
        for i in range(0, len(rows) - 1, 2):
            d[str(rows[i])] = rows[i + 1]
    return d


def audit_statuses(rows, order_id):
    """Statuses found in the orders:audit stream entries that mention `order_id`."""
    import json
    found = []
    for r in rows:
        text = json.dumps(r)
        if order_id in text:
            for st in ["PENDING", "CONFIRMED", "REJECTED", "PAYMENT_FAILED", "CANCELLED", "SHIPPED"]:
                if '"' + st + '"' in text:
                    found.append(st)
    return found


def wait_status_api(order_id, token, status, timeout=15000):
    """Poll GET /orders/<id> until it shows `status` (one HTTP send per attempt)."""
    def check():
        r = call("GET", "/orders/" + order_id, auth=bearer(token))
        assert r.code == 200, "GET order: " + str(r.code)
        assert r.json()["status"] == status, "order status is " + str(r.json()["status"]) + ", waiting for " + status
        return r.json()
    return pm.eventually(check, timeout=timeout, interval=1000)


def redis_get(key):
    """GET a Redis key (None when missing)."""
    v = pm.db.get("cache", key)
    if isinstance(v, dict) and "value" in v:
        v = v["value"]
    if isinstance(v, list):
        v = v[0] if v else None
    return v


def val(rows):
    """The value of a one-value Redis result (GET, TTL): rows look like [{"value": v}]."""
    if not rows:
        return None
    v = rows[0]
    if isinstance(v, dict) and "value" in v:
        v = v["value"]
    return v
