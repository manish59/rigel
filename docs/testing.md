# End-to-end test core

Hooks, `rigel.eventually`, fixtures, seeded data, run isolation, retries and OTP.
Everything here is additive: collections that use none of it behave exactly as before.

Scripts use the `rigel` object. `pm` is the same object under its Postman name (`rigel === pm`),
kept so most Postman scripts run as they are ([differences](file-format.md#differences-from-postman));
every `rigel.x` below is also `pm.x`. See
[Scripts in the file format](file-format.md#scripts).

## Hooks

Scripts under `[scripts]` in `rigel.toml` (collection) and `folder.toml` (folder) gain two keys:

```toml
[scripts.setup]
code = "rigel.collectionVariables.set('tenant', 'acme-' + rigel.run.id);"

[scripts.teardown]
code = "rigel.sendRequest({ method: 'DELETE', url: rigel.variables.replaceIn('{{base}}/tenants/{{tenant}}') });"
```

Run-level hooks come from the embedder (`RunOptions::before_all` / `after_all`) or the CLI
(`rigel run --before-all setup.js --after-all cleanup.js`).

Order for one run:

```
before_all -> collection setup
  per iteration: folder setup -> its requests -> folder teardown   (for each folder entered)
collection teardown -> after_all
```

- Hook scripts see the same `rigel.*` API as pre-request scripts (`rigel.sendRequest`, variables,
  `rigel.fixtures`, `rigel.eventually`, ...). Variables they set are visible to later requests and
  to teardown, so a setup can store created ids for the teardown to delete.
- A folder's setup runs when the run first enters the folder in an iteration; its teardown runs
  when the run leaves it or the iteration ends. Collection setup/teardown and run hooks run
  once per run, not per iteration.
- **Teardown and `after_all` always run**: after failed requests, `--bail`, and cancellation.
  They ignore the cancel flag.
- If `before_all` or the collection setup fails, no request runs (teardown and `after_all`
  still do). If a folder setup fails, that folder's requests are reported as skipped.
- Every hook's outcome is in `summary.hooks` (JSON report key `hooks`) with its kind, scope,
  error, tests and console, separate from request results. A failed hook fails the run
  (`stats.hooks_failed`).

## `rigel.eventually(fn, { timeout, interval })`

Retries `fn` until it stops throwing (or its promise stops rejecting) or `timeout` ms pass.
`fn` may be sync or async, may call `rigel.sendRequest`, and receives the attempt number.
Defaults: `timeout` 5000 ms, `interval` 250 ms. Resolves with `fn`'s return value.

```js
rigel.test("order reaches SHIPPED", async () => {
  await rigel.eventually(async () => {
    const r = await rigel.sendRequest(rigel.variables.replaceIn("{{base}}/orders/{{id}}"));
    rigel.expect(r.json().status).to.equal("SHIPPED");
  }, { timeout: 30000, interval: 500 });
});
```

On failure the error reads `rigel.eventually: gave up after N attempts in T ms (timeout X ms).
Last error: <message>`. Notes:

- Await it (inside `rigel.test` for a named result). An un-awaited call that fails is still
  reported, as a failed test named `rigel.eventually`.
- It never exceeds the script time limit (`--timeout-script`, default 5000 ms): the effective
  timeout is capped to what is left. Raise `--timeout-script` for long waits. Each
  `rigel.sendRequest` still counts toward the per-script send limit.
- Waiting sleeps through the host (no busy loop). Cancelling the run ends the wait with
  `cancelled after N attempts`.

## Fixtures

```
fixtures/
  users.json           rigel.fixtures.get("users")        parsed JSON
  plans.csv            rigel.fixtures.get("plans")        [{header: "value", ...}, ...] (strings)
  billing/cards.json   rigel.fixtures.get("billing/cards")
```

`rigel.fixtures.list()` returns the names. Names may contain letters, digits, `-_./` and no
`..`; files over 16 MB are refused. Per-run data supplied by the embedder
(`RunOptions::fixture_data`, a name -> JSON map) takes precedence over files of the same name.
To pass data from a setup hook to requests, store JSON in a variable:
`rigel.collectionVariables.set("created", JSON.stringify(ids))`.

## Seeded data

```sh
rigel run . --seed 42
```

The seed drives `rigel.faker`, the template helpers (`{{ random.int(1,9) }}`,
`{{ faker.email() }}`) and `{{$guid}}` / `{{$randomInt}}`. Without `--seed` a random one is
chosen. **Every report prints the seed** (`seed: N` in the CLI summary, `seed` in the JSON
report); rerun with it to reproduce the data of a failing run. Seeds are `0..=2^53-1`.
Within a seeded run each script draws from its own stream, so two scripts do not generate
the same values, and the same run order gives the same values.

`rigel.faker`: `int(min,max)`, `float`, `bool`, `choice(list)`, `digits(n)`, `string(n)`,
`uuid`, `firstName`, `lastName`, `name`, `username`, `email([domain])`, `phone`, `company`,
`city`, `address`, `word`, `words(n)`, `sentence`, `ip`, `date` (2000-2030, from the seed).

Dates and timestamps (`{{$timestamp}}`, `now()`) come from the clock and are not seeded.

## Isolation

Each run has a short unique id (8 hex chars): `rigel.run.id`, `{{$runId}}`, and
`run_id` in the JSON report. `rigel.run.seed` is the run seed.

Convention for test data so parallel CI runs never collide: put the run id in every
identifier you create.

- Emails: `run-<id>+alice@test.local`. `rigel.run.email("alice")` builds it.
- Names and slugs: `rigel.run.name("tenant")` gives `tenant-<id>`; or write
  `` `order-${rigel.run.id}-1` ``.
- Cleanup: delete by that prefix in teardown, so a crashed run's data is easy to find.

## Flaky tests

Per request, folder or collection (nearest wins, then the CLI default):

```toml
[scripts.retry]
retries = 2        # extra attempts after a failure
delay_ms = 500     # pause between attempts (optional)

[scripts]
tags = ["quarantine"]
```

- A request is retried only when it **failed** (a network/script error or a failed test);
  skipped requests are not retried. Pre-request and test scripts run again on each attempt;
  only the last attempt's tests and console are reported.
- A request that passes after a retry is **flaky**: `attempts` and `flaky` are in its result,
  and `stats.requests_flaky` counts them. A request that never passes keeps failing.
- `quarantine` (on a request, or a folder to cover everything under it): failures are
  reported (`quarantined: true`, `stats.requests_quarantined`) but do not fail the run, do not
  trigger `--bail`, and appear as skipped in JUnit. `--no-quarantine` counts them normally.
- CLI: `--retries N` (default for requests with no policy), `--retry-delay MS`,
  `--no-quarantine`.

### Timing history

`rigel run --history` (automatic once `.rigel/history/` exists) records each request's time
in `.rigel/history/<collection>.json` (last 20 passing samples, runs, flaky and failure
counts). Later runs print `slower than usual` (over 2x the median and 50 ms more, after 3
samples) and `flaky: ... needed a retry in K of N runs`. `.rigel/` gets a `.gitignore`
containing `*`.

## `rigel.otp`

```js
rigel.otp.totp(secret, { digits: 6, period: 30, algorithm: "SHA1", encoding: "base32", timestamp: Date.now() })
rigel.otp.hotp(secret, counter, { digits: 6, algorithm: "SHA1", encoding: "base32" })
```

RFC 6238 / RFC 4226. `secret` is base32 by default (what authenticator apps use; spaces and
padding are ignored); `encoding` can be `"ascii"` or `"hex"`. `algorithm`: `SHA1`, `SHA256`,
`SHA512`. `digits` 1-10. Returns a zero-padded string. `timestamp` is in ms (default: now).

## `rigel.db`: assert on database state

Connections live in the collection's `databases/<name>.toml` (see `rigel db`). One
pooled connection per name is opened on first use and closed when the run ends.

```js
const user = await rigel.db.one("app", "SELECT id, verified FROM users WHERE email = $1", [email]);
const rows = await rigel.db.query("app", "SELECT * FROM orders WHERE user_id = $1", [id], { timeout: 2000 });
const n = await rigel.db.exec("app", "DELETE FROM users WHERE email = $1", [email]);
// NoSQL (mongodb, dynamodb, redis connections):
await rigel.db.find("mongo", "users", { email }, { limit: 1 });
await rigel.db.aggregate("mongo", "orders", [{ $match: { paid: true } }]);
await rigel.db.get("dynamo", "Users", { id: "u1" });
```

`query` returns an array of row objects; `one` returns the single row and fails on zero or
several; `exec` returns rows affected. Rules:

- A connection is read-only unless its file sets `allow_writes = true`; writes through
  `query` are refused the same way.
- In a production run (environment name contains `prod`, or `--production`) writes are
  refused unless the run has `--allow-prod-writes`.
- Untrusted (restricted) collections run no scripts, so `rigel.db` is refused there.
- Statement text is shown in reports (secret values masked); parameters and rows are not.
- In a `kind = "db"` item, pass values through `params` with the driver's placeholder
  (`$1`, `?`, `@P1`), for example `params = ["{{order_id}}"]`. A `{{variable}}` inside an SQL
  statement is refused, because pasting a value into SQL is SQL injection. In a NoSQL
  statement (`SELECT {json}`), each `{{variable}}` is inserted as an escaped JSON string, so a
  value cannot add fields or operators.

## `rigel.messages`: assert on events

```js
await rigel.messages.listen("kafka:user-events");          // buffer from now on (pre-request)
const m = await rigel.messages.waitFor(
  { source: "kafka:user-events",
    match: { json: { path: "$.type", value: "user.verified" }, key: "u1", bodyContains: "x", header: "trace" } },
  { timeout: 5000 });
m.json; m.body; m.key; m.headers;
```

Sources: `kafka:<topic>`, `sqs:<queue url>`, `redis:<stream>` / `redis:stream:<name>` /
`redis:channel:<name>`, `mqtt:<topic filter>`, `amqp:<queue>`, `nats:<subject>`. `rigel.messages.publish` sends to these too (see the testing guide). Connection
settings come from `messaging/<kind>.toml`, or from a named connection
`messaging/<name>.toml` with `kind = "<kind>"` picked with `{ source, connection }` (items set
`connection = "<name>"` in `[message]` / `[kafka]`; `profile` still works). Files hold no
credentials: `password_var = "NAME"` (also `user_var`, `url_var`, `sasl_password_var`, …)
resolves from variables, then the OS keychain for the collection and environment, then
`RIGEL_SECRET_<NAME>` in CI. Literal secrets are rejected; `*_env` keys and passwords in URLs
still load with a warning. `environments = ["dev", "staging"]` limits where a connection
exists (absent: everywhere); `rigel run -e prod` with a connection tagged elsewhere fails with
"connection `x` is not available in environment 'prod' (it exists in dev, staging)".
Publishing in a production environment needs `--allow-prod-publish`. A source opened once
keeps buffering for the rest of the run. On `sqs:` a wait deletes only the matching message;
every other message it received is released at once (visibility 0), so the app's own
consumers still get it. Each receive still raises a message's receive count (SQS has no peek).
`rigel sqs receive`, `rigel pubsub pull` and `rigel servicebus receive` work the same way
(`--keep` / `--no-ack` / `--no-complete` take nothing). The desktop never watches SQS,
Pub/Sub or Service Bus: its **Receive** tab reads N messages once and releases them
(ADR 0024). Format: `docs/decisions/0023-reusable-messaging-and-storage-connections.md`.

## One report

Every request (and hook) in the JSON report carries `steps`: the database queries,
message waits, mail/webhook/SMS waits and DNS/TCP/TLS probes its scripts performed, each
with `kind`, `name`, `target`, `at_ms`, `duration_ms`, `ok` and a short `outcome`. The HTML
report renders them as an "End-to-end timeline" and the JUnit report as `system-out`.
Message bodies, mail contents, rows and parameters are never recorded, and known secret
values are masked. See `examples/e2e-signup`.
