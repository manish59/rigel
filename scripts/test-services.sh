#!/usr/bin/env bash
# Real-service test stack (testenv/docker-compose.yml): Postgres, MySQL, SQL Server, MongoDB,
# Redis, DynamoDB Local, Kafka, RabbitMQ, MQTT, NATS, S3 (RustFS), Loki, Jaeger.
#
#   scripts/test-services.sh up [services...]   start (or repair) the stack and wait until healthy
#   scripts/test-services.sh seed               write the demo fixtures (tables, documents, keys, items)
#   scripts/test-services.sh test [cargo args]  up + seed + every live suite + the demo collection
#   scripts/test-services.sh demo               run testenv/collection against the stack
#   scripts/test-services.sh status | down
#
# `test` tears the stack down at the end unless KEEP_UP=1. FULL=1 adds the `full` profile
# (OpenSearch). See testenv/README.md.
set -euo pipefail
cd "$(dirname "$0")/.."
COMPOSE=(docker compose -f testenv/docker-compose.yml)
if [ "${FULL:-0}" = "1" ]; then COMPOSE+=(--profile full); fi
COLLECTION=testenv/collection
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"

# One-shot setup containers: they must have exited 0, not be "healthy".
ONE_SHOT="s3-setup"

up() {
  "${COMPOSE[@]}" up -d --wait --wait-timeout 300 "$@" || true
  if ! check_healthy quiet "$@"; then
    # Recreate only what failed, with fresh anonymous volumes: a stale volume from an earlier
    # run (for example RabbitMQ's .erlang.cookie owned by another uid) must not survive.
    # Healthy services, which other runs may be using, are left alone.
    echo "recreating unhealthy services: ${BAD[*]}" >&2
    "${COMPOSE[@]}" up -d --wait --wait-timeout 300 --force-recreate --renew-anon-volumes \
      "${BAD[@]}" || true
  fi
  check_healthy verbose "$@"
}

# Is every requested service (default: all in the active profiles) running and healthy, or,
# for a one-shot, exited 0? Sets BAD to the others; `verbose` prints their state and logs.
# `docker compose up --wait` has returned 0 while a container had crashed.
BAD=()
check_healthy() {
  local mode=$1; shift
  local svc state health code id
  local services=("$@")
  BAD=()
  if [ ${#services[@]} -eq 0 ]; then
    while IFS= read -r svc; do services+=("$svc"); done < <("${COMPOSE[@]}" config --services)
  fi
  for svc in "${services[@]}"; do
    id=$("${COMPOSE[@]}" ps -a -q "$svc" 2>/dev/null | head -n1)
    if [ -z "$id" ]; then
      BAD+=("$svc"); [ "$mode" = verbose ] && echo "service $svc: not created" >&2
      continue
    fi
    state=$(docker inspect -f '{{.State.Status}}' "$id")
    health=$(docker inspect -f '{{if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}}' "$id")
    code=$(docker inspect -f '{{.State.ExitCode}}' "$id")
    if [[ " $ONE_SHOT " == *" $svc "* ]]; then
      { [ "$state" = exited ] && [ "$code" = 0 ]; } && continue
    elif [ "$state" = running ] && { [ "$health" = healthy ] || [ "$health" = none ]; }; then
      continue
    fi
    BAD+=("$svc")
    if [ "$mode" = verbose ]; then
      echo "service $svc: $state/$health (exit $code)" >&2
      docker logs --tail 20 "$id" >&2 || true
    fi
  done
  if [ ${#BAD[@]} -ne 0 ]; then
    [ "$mode" = verbose ] && echo "stack is not healthy: ${BAD[*]}" >&2
    return 1
  fi
}

down() { "${COMPOSE[@]}" down -v --remove-orphans; }

status() {
  "${COMPOSE[@]}" ps -a --format 'table {{.Service}}\t{{.Status}}\t{{.Ports}}'
  # shellcheck disable=SC2046
  docker stats --no-stream --format '{{.Name}}\t{{.MemUsage}}\t{{.CPUPerc}}' \
    $("${COMPOSE[@]}" ps -q) 2>/dev/null || true
}

rigel_bin() {
  if [ -n "${RIGEL_BIN:-}" ]; then echo "$RIGEL_BIN"; return; fi
  cargo build -q -p rigel-cli >&2
  echo "target/debug/rigel"
}

# Fixtures for the demo collection, written through Rigel's own write path (--allow-writes).
seed() {
  local rigel
  rigel=$(rigel_bin)
  local db=("$rigel" db query "$COLLECTION" -e testenv)
  echo "seed: SQL Server database" >&2
  "${db[@]}" mssql --env-var mssql_db=master --allow-writes \
    --sql "IF DB_ID('rigel') IS NULL CREATE DATABASE rigel" >/dev/null
  local create="CREATE TABLE demo_products (id INT PRIMARY KEY, sku VARCHAR(20) NOT NULL, name VARCHAR(50) NOT NULL, price DECIMAL(10,2) NOT NULL)"
  local insert="INSERT INTO demo_products (id, sku, name, price) VALUES (1, 'A-1', 'Apple', 1.50), (2, 'B-2', 'Banana', 7.25), (3, 'C-3', 'Cherry', 12.00)"
  for conn in pg mysql mssql; do
    echo "seed: $conn demo_products" >&2
    "${db[@]}" "$conn" --allow-writes --sql "DROP TABLE IF EXISTS demo_products; $create; $insert" >/dev/null
  done
  echo "seed: mongo products" >&2
  "${db[@]}" mongo --allow-writes --op delete --target products --args '{"filter": {}, "many": true, "all": true}' >/dev/null
  "${db[@]}" mongo --allow-writes --op insert --target products --args \
    '{"documents": [{"sku": "A-1", "name": "Apple", "price": 1.5}, {"sku": "B-2", "name": "Banana", "price": 7.25}, {"sku": "C-3", "name": "Cherry", "price": 12}]}' >/dev/null
  echo "seed: redis keys" >&2
  "${db[@]}" redis --allow-writes --op set --target rigel:demo:greeting --args '["hello from testenv"]' >/dev/null
  "${db[@]}" redis --allow-writes --op hset --target rigel:demo:product:B-2 --args '["name", "Banana", "price", "7.25"]' >/dev/null
  echo "seed: dynamodb demo_products" >&2
  # Rigel has no CreateTable operation (tables are infrastructure); DynamoDB Local accepts any
  # credentials, so a plain signed-looking request creates it. 400 = it already exists.
  curl -s -o /dev/null -w '' -X POST http://127.0.0.1:18000/ \
    -H 'Content-Type: application/x-amz-json-1.0' \
    -H 'X-Amz-Target: DynamoDB_20120810.CreateTable' \
    -H 'Authorization: AWS4-HMAC-SHA256 Credential=testenv/20240101/us-east-1/dynamodb/aws4_request, SignedHeaders=host, Signature=0' \
    --data '{"TableName": "demo_products", "BillingMode": "PAY_PER_REQUEST", "AttributeDefinitions": [{"AttributeName": "sku", "AttributeType": "S"}], "KeySchema": [{"AttributeName": "sku", "KeyType": "HASH"}]}'
  for item in '{"sku": "A-1", "name": "Apple", "price": 1.5}' '{"sku": "B-2", "name": "Banana", "price": 7.25}' '{"sku": "C-3", "name": "Cherry", "price": 12}'; do
    AWS_ACCESS_KEY_ID=testenv AWS_SECRET_ACCESS_KEY=testenv \
      "${db[@]}" dynamo --allow-writes --op put_item --target demo_products --args "{\"item\": $item}" >/dev/null
  done
  echo "seed: done" >&2
}

demo() {
  local rigel
  rigel=$(rigel_bin)
  mkdir -p target/testenv
  AWS_ACCESS_KEY_ID=testenv AWS_SECRET_ACCESS_KEY=testenv \
    "$rigel" run "$COLLECTION" -e testenv --correlate --trust --no-interactive \
    -r cli -r junit -r json \
    --report-junit target/testenv/demo-junit.xml --report-json target/testenv/demo.json "$@"
}

# Environment for every opt-in suite (see testenv/README.md for the variables).
live_env() {
  export RIGEL_TEST_SERVICES=1
  export RIGEL_TEST_KAFKA="${RIGEL_TEST_KAFKA:-127.0.0.1:19092}"
  export RIGEL_TEST_PG_URL="${RIGEL_TEST_PG_URL:-postgres://rigel:rigel@127.0.0.1:15432/rigel}"
  export RIGEL_TEST_MYSQL_URL="${RIGEL_TEST_MYSQL_URL:-mysql://rigel:rigel@127.0.0.1:13306/rigel}"
  export RIGEL_TEST_MSSQL_URL="${RIGEL_TEST_MSSQL_URL:-server=tcp:127.0.0.1,11433;user=sa;password=Rigel_pass1;database=tempdb;TrustServerCertificate=true}"
  export RIGEL_MONGO_URI="${RIGEL_MONGO_URI:-mongodb://127.0.0.1:17017}"
  export RIGEL_TEST_S3_URL="${RIGEL_TEST_S3_URL:-http://127.0.0.1:19000}"
  export RIGEL_TEST_LOKI_URL="${RIGEL_TEST_LOKI_URL:-http://127.0.0.1:13100}"
  export RIGEL_TEST_JAEGER_URL="${RIGEL_TEST_JAEGER_URL:-http://127.0.0.1:16686}"
  export RIGEL_TEST_OTLP_URL="${RIGEL_TEST_OTLP_URL:-http://127.0.0.1:14318}"
  if [ "${FULL:-0}" = "1" ]; then
    export RIGEL_TEST_OPENSEARCH_URL="${RIGEL_TEST_OPENSEARCH_URL:-http://127.0.0.1:19200}"
  fi
}

run_tests() {
  up
  local rc=0 failed=()
  live_env
  RIGEL_BIN="" seed || { echo "seed failed" >&2; rc=1; failed+=(seed); }
  suite() {
    local name=$1; shift
    echo "==> $name" >&2
    if ! "$@"; then rc=1; failed+=("$name"); fi
  }
  # The live tests are #[ignore]d so a plain `cargo test` reports them as ignored, not
  # passed (RIGEL-AUDIT-021); --include-ignored runs them, and each fails if its service
  # variables are missing. OpenSearch is only in the FULL=1 profile.
  local skip_os=()
  if [ "${FULL:-0}" != "1" ]; then skip_os=(--skip opensearch); fi
  suite "rigel-db live (pg, mysql, mssql)" \
    cargo test -p rigel-db --features live-db live_tests -- --include-ignored --test-threads=1
  suite "rigel-db-nosql live (mongo)" \
    env RIGEL_DOCKER_TESTS=1 cargo test -p rigel-db-nosql live_ -- --include-ignored --test-threads=1
  suite "rigel-integrations live (s3, loki, jaeger)" \
    cargo test -p rigel-integrations --test live -- --include-ignored ${skip_os[@]+"${skip_os[@]}"} --test-threads=1
  suite "rigel-cli kafka publish (unit, live broker)" \
    cargo test -p rigel-cli --bin rigel kafka_publish_against_a_live_broker -- --include-ignored
  suite "rigel-cli e2e (services, stack, db, db_nosql, queues)" \
    cargo test -p rigel-cli --test e2e_services --test e2e_stack --test db --test db_nosql \
    --test queues_cli "$@" -- --include-ignored --test-threads=1
  suite "demo collection" demo
  if [ "${KEEP_UP:-0}" != "1" ]; then down; fi
  if [ $rc -ne 0 ]; then echo "FAILED: ${failed[*]}" >&2; else echo "all live suites passed" >&2; fi
  return $rc
}

case "${1:-}" in
  up) shift; up "$@" ;;
  down) down ;;
  status) status ;;
  seed) seed ;;
  demo) shift; demo "$@" ;;
  env) live_env; env | grep -E '^RIGEL_(TEST|MONGO)' | sort ;;
  # Run one command with the suite's environment, e.g. a single test against a running stack:
  #   scripts/test-services.sh exec cargo test -p rigel-cli --test e2e_stack s3_
  exec) shift; live_env; exec "$@" ;;
  test) shift; run_tests "$@" ;;
  *) echo "usage: $0 up [svc...]|seed|demo|test [cargo args]|status|down|env|exec <cmd>" >&2; exit 2 ;;
esac
