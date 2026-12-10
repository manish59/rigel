#!/usr/bin/env bash
# Smoke test of the main ShopKit flow through the gateway. Run from anywhere; needs the stack up.
set -euo pipefail

BASE="${BASE:-http://127.0.0.1:18080}"
HERE="$(cd "$(dirname "$0")/.." && pwd)"
RUN="$(python3 -c 'import uuid; print(uuid.uuid4().hex[:8])')"
EMAIL="smoke-${RUN}+alice@test.local"
PASSWORD="Sup3rSecret!"

fail() { echo "FAIL: $*" >&2; exit 1; }
step() { echo "== $*"; }

# req METHOD PATH [curl args...] -> sets BODY and CODE
req() {
  local method="$1" path="$2"; shift 2
  local out
  out="$(curl -sS -X "$method" -w $'\n%{http_code}' "$@" "$BASE$path")" || fail "curl $method $path"
  CODE="${out##*$'\n'}"
  BODY="${out%$'\n'*}"
}
expect() { [ "$CODE" = "$1" ] || fail "$2: expected HTTP $1, got $CODE: $BODY"; }
jget() { python3 -c 'import json,sys; d=json.loads(sys.argv[1]); print(eval(sys.argv[2]))' "$BODY" "$1"; }

step "gateway health"
req GET /health; expect 200 "gateway health"

step "signup $EMAIL"
req POST /auth/signup -H 'Content-Type: application/json' \
  -d "{\"email\":\"$EMAIL\",\"password\":\"$PASSWORD\",\"name\":\"Alice\"}"
expect 201 signup

step "read verification code from Redis"
CODE_VERIFY=""
for _ in $(seq 1 20); do
  CODE_VERIFY="$(cd "$HERE" && docker compose exec -T redis redis-cli --raw GET "verify:$EMAIL" | tr -d '\r\n')"
  [ -n "$CODE_VERIFY" ] && break
  sleep 0.5
done
[ -n "$CODE_VERIFY" ] || fail "no verification code in Redis"

step "login before verifying is refused"
req POST /auth/login -H 'Content-Type: application/json' -d "{\"email\":\"$EMAIL\",\"password\":\"$PASSWORD\"}"
expect 403 "login unverified"

step "verify"
req POST /auth/verify -H 'Content-Type: application/json' -d "{\"email\":\"$EMAIL\",\"code\":\"$CODE_VERIFY\"}"
expect 200 verify

step "login"
req POST /auth/login -H 'Content-Type: application/json' -d "{\"email\":\"$EMAIL\",\"password\":\"$PASSWORD\"}"
expect 200 login
TOKEN="$(jget "d['access_token']")"

step "add to cart"
req POST /cart/items -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' -d '{"sku":"ELEC-001","quantity":2}'
expect 201 "cart add"
req POST /cart/items -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' -d '{"sku":"BOOK-001","quantity":1}'
expect 201 "cart add 2"
[ "$(jget "d['subtotal_cents']")" = "12997" ] || fail "cart subtotal: $BODY"

step "place order with WELCOME10 and tok_visa"
req POST /orders -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' -H "Idempotency-Key: smoke-$RUN" -d '{
  "shipping_address":{"name":"Alice","line1":"1 Main St","city":"Springfield","postal_code":"12345","country":"US"},
  "payment":{"card_token":"tok_visa"},"coupon":"WELCOME10"}'
expect 201 "place order"
ORDER_ID="$(jget "d['id']")"
# subtotal 12997, discount 1299, shipping 0, total 11698
[ "$(jget "d['total_cents']")" = "11698" ] || fail "order total: $BODY"

step "poll until CONFIRMED"
STATUS=""
for _ in $(seq 1 40); do
  req GET "/orders/$ORDER_ID" -H "Authorization: Bearer $TOKEN"; expect 200 "get order"
  STATUS="$(jget "d['status']")"
  [ "$STATUS" = "CONFIRMED" ] && break
  sleep 0.5
done
[ "$STATUS" = "CONFIRMED" ] || fail "order stuck in $STATUS"

step "ship with an internal warehouse JWT"
WH_TOKEN="$(python3 - <<'PY'
import base64, hmac, hashlib, json, time
def b64(b): return base64.urlsafe_b64encode(b).rstrip(b"=").decode()
head = b64(json.dumps({"alg": "HS256", "typ": "JWT"}).encode())
body = b64(json.dumps({"iss": "warehouse", "aud": "shopkit-internal", "iat": int(time.time()), "exp": int(time.time()) + 300}).encode())
sig = b64(hmac.new(b"shopkit-internal-secret", f"{head}.{body}".encode(), hashlib.sha256).digest())
print(f"{head}.{body}.{sig}")
PY
)"
req POST "/internal/orders/$ORDER_ID/ship" -H "Authorization: Bearer $WH_TOKEN" -H 'Content-Type: application/json' \
  -d '{"carrier":"UPS","tracking_number":"1Z999AA10123456784"}'
expect 200 ship
[ "$(jget "d['status']")" = "SHIPPED" ] || fail "not shipped: $BODY"

step "cleanup (delete the account)"
req DELETE /auth/me -H "Authorization: Bearer $TOKEN"; expect 204 "delete me"

echo "OK: smoke test passed (order $ORDER_ID)"
