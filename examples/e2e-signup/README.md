# e2e-signup

One signup flow, checked from every side: the HTTP API, the database, the welcome
mail, and the event the app publishes.

| Step | What it proves |
|---|---|
| `POST /signup` | The API accepts the request (202). |
| `pm.db.one("app", ...)` | The user row exists and is unverified. |
| `pm.mail.waitFor(...)` | The welcome mail reached the capture server; `mail.code()` pulls the code. |
| `POST /verify` | The code works. |
| `pm.messages.waitFor(...)` | A `user.verified` event for that user was published to Kafka. |
| teardown | `pm.db.exec` deletes the test user, even after a failure. |

## Run it

Point your app at the capture server (`rigel_smtp_host`, `rigel_smtp_port`) and run:

```sh
rigel run examples/e2e-signup --capture \
  --env-var base_url=http://localhost:8080 \
  --report-html e2e.html
```

The HTML, JSON and JUnit reports list, per request, every database query, message wait
and mail wait with its target, duration and outcome (the end-to-end timeline). Row data,
query parameters, message bodies and secret values are never written to reports.

## Connections

- `connections/databases/app.toml`: the app database. Read-only unless `allow_writes = true`;
  writes are refused in an environment whose name contains `prod` (or with `--production`)
  unless you pass `--allow-prod-writes`.
- `connections/messaging/kafka.toml`: the broker for `kafka:<topic>` sources. Other kinds use
  `connections/messaging/<kind>.toml` (`sqs`, `redis`, `mqtt`, `amqp`, `nats`) or a profile named in
  `waitFor({ source, profile })`. Secrets are `*_env` keys naming environment variables.

Call `pm.messages.listen(source)` in a pre-request script so messages published while the
request runs are buffered; `waitFor` then reads from that buffer.

Untrusted collections run without scripts, so `pm.db` and `pm.messages` are refused
there; trust the collection first (`rigel trust`, or `--trust` for one run).
