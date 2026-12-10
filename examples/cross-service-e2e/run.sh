#!/usr/bin/env bash
# ShopKit end-to-end tests with Rigel.
#
# Headline (needs only Docker; Rigel is built inside a container, first run takes minutes):
#   ./run.sh test                    start the app, run the end-to-end collection, exit code = result
#   ./run.sh fake-data [N]           create N customers, products and orders (default 25, --seed 42)
#   ./run.sh load [browse|checkout]  run a load profile (default browse)
#   ./run.sh down                    stop everything and delete the data
#
# Host mode (uses a rigel on this machine, -e local, the app from `./run.sh up`):
#   ./run.sh up | e2e-host | fake-data-host [N] | load-host [profile] | validate
#
# Environment:
#   RIGEL       rigel binary for host mode (default: rigel on PATH)
#   SMTP_BIND   host mode: where the mail catcher listens (default 127.0.0.1:2525). Docker Desktop
#               containers reach the host through host.docker.internal; if mail does not arrive set
#               SMTP_BIND=0.0.0.0:2525 (adds --allow-remote).
#   HTTP_BIND   host mode: webhook catcher (default 127.0.0.1:18025; 8025 is often taken)
#   SEED        fake-data seed (default 42);  FAKE_CLEANUP=1 (any value) removes the fake data after the run
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT="$HERE/project"
COMPOSE=(docker compose -f "$HERE/docker-compose.yml")
APP_COMPOSE=(docker compose -f "$HERE/app/docker-compose.yml")
RIGEL="${RIGEL:-rigel}"
SMTP_BIND="${SMTP_BIND:-127.0.0.1:2525}"
HTTP_BIND="${HTTP_BIND:-127.0.0.1:18025}"
OUT="${OUT:-$HERE/reports}"

# Read the first KEY that exists in app/.env, else the published default from CONTRACT.md.
envval() {
  local default="$1"; shift
  local key line
  for key in "$@"; do
    line="$(grep -E "^${key}=" "$HERE/app/.env" 2>/dev/null | tail -1 || true)"
    if [ -n "$line" ]; then
      line="${line#*=}"; line="${line%\"}"; line="${line#\"}"
      printf '%s' "$line"; return
    fi
  done
  printf '%s' "$default"
}

# Secrets are never in project files; Rigel reads RIGEL_SECRET_<NAME> (variable name upper-cased).
export_secrets() {
  export RIGEL_SECRET_ADMIN_PASSWORD="$(envval admin-pass ADMIN_PASSWORD)"
  export RIGEL_SECRET_VIEWER_PASSWORD="$(envval viewer-pass VIEWER_PASSWORD)"
  export RIGEL_SECRET_PARTNER_API_KEY="$(envval partner-key-123 PARTNER_API_KEY)"
  export RIGEL_SECRET_JWT_SECRET="$(envval shopkit-dev-jwt-secret-change-me JWT_SECRET)"
  export RIGEL_SECRET_INTERNAL_JWT_SECRET="$(envval shopkit-internal-secret INTERNAL_JWT_SECRET)"
  export RIGEL_SECRET_BACKOFFICE_CLIENT_SECRET="$(envval backoffice-secret OAUTH_BACKOFFICE_SECRET)"
  export RIGEL_SECRET_REPORTING_CLIENT_SECRET="$(envval reporting-secret OAUTH_REPORTING_SECRET)"
  export RIGEL_SECRET_CUSTOMER_PASSWORD="$(envval 'Passw0rd!' SEED_CUSTOMER_PASSWORD)"
  export RIGEL_SECRET_SHOP_DB_PASSWORD="$(envval shop-pass POSTGRES_PASSWORD)"
}

smtp_flags() {
  SMTP_FLAGS=(--smtp "$SMTP_BIND" --http "$HTTP_BIND")
  case "$SMTP_BIND" in 127.*|localhost:*|\[::1\]:*) ;; *) SMTP_FLAGS+=(--allow-remote) ;; esac
}

need_app() {
  curl -sf http://127.0.0.1:18080/health >/dev/null || {
    echo "ShopKit is not answering on http://127.0.0.1:18080. Start it with: ./run.sh up" >&2; exit 1; }
}

cmd="${1:-help}"; shift || true
case "$cmd" in
  test)
    "${COMPOSE[@]}" run --build --rm --use-aliases e2e "$@" ;;
  fake-data)
    n="${1:-25}"; [ "$#" -gt 0 ] && shift
    "${COMPOSE[@]}" run --build --rm --use-aliases fake-data fake-data "$n" "${SEED:-42}" \
      ${FAKE_CLEANUP:+--env-var fake_cleanup=true} "$@" ;;
  load)
    profile="${1:-browse}"; [ "$#" -gt 0 ] && shift
    "${COMPOSE[@]}" run --build --rm --use-aliases load load "$profile" "$@" ;;
  down)
    "${COMPOSE[@]}" down -v --remove-orphans ;;
  up)
    "${APP_COMPOSE[@]}" up -d --build --wait ;;
  validate)
    "$RIGEL" validate "$PROJECT" ;;
  e2e-host)
    need_app; export_secrets; smtp_flags; mkdir -p "$OUT"
    "$RIGEL" run "$PROJECT/collections/e2e" -e local --trust --capture "${SMTP_FLAGS[@]}" \
      --timeout-script 30000 --reporters cli --reporters html --reporters junit \
      --report-html "$OUT/e2e.html" --report-junit "$OUT/e2e.xml" "$@" ;;
  fake-data-host)
    need_app; export_secrets; smtp_flags; mkdir -p "$OUT"
    n="${1:-25}"; [ "$#" -gt 0 ] && shift
    extra=(); [ "${FAKE_CLEANUP:-0}" = 1 ] && extra=(--env-var fake_cleanup=true)
    "$RIGEL" run "$PROJECT/collections/fake-data" -e local --trust --capture "${SMTP_FLAGS[@]}" \
      --timeout-script 30000 -n "$n" --seed "${SEED:-42}" ${extra[@]+"${extra[@]}"} \
      --reporters cli --reporters html --report-html "$OUT/fake-data.html" "$@" ;;
  load-host)
    need_app; export_secrets; mkdir -p "$OUT"
    profile="${1:-browse}"; [ "$#" -gt 0 ] && shift
    "$RIGEL" load "$PROJECT/collections/load" -e local --profile "$profile" --trust \
      --out "$OUT/load-$profile.json" --html "$OUT/load-$profile.html" "$@" ;;
  help|-h|--help)
    sed -n '2,22p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//' ;;
  *)
    echo "unknown command: $cmd (try ./run.sh help)" >&2; exit 2 ;;
esac
