#!/usr/bin/env bash
# Get ShopKit ready to explore by hand in the Rigel desktop app:
#   1. start the app stack (Docker) and wait until every container is healthy,
#   2. put the demo secrets into the OS keychain for the project's `local` environment
#      (macOS; elsewhere it prints them for Rigel's environment editor),
#   3. print what to open and click.
# The secret values are the throwaway demo values from runner/rigel-secrets.env.
set -euo pipefail
DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT="$DIR/project"
ENV_NAME="${ENV_NAME:-local}"
SERVICE="dev.rigel.Rigel"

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
  if [ "$(uname)" = "Darwin" ]; then
    # -U updates an existing item; -A lets the Rigel app read it without a prompt
    # (acceptable here: these are public demo values, never real credentials).
    security add-generic-password -U -A -s "$SERVICE" -a "$project_id|e:$ENV_NAME|$key" -w "$val"
    echo "   stored $key"
  else
    echo "   $key = $val"
  fi
done
if [ "$(uname)" != "Darwin" ]; then
  echo "   Enter these in Rigel: Environments > $ENV_NAME > each secret's value (stored in your OS keychain)."
fi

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
