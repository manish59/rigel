#!/usr/bin/env bash
# Get ShopKit ready to explore by hand in the Rigel desktop app:
#   1. start the app stack (Docker) and wait until every container is healthy,
#   2. put the demo secrets into the project's secrets vault for its `local` environment
#      with `rigel secrets set` (the same store the desktop app reads),
#   3. print what to open and click.
# The secret values are the throwaway demo values from runner/rigel-secrets.env.
set -euo pipefail
DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT="$DIR/project"
ENV_NAME="${ENV_NAME:-local}"
RIGEL="${RIGEL_BIN:-rigel}"   # the rigel CLI (cargo build -p rigel-cli -> target/debug/rigel)

echo "==> Starting the ShopKit stack (first start builds the app image)"
docker compose -f "$DIR/app/docker-compose.yml" up -d --build --wait

project_id="$(sed -n 's/^id *= *"\(.*\)"/\1/p' "$PROJECT/rigel-project.toml" | head -1)"
[ -n "$project_id" ] || { echo "no id in $PROJECT/rigel-project.toml" >&2; exit 1; }

# Secret variable keys of the environment: `key = "x"` followed (in the same block) by `secret = true`.
secret_keys="$(awk '
  /^\[\[variables\]\]/ { if (k != "" && s) print k; k=""; s=0; next }
  /^key *=/            { gsub(/^key *= *"|"$/, ""); k=$0; next }
  /^secret *= *true/   { s=1 }
  END                  { if (k != "" && s) print k }
' "$PROJECT/environments/$ENV_NAME.toml")"

value_for() {  # RIGEL_SECRET_<UPPERCASE KEY> from runner/rigel-secrets.env
  local want="RIGEL_SECRET_$(printf '%s' "$1" | tr '[:lower:]-' '[:upper:]_')"
  sed -n "s/^${want}=//p" "$DIR/runner/rigel-secrets.env" | head -1
}

echo "==> Secrets for environment '$ENV_NAME' (project id $project_id)"
missing=0
for key in $secret_keys; do
  val="$(value_for "$key")"
  if [ -z "$val" ]; then echo "   ! no value for $key in runner/rigel-secrets.env"; missing=1; continue; fi
  # Same vault the desktop app writes (value on stdin, never on the command line).
  printf '%s' "$val" | "$RIGEL" secrets set "$key" --env "$ENV_NAME" --project "$PROJECT" >/dev/null
  echo "   stored $key"
done

cat <<EOF

==> Ready. In the Rigel desktop app:
   1. Open folder: $PROJECT   (trust it when asked: the tests run scripts and reach the databases)
   2. Environment: $ENV_NAME (already selected)
   3. Test services > Mail: switch on (listens on 127.0.0.1:2525, where the app sends its mail)
   4. Collections > e2e: run 01-smoke first, then 02..06, or Run the whole collection.
      fake-data and load are separate collections (Load test window for load/*.load.toml).

   App:      http://localhost:18080   (credentials: CONTRACT.md / app/.env)
   Postgres: 127.0.0.1:25432 shop/shop-pass   Redis: 127.0.0.1:26379   Kafka: localhost:29092
   Stop:     docker compose -f $DIR/app/docker-compose.yml down
EOF
exit $missing
