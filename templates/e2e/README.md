# Full-stack end-to-end

One sign-up, checked from every side the user never sees:

| Step | What it proves |
|---|---|
| `01` POST `/signup` | the API accepts it (202) |
| `01` `rigel.db.one("app", ...)` | the user row exists and is not verified |
| `01` `rigel.mail.waitFor(...)` | the welcome mail reached Rigel's capture server; `mail.code()` reads the code |
| `02` POST `/verify` | the code works |
| `02` `rigel.messages.waitFor(...)` | the app published `user.verified` for that user to Kafka |
| teardown (`rigel.toml`) | `rigel.db.exec` deletes the test user, even after a failure |

Each run signs up a new address (`run-<run id>+signup@test.local`), so runs never collide.

## Connect your app and services

1. Pick the `local` environment and set `base_url` (your app), `db_host` / `db_port` /
   `db_name` (Postgres) and `kafka_brokers`.
2. Sign in to `app` once (desktop: "Sign in to app", kept in the OS keychain; CI:
   `RIGEL_SECRET_APP_DB_USER`, `RIGEL_SECRET_APP_DB_PASSWORD`).
3. Point your app's SMTP at Rigel's capture server (printed by `--capture`, by default
   `127.0.0.1:1025`).
4. Run it:

```sh
rigel run . -e local --capture --report-html e2e.html
```

The HTML, JSON and JUnit reports show an end-to-end timeline per request: every database
query, mail wait and message wait with its target, duration and outcome. Rows, message
bodies, mail contents and secrets are never written to reports.

## What a missing piece looks like

Without Postgres, Kafka or `--capture`, each check fails with what to connect
(`connect your Postgres (connections/databases/app.toml): ...`, `connect your Kafka: nothing answers on
localhost:9092`, `run with --capture ...`). The HTTP calls can run against Rigel's mock
(`rigel mock --from api.yaml --port 4010`, then `rigel run . -e mock`) to see the flow first.

## Safety

- `connections/databases/app.toml` allows writes (for the teardown) but only in `local` and `staging`;
  writes in an environment named like production need `--allow-prod-writes`.
- Untrusted collections run no scripts, so nothing connects until you trust the collection
  (collections you create are trusted).
