# Starter templates

A template is a small, documented collection for one kind of testing. Pick "what do I want
to test", get requests that already run, then point them at your app.

Every request has a **Docs** tab that says what it shows and what to change. Every template
has a `README.md` with the same in one place. Environments hold placeholders only; secrets
are named (`*_var`, keychain) and never written to the collection.

## Create one

Desktop: **New project…** on the welcome screen (or **New collection…** in an open project),
pick a card, **Create project**. The first request opens. The project's `local` environment
takes the template's own `base_url` (its mock), shown in the form so you can point it at your
app instead (ADR 0033).

![Template picker](screenshots/templates/01-picker.png)

CLI:

```sh
rigel new --list-templates                 # id, description, what it needs
rigel new my-tests --template crud-flow    # create it (a new folder: trusted)
rigel --json new --list-templates          # {"templates":[{id,name,description,offline,needs}]}
```

`rigel new <dir>` with no `--template` still creates the quick example; `--template empty`
creates an empty collection (its project's `local` environment holds `base_url`, default
`http://localhost:3000`, or `--base-url`). A template never overwrites existing files.

## The templates

| Id | Name | What it shows | Runs offline |
|---|---|---|---|
| `api-checks` | API checks | Status, headers, JSON fields, response time, a JSON Schema, a 404 | yes |
| `auth` | Auth flows | Bearer token, API key, OAuth2 client credentials, log in once and reuse the token | yes |
| `crud-flow` | Chained CRUD flow | Create → read → update → delete → confirm gone, passing the id; teardown cleans up | yes |
| `data-driven` | Data-driven | One iteration per row of `data/signups.csv` or `.json`, expected status per row; `runs/all-rows.run.toml` | yes |
| `contract` | Contract / OpenAPI | `rigel run --contract api.yaml` checks every request and response; `matchSchema` in a test | yes |
| `graphql` | GraphQL | Query with variables, mutation, GraphQL `errors` handling | yes |
| `load` | Load / performance | `load/smoke.load.toml`: stages, p95 latency and error-rate thresholds | yes |
| `mock` | Mock server | `rigel mock` from a spec: examples, named examples, forced status, request validation | yes |
| `realtime` | Realtime | Server-Sent Events (offline), WebSocket and gRPC health check (need a server) | SSE only |
| `database` | Database checks | API result matches the Postgres row (`rigel.db`), a `db` query item; `databases/app.toml` with env tags and `*_var` credentials | needs Postgres |
| `messaging` | Messaging | Kafka publish and wait-for-message, API-published event, Amazon SQS send and receive (no destructive reads) | needs Kafka, SQS or LocalStack |
| `e2e` | Full-stack end-to-end | Sign-up: API call → DB row → welcome mail (capture) → verify → Kafka event; teardown deletes the user | needs your app, Postgres, Kafka |

## Run an offline template

Offline templates ship an `api.yaml`, and `base_url` defaults to `http://127.0.0.1:4010`:

```sh
rigel mock --from my-tests/api.yaml --port 4010 &
rigel run my-tests
```

Each template is a project (`rigel-project.toml`, see [environments.md](environments.md)):
its `local` environment points at the mock and is selected, so `rigel run` needs no `-e`. To
test your app instead, set `base_url` in the `my-app` environment, select it
(`rigel env use my-app`, or the environment menu in the desktop app) and keep or replace
`api.yaml` with your spec.

## Templates that need a service

`database`, `messaging`, `e2e` and parts of `realtime` load and lint cleanly without the
service. Until it is connected, their tests fail with a message that says what to connect
("connect your Postgres (databases/app.toml): …"), not a crash. The README of each template
lists the variables and secret names to set, for example `APP_DB_USER` / `APP_DB_PASSWORD`
(set them in the keychain, or as `RIGEL_SECRET_APP_DB_USER` in CI).

![Database template, picked](screenshots/templates/03-picker-database.png)

## Where templates live

Sources are in [`templates/<id>/`](../templates) at the repository root. A build script
(`crates/rigel-workspace/build.rs`) embeds them in the binaries, so `rigel` and the desktop
app need no files at run time. To add one: create `templates/<id>/`, add a `Starter` entry in
`crates/rigel-workspace/src/scaffold/templates.rs`, and the tests check that it loads with no
warnings, every request has docs and tests, it lints clean and holds no secrets.
