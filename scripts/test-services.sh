#!/usr/bin/env bash
# Real-service test stack: Kafka, Postgres, MySQL, Redis, RabbitMQ, MQTT, NATS in Docker.
#   scripts/test-services.sh up|down|status|test [cargo test args...]
# `test` brings the stack up, runs the gated suite and tears the stack down
# (KEEP_UP=1 leaves it running).
set -euo pipefail
cd "$(dirname "$0")/.."
COMPOSE=(docker compose -f testenv/docker-compose.yml)

up() { "${COMPOSE[@]}" up -d --wait --wait-timeout 300; }
down() { "${COMPOSE[@]}" down -v --remove-orphans; }
status() {
  "${COMPOSE[@]}" ps --format 'table {{.Service}}\t{{.Status}}'
  # shellcheck disable=SC2046
  docker stats --no-stream --format '{{.Name}}\t{{.MemUsage}}\t{{.CPUPerc}}' \
    $("${COMPOSE[@]}" ps -q) 2>/dev/null || true
}
run_tests() {
  up
  local rc=0
  RIGEL_TEST_SERVICES=1 \
  RIGEL_TEST_KAFKA="${RIGEL_TEST_KAFKA:-127.0.0.1:19092}" \
  RIGEL_TEST_PG_URL="${RIGEL_TEST_PG_URL:-postgres://rigel:rigel@127.0.0.1:15432/rigel}" \
  RIGEL_TEST_MYSQL_URL="${RIGEL_TEST_MYSQL_URL:-mysql://rigel:rigel@127.0.0.1:13306/rigel}" \
  CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" \
    cargo test -p rigel-cli --test e2e_services "$@" -- --test-threads=1 || rc=$?
  if [ "${KEEP_UP:-0}" != "1" ]; then down; fi
  return $rc
}
case "${1:-}" in
  up) up ;;
  down) down ;;
  status) status ;;
  test) shift; run_tests "$@" ;;
  *) echo "usage: $0 up|down|status|test [cargo args]" >&2; exit 2 ;;
esac
