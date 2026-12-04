# Database checks

An end-to-end test does not stop at the HTTP response: check that the database holds what
the API says.

| File | What it is |
|---|---|
| `01-api-matches-row.req.toml` | call the API, read the row with `pm.db.one`, compare |
| `02-query-rows.req.toml` | a database item: SQL on the connection, rows as the response |
| `databases/app.toml` | the Postgres connection: no credentials, tagged `local` and `staging` |
| `environments/local.toml`, `staging.toml` | host, port, database name per environment |
| `db/schema.sql` | a `users` table to try it on an empty Postgres |

## Connect your Postgres

1. Set `db_host`, `db_port` and `db_name` in `environments/local.toml` (and `base_url`, your
   app's URL).
2. Sign in once:
   - Desktop: pick the `local` environment and run a request; Rigel asks "Sign in to app"
     and keeps the user and password in the OS keychain for this collection and environment.
   - CLI / CI: `RIGEL_SECRET_APP_DB_USER=... RIGEL_SECRET_APP_DB_PASSWORD=...`
3. Run it:

```sh
rigel run . -e local
```

No Postgres yet? Each database test fails with `connect your Postgres (databases/app.toml):`
and the reason (a missing secret, a refused connection), and the API test still runs.

To try it on an empty database: `rigel db query . app -e local --file db/schema.sql
--allow-writes` creates and fills a `users` table.

## Rules that keep it safe

- The connection is read-only: statements that write are refused unless the file says
  `allow_writes = true` (and never in an environment named like production without
  `--allow-prod-writes`).
- Values are bound as parameters (`$1`); a `{{variable}}` inside SQL is refused.
- `environments = ["local", "staging"]`: selecting any other environment refuses to connect,
  naming where the connection exists.
- Rows and parameters are never written to reports; statements are, with secrets masked.

## Without your app

The HTTP part can run against Rigel's mock (`rigel mock --from api.yaml --port 4010`) while
the database checks still need Postgres:

```sh
rigel run . -e local --env-var base_url=http://127.0.0.1:4010
```
