#!/bin/sh
# Least-privilege runtime role. The `rigel` user (database owner) runs migrations;
# the server's runtime connection should use `rigel_app`, which cannot change the
# schema and cannot UPDATE/DELETE/TRUNCATE audit_log (migration 0002 revokes that
# once the role exists). Point the server at it with:
#   RIGEL_MIGRATE_DATABASE_URL=postgres://rigel:...@db/rigel   (owner, migrations only)
#   RIGEL_DATABASE_URL=postgres://rigel_app:...@db/rigel       (runtime)
# Set RIGEL_APP_PASSWORD in the db service environment to enable the login.
set -eu
if [ -n "${RIGEL_APP_PASSWORD:-}" ]; then
  psql -v ON_ERROR_STOP=1 -v pw="$RIGEL_APP_PASSWORD" -U "$POSTGRES_USER" -d "$POSTGRES_DB" <<'SQL'
CREATE ROLE rigel_app LOGIN PASSWORD :'pw' NOSUPERUSER NOCREATEDB NOCREATEROLE;
GRANT CONNECT ON DATABASE rigel TO rigel_app;
GRANT USAGE ON SCHEMA public TO rigel_app;
ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO rigel_app;
SQL
fi
