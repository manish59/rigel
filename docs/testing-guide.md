# Testing guide: every kind of test Rigel runs

This guide walks through [`examples/showcase`](../examples/showcase), a collection with one
folder per kind of test. Everything runs offline: the integration test
`crates/rigel-cli/tests/showcase.rs` starts a small fake app (and a fake DNS resolver) and runs
the whole collection against it.

```sh
cargo test -p rigel-cli --test showcase          # run it all, offline
```

The sample output below is real: it comes from that run (ports and run ids differ each time).
`SHOWCASE_KEEP=<dir> cargo test -p rigel-cli --test showcase` keeps every report it writes.

The full run (all folders, with capture, hooks and a seed):

```text
                executed  failed
  iterations           1       0
  requests            47       0
  tests              108       0
  flaky (passed after retry): 1, quarantined failures: 5

  total run duration: 4313 ms
  seed: 42 · run id: cfcdb622
  ✓ all passed
```

47 requests and 108 tests across 13 folders; the 5 quarantined failures are on purpose
(see [Resilience](#06-resilience-eventually-retries-quarantine) and
[Reading failures](#99-failures-demo-what-a-failure-looks-like)).

## Which tool for which test

| You want to check | Use | Where it lives |
|---|---|---|
| Status, headers, timing, body, JSON fields | `rigel.test` + `rigel.expect` / `rigel.response.to.*` | `01-basics` |
| The shape of a response | `rigel.response.to.have.jsonSchema(...)` | `02-schema` |
| A multi-step flow (login, create, fetch, delete) | Saved variables + request order | `03-chaining` |
| The same request over many inputs | `-d data.csv` / `-d data.json`, `rigel.iterationData` | `04-data-driven` |
| Setup and cleanup of test data | `[scripts.setup]` / `[scripts.teardown]`, `--before-all` / `--after-all` | `05-hooks-fixtures` |
| Shared or generated test data | `rigel.fixtures`, `rigel.faker`, `--seed`, `rigel.run.id` | `05-hooks-fixtures` |
| Something that becomes true later | `rigel.eventually` | `06-resilience` |
| An unreliable test you cannot fix today | `[scripts.retry]`, tag `quarantine` | `06-resilience` |
| Authentication works, and refuses what it should | Request auth, `rigel.jwt`, `rigel test auth` | `07-auth` |
| What the app *sends out* (mail, webhook, SMS) | `--capture`, `rigel.mail`, `rigel.webhook`, `rigel.sms` | `08-end-to-end` |
| Two-factor codes | `rigel.otp.totp` / `rigel.otp.hotp` | `08-end-to-end` |
| DNS records, open ports, TLS certificates | `rigel.dns`, `rigel.tcp`, `rigel.tls` (or `rigel check ...`) | `09-infrastructure` |
| Database contents | `rigel db query` (scripts get `rigel.db` later) | `10-database` |
| GraphQL, cookies, extra calls, visual output | GraphQL body, `rigel.cookies`, `rigel.sendRequest`, `rigel.visualizer` | `11-graphql-cookies-more` |
| A stand-in server from saved examples | `rigel mock` | `12-mock` |
| What a failing run looks like | `--no-quarantine` on the failures folder | `99-failures-demo` |

## Running the collection

```sh
rigel run examples/showcase --environment local --capture --seed 42 \
  --before-all examples/showcase/scripts/before-all.js \
  --after-all  examples/showcase/scripts/after-all.js \
  -r cli -r html -r junit -r json -r markdown \
  --report-html rigel-report.html --report-junit rigel-report.xml \
  --report-json rigel-report.json --report-markdown rigel-report.md
```

* `--environment local` loads `environments/local.toml` (`base`, credentials, ports). Override a value
  with `--env-var base=http://127.0.0.1:8080`.
* `--capture` starts the SMTP, webhook and SMS capture servers for folder 08.
* `--seed 42` makes fake data reproducible. Every report prints its seed.
* `--trust` (or `RIGEL_TRUST=1`) lets scripts run in a collection you did not create.
  Without it the run is restricted and no script (so no test) executes.
* `--folder 06-resilience` runs one folder or request.

Reports written by that command, and what they are for:

| Flag | Default path | For |
|---|---|---|
| `-r cli` | stdout | people |
| `-r html` / `--report-html` | `rigel-report.html` | one self-contained page: summary, failures, slowest requests, every request |
| `-r junit` / `--report-junit` | `rigel-report.xml` | CI test tabs (JUnit XML) |
| `-r json` / `--report-json` | `rigel-report.json` | scripts and dashboards (`stats`, `results`, `hooks`, `seed`, `run_id`) |
| `-r markdown` / `--report-markdown` | `rigel-report.md` | PR comments and the GitHub step summary |

Exit codes: 0 all passed, 1 requests or tests failed, 2 usage error, 3 network or I/O failure,
4 configuration error (see [cli.md](cli.md)).

---

## 01 Basics: status, headers, time, body, JSON, arrays, types, negatives

**For:** the everyday checks on one response. Files: `01-basics/*.req.toml`.

```js
rigel.test("status is 200", () => rigel.response.to.have.status(200));
rigel.test("content-type is JSON", () =>
  rigel.expect(rigel.response.headers.get("Content-Type")).to.include("application/json"));
rigel.test("request id looks right", () =>
  rigel.expect(rigel.response.headers.get("X-Request-Id")).to.match(/^req-[0-9a-f]{8}$/));
rigel.test("responds within 2 seconds", () => rigel.expect(rigel.response.responseTime).to.be.below(2000));

const body = rigel.response.json();
rigel.test("status field is ok", () => rigel.expect(body.status).to.eql("ok"));
rigel.test("nested field", () => rigel.expect(body).to.have.nested.property("checks.database", "up"));
```

Arrays and types (`03-users`):

```js
rigel.expect(body.users).to.be.an("array").and.have.lengthOf(3);
rigel.expect(u.id).to.be.a("number");   rigel.expect(u.manager).to.be.null;
rigel.expect(body.users.map((u) => u.name)).to.include.members(["Ada", "Grace"]);
rigel.expect(u.role).to.be.oneOf(["admin", "user"]);
```

Negative assertions (`04-not-found`) check what must *not* happen:

```js
rigel.response.to.have.status(404);
rigel.response.to.not.be.success;
rigel.expect(body).to.not.have.property("id");
rigel.expect(body.error).to.not.include("exception");       // no stack traces leaked
rigel.response.to.not.have.header("Set-Cookie");
```

Run: `rigel run examples/showcase -e local --folder 01-basics`

```text
→ 01-basics / 01 Health: status, headers, timing, JSON fields
  GET http://127.0.0.1:49756/health [200 OK, 73 B, 16 ms]
  ✓ status is 200
  ✓ is a success (2xx)
  ✓ content-type is JSON
  ✓ has an X-Request-Id header
  ✓ request id looks right
  ✓ responds within 2 seconds
  ✓ status field is ok
  ✓ version is semver
  ✓ nested field: checks.database is up
```

## 02 Schema: JSON Schema validation

**For:** the whole shape of a response in one assertion (required keys, types, enums, formats,
no extra fields). Ajv, draft-07. File: `02-schema/01-user-schema.req.toml`.

```js
const userSchema = {
  type: "object",
  required: ["id", "name", "role", "email", "active", "tags"],
  additionalProperties: false,
  properties: {
    id: { type: "integer", minimum: 1 },
    role: { enum: ["admin", "user"] },
    tags: { type: "array", items: { type: "string" }, uniqueItems: true },
    manager: { type: ["integer", "null"] },
    // ...
  },
};
rigel.test("body matches the user schema", () => rigel.response.to.have.jsonSchema(userSchema));
rigel.test("chai style", () => rigel.expect(rigel.response.json()).to.have.jsonSchema(userSchema));
```

A violation reads like this (from the failures demo):

```text
✗ id must be a string (it is a number)
  expected response body to satisfy the JSON schema: data.id should be string
```

To check a schema you already have in an OpenAPI file, see `rigel lint` and `rigel docs` in
[cli.md](cli.md).

## 03 Chaining: login, save, reuse

**For:** flows where one response feeds the next request. Requests run in file order (`seq`).

```js
// 01-login: save what later requests need
rigel.environment.set("token", rigel.response.json().token);
// 03-create-order:
rigel.collectionVariables.set("order_id", rigel.response.json().id);
```

Values set by scripts (`rigel.environment.set`, `rigel.collectionVariables.set`,
`rigel.globals.set`) stay in memory only: for the run in the CLI, and in the desktop app
while the collection stays open (switching to another collection or quitting ends them). They are never written to
`environments/*.toml` or any other file, so tokens never end up in git.

Later requests use `{{token}}` and `{{order_id}}` anywhere (URL, headers, body, auth):

```toml
url = "{{base}}/orders/{{order_id}}"
[auth]
type = "bearer"
token = "{{token}}"
```

```text
→ 03-chaining / 01 Login and save the token
  POST http://127.0.0.1:49756/login [200 OK, 214 B, 8 ms]
→ 03-chaining / 03 Create an order, extract its id
  POST http://127.0.0.1:49756/orders [201 Created, 74 B, 4 ms]
→ 03-chaining / 04 Use the extracted id
  GET http://127.0.0.1:49756/orders/ord-1 [200 OK, 43 B, 6 ms]
→ 03-chaining / 05 Clean up (DELETE)
  DELETE http://127.0.0.1:49756/orders/ord-1 [204 No Content, 0 B, 0 ms]
```

Use `rigel.execution.setNextRequest("name")` to branch or loop when order alone is not enough.

## 04 Data-driven: CSV and JSON files

**For:** the same checks over many inputs. Every request in the run executes once per row.
Files: `data/users.csv`, `data/users.json`, `04-data-driven/*.req.toml`.

```csv
id,name,role,missing_id
1,Ada,admin,100
2,Grace,user,200
3,Linus,user,300
```

```js
const row = rigel.info.iteration + 1;
rigel.test(`row ${row}: user is ${rigel.iterationData.get("name")}`, () =>
  rigel.expect(rigel.response.json().name).to.equal(rigel.iterationData.get("name")));
```

Columns are also variables, so the URL is just `{{base}}/users/{{id}}`. The showcase scripts fall
back to defaults when there is no data file, so the plain full run still passes.

```sh
rigel run examples/showcase -e local --folder 04-data-driven -d examples/showcase/data/users.csv
rigel run examples/showcase -e local --folder 04-data-driven -d examples/showcase/data/users.json
# or force a count: -n 10 cycles through the rows
```

```text
→ 04-data-driven / 01 Look up a user per data row (iteration 2)
  GET http://127.0.0.1:49756/users/2 [200 OK, 109 B, 1 ms]
  ✓ row 2: user is Grace
  ✓ row 2: role is user
...
                executed  failed
  iterations           3       0
  requests             6       0
  tests                9       0
```

## 05 Hooks and fixtures: setup, teardown, shared and generated data

**Hooks.** Scripts that run around the requests, for creating and deleting test data:

```
before_all → collection setup
  folder setup → its requests → folder teardown      (per folder, per iteration)
collection teardown → after_all
```

Collection hooks live in `rigel.toml`, folder hooks in `folder.toml` (`[scripts.setup]`,
`[scripts.teardown]`). Run-level hooks are JS files: `--before-all FILE`, `--after-all FILE`.
Teardown and `after_all` always run, even after failures or `--bail`. Variables a setup sets are
visible to its requests and to teardown:

```js
// 05-hooks-fixtures/folder.toml, setup
const tenant = rigel.run.name("tenant");                    // "tenant-<run id>"
rigel.collectionVariables.set("tenant", tenant);
rigel.sendRequest({ method: "POST", url: base + "/tenants", /* ... */ }, (err, res) => {
  rigel.collectionVariables.set("tenant_id", res.json().id);
});
// teardown
rigel.sendRequest({ method: "DELETE", url: base + "/tenants/" + rigel.collectionVariables.get("tenant_id") });
```

The JSON report records every hook (`hooks[]`, with `kind`, `scope`, `ok`), and a failed hook fails
the run. From the real run:

```text
before_all  run                ok
setup       collection         ok
setup       05-hooks-fixtures  ok
teardown    05-hooks-fixtures  ok
setup       07-auth            ok
teardown    collection         ok
after_all   run                ok
```

The Rust test also checks from the app's side that they fired in this order and that the tenant the
setup created was deleted by the teardown.

**Fixtures.** `fixtures/users.json` and `fixtures/plans.csv` are shared test data:

```js
const users = rigel.fixtures.get("users");      // parsed JSON
const plans = rigel.fixtures.get("plans");      // CSV -> [{plan: "free", price: "0", seats: "1"}, ...] (strings)
rigel.fixtures.list();                          // ["plans", "users"]
```

**Seeded fake data and run ids.**

```js
rigel.faker.name();  rigel.faker.email("example.test");  rigel.faker.uuid();  rigel.faker.int(18, 90);
rigel.run.id;                    // 8 hex chars, unique per run
rigel.run.email("alice");        // run-<id>+alice@test.local
rigel.run.name("tenant");        // tenant-<id>
```

`--seed 42` reproduces the same names and emails; run the same folder twice with the same seed and
the data is identical, a different seed gives different data (the Rust test asserts both). Put the run id
in everything you create, so parallel CI runs never collide and a crashed run's leftovers are easy to find.

A pre-request script can rewrite what is sent: `rigel.request.body.update(text)` (or `rigel.request.body.raw = text`)
replaces the body, and `rigel.request.headers.add/upsert/remove` and `rigel.request.url = ...` change headers and URL.
The faker request builds its whole JSON body this way.

## 06 Resilience: eventually, retries, quarantine

**`rigel.eventually`: wait for something that becomes true later** (queues, search indexes, async jobs).
No `sleep` guessing:

```js
rigel.test("job reaches DONE", async () => {
  const url = rigel.variables.replaceIn("{{base}}/jobs/{{job_id}}");
  const result = await rigel.eventually(async (attempt) => {
    const r = await rigel.sendRequest(url);
    rigel.expect(r.json().status).to.equal("DONE");     // throws until true
    return { attempt, body: r.json() };
  }, { timeout: 4000, interval: 100 });
  rigel.expect(result.attempt).to.be.above(1);          // it really had to wait
});
```

If it never becomes true the failure says so:
`rigel.eventually: gave up after N attempts in T ms (timeout X ms). Last error: <message>`.
The wait is capped by `--timeout-script` (default 5000 ms); raise it for long waits.

**Retries and flaky marking.** The app's `/flaky` fails twice, then recovers.

```toml
[scripts.retry]
retries = 2
delay_ms = 50
```

```text
→ 06-resilience / 03 Retries: a flaky endpoint passes on attempt 3 (attempt 3) flaky: passed after retry
  GET http://127.0.0.1:49756/flaky [200 OK, 11 B, 1 ms]
  ✓ eventually succeeds
```

The run stays green, but the request is reported as flaky (`stats.requests_flaky`, and in the summary
line) so instability is visible rather than hidden. `--retries N` sets a default for requests with no policy.

**Quarantine.** A known-broken test that you cannot fix today:

```toml
[scripts]
tags = ["quarantine"]
```

```text
→ 06-resilience / 04 Quarantine: known-broken test does not fail the run quarantined: failure does not fail the run
  GET http://127.0.0.1:49756/broken [500 Internal Server Error, 21 B, 0 ms]
  ✗ works (known bug: currently returns 500)
    expected response to have status 200 but got 500 Internal Server Error
```

The failure is reported (`quarantined: true`) but does not fail the run, trigger `--bail`, or turn the
JUnit result red. `rigel run ... --no-quarantine` counts it like any other failure. Put the tag on a folder
to cover everything under it.

## 07 Auth: schemes, JWT inspection, negative checks

**Schemes** are set per request, folder or collection (`[auth]`): `bearer`, `basic`, `api_key`, `jwt`
(Rigel signs the token), plus digest, OAuth 1/2, AWS SigV4, NTLM, Hawk and more (see `docs/tasks/auth-*.md`).

```toml
[auth]                       # 02-basic
type = "basic"
username = "admin"
password = "s3cret"
```

```toml
[auth]                       # 05-jwt-scheme: Rigel signs a fresh HS256 token per request
type = "jwt"
algorithm = "HS256"
secret = "showcase-secret"
payload = '{"sub":"showcase-client","scope":"read"}'
```

**`rigel.jwt`** decodes a token (it does not verify the signature) so you can assert on claims and expiry:

```js
const token = rigel.environment.get("token");
rigel.expect(rigel.jwt.decode(token).header.alg).to.equal("HS256");
const c = rigel.jwt.claims(token);                       // { sub: "1", role: "admin", iss: "showcase-app", ... }
rigel.expect(rigel.jwt.isExpired(token)).to.be.false;
rigel.expect(rigel.jwt.expiresIn(token)).to.be.within(3000, 3600);   // seconds left
```

**Negative checks by hand** (`06`, `07`, `08`): no credentials, a garbage token, an expired token are
each refused with `401`, and the response must not leak user data.

**Generated negative tests: `rigel test auth`.** Rigel replays your authenticated requests without
credentials, with a malformed token, with an expired JWT, with a token lacking the scope, and with
another user's credentials (IDOR), and expects each to be refused:

```sh
rigel test auth examples/showcase --as local --folder 07-auth/01-bearer.req.toml \
  --wrong-scope-token <a valid token without the scope> --other <second-user-env>
```

```text
→ 07 Auth / 01 Bearer token [no_credentials]
  GET {{base}}/me [401 Unauthorized, 24 B, 107 ms]
  ✓ no_credentials refused (401/403/404)
→ 07 Auth / 01 Bearer token [malformed_token]
  GET {{base}}/me [401 Unauthorized, 24 B, 3 ms]
  ✓ malformed_token refused (401/403/404)
→ 07 Auth / 01 Bearer token [expired_jwt]
  skipped          (the token is not a JWT, so an expired variant cannot be derived)
```

Like `rigel run`, it honours workspace trust (an untrusted collection runs without its own
proxy, TLS overrides and `[hosts]` aliases; `--trust` trusts it once) and the agent policy
(`--policy`, `RIGEL_POLICY`, `--trust-policy-files`).

Variants that need input you did not give (`--other` for IDOR, a JWT for `expired_jwt`) are skipped, not
silently passed. A variant that the app *accepts* fails the run. It writes the same reports
(`--report-html`, `--report-junit`, ...) with the `rigel-auth-report.*` defaults.

## 08 End-to-end capture: mail, webhooks, SMS, one-time codes

**For:** what the app under test sends *out*. `rigel run --capture` starts local SMTP (mail), HTTP
(webhooks, fake Twilio/SNS/FCM) servers on loopback, sets `{{rigel_run_id}}`, `{{rigel_smtp_host}}`,
`{{rigel_smtp_port}}`, `{{rigel_http_base}}`, and stops them at the end. Nothing is relayed.
Details and framework settings: [capture.md](capture.md).

The request is a sign-up. The app answers `202` and then, in the background, sends a welcome mail
(SMTP), a webhook to a billing service and an SMS (Twilio-style). The request body tells the app where
the capture servers are, using the variables above:

```json
{ "email": "run-{{rigel_run_id}}+alice@example.test", "phone": "+15550001111",
  "smtp_host": "{{rigel_smtp_host}}", "smtp_port": {{rigel_smtp_port}}, "http_base": "{{rigel_http_base}}" }
```

```js
rigel.test("welcome mail arrives with a 6-digit code", async () => {
  const mail = await rigel.mail.waitFor(
    { to: `run-${runId}+alice@example.test`, subject: "^Welcome", runOnly: true }, { timeout: 4000 });
  rigel.expect(mail.links[0]).to.match(/\/verify\?token=/);
  const code = mail.code("code is (\\d{6})");          // first capture group
  rigel.collectionVariables.set("mail_code", code);       // the next request submits it
});
rigel.test("billing webhook is delivered", async () => {
  const hook = await rigel.webhook.waitFor({ path: `/hooks/run-${runId}/signup`, method: "POST" });
  rigel.expect(hook.json.event).to.equal("user.signed_up");
});
rigel.test("SMS code is sent", async () => {
  const sms = await rigel.sms.waitFor({ to: "+15550001111" });
  rigel.expect(sms.provider).to.equal("twilio");
  rigel.expect(sms.code()).to.match(/^\d{6}$/);           // first 4-8 digit number
});
```

`waitFor` wakes when the item arrives (no polling) and throws on timeout, which fails only that test.
Run ids keep parallel runs apart: use `run-<id>+name@...` recipients and `/hooks/run-<id>/...` paths with
`runOnly: true`.

```text
→ 08 End-to-end capture / 01 Sign up: the app sends mail, a webhook and an SMS
  POST http://127.0.0.1:49756/signup [202 Accepted, 20 B, 8 ms]
  ✓ signup accepted
  ✓ welcome mail arrives with a 6-digit code
  ✓ billing webhook is delivered
  ✓ SMS code is sent

→ 08 End-to-end capture / 02 Use the code from the captured mail
  POST http://127.0.0.1:49756/verify [200 OK, 17 B, 3 ms]
  ✓ the emailed code verifies the account
```

**`rigel.otp`** computes the codes authenticator apps show, so a test can pass 2FA. The showcase checks
the published RFC vectors (RFC 6238 and RFC 4226) so it needs no server:

```js
rigel.otp.totp("12345678901234567890", { encoding: "ascii", digits: 8, timestamp: 59000 });  // "94287082"
rigel.otp.hotp("12345678901234567890", 0, { encoding: "ascii" });                             // "755224"
rigel.otp.totp("JBSWY3DPEHPK3PXP");    // base32 secret from the QR code, the code for "now"
```

## 09 Infrastructure: DNS, TCP, TLS

**For:** checks outside HTTP. They honour the run's network policy like requests do.

```js
const r = await rigel.dns.resolve("api.example.test", "A", { resolver: "127.0.0.1:5353" });
rigel.expect(r.records.map((x) => x.data)).to.have.members(["192.0.2.7", "192.0.2.8"]);
rigel.expect(r.min_ttl).to.be.at.least(60);
(await rigel.dns.resolve("nope.example.test", "A", { resolver })).status;   // "nxdomain"

const t = await rigel.tcp.check("127.0.0.1", 8080, { timeout: 2000 });
rigel.expect(t.open).to.be.true;  rigel.expect(t.connect_ms).to.be.below(1000);
// a closed port is a result ({ open: false, status: "closed" }), not an error

const cert = await rigel.tls.inspect("example.com", 443);        // against a real host
rigel.expect(cert.days_left).to.be.above(14);  rigel.expect(cert.trusted).to.be.true;
```

The showcase runs against a tiny local resolver and the fake app's port. It has no TLS server (it must
run offline), so the TLS test asserts that inspecting a plain-HTTP port fails; point it at a real host
to check certificates. The same probes exist as commands:

```sh
rigel check dns api.example.com --type A --expect 192.0.2.7 --min-ttl 60
rigel check tcp 127.0.0.1 8080 --expect open --max-ms 200
rigel check tls example.com 443 --min-days 14
rigel check http https://example.com/health --status 200 --contains ok
```

(`rigel check tcp 127.0.0.1 1 --expect closed` prints `127.0.0.1:1 closed (10.6 ms)`.)

## 10 Database

`rigel db` runs SQL against the connections in `databases/`. The showcase has `databases/local.toml`
(SQLite, read-only by default; `{{db_file}}` comes from the environment), `db/schema.sql` and `db/seed.sql`.
`10-database/01` checks over HTTP that the API serves the seeded rows; the Rust test also queries the
file with `rigel db` and compares.

```sh
# Create and seed (writes need --allow-writes; a file may hold many statements, run one by one, each checked by the read-only guard; --all-results prints every result, default is the last)
rigel db query examples/showcase local -e local --env-var db_file=./showcase.db --file examples/showcase/db/schema.sql --allow-writes
rigel db query examples/showcase local -e local --env-var db_file=./showcase.db --file examples/showcase/db/seed.sql   --allow-writes

rigel db list examples/showcase
rigel db query examples/showcase local -e local --env-var db_file=./showcase.db --sql "SELECT id, name, role FROM users ORDER BY id"
rigel db schema examples/showcase local -e local --env-var db_file=./showcase.db
```

```text
local	sqlite	{{db_file}}	read-only

id | name  | role
---+-------+------
1  | Ada   | admin
2  | Grace | user
3  | Linus | user
(3 rows, 2 ms)

schema main
  table users
    id [pk] INTEGER
    name TEXT not null
    role TEXT not null
```

See [Testing with databases](#testing-with-databases) for how to use this in tests today.

## 11 GraphQL, cookies, sendRequest, visualizer

* **GraphQL:** `[body] type = "graphql"` with `query` and `variables`; assert on `data` and `errors`
  (GraphQL answers `200` even for errors, so check the body).
* **Cookies:** one cookie jar is shared by every request in a run, like a browser session. `rigel.cookies.get/has/toObject`
  read it, `rigel.cookies.jar()` edits it. Request 03 receives `Set-Cookie`, request 04 proves it was sent back.
* **`rigel.sendRequest`:** extra calls from a script, with `await` or a callback; counts toward the per-script send limit.
* **`rigel.visualizer.set(template, data)`:** renders an HTML view of the result in the app and the HTML report.

```js
const res = await rigel.sendRequest({ method: "POST", url: base + "/echo",
  header: { "Content-Type": "application/json" }, body: { mode: "raw", raw: JSON.stringify({ ping: "pong" }) } });
rigel.visualizer.set("<table>{{#each users}}<tr><td>{{id}}</td><td>{{name}}</td></tr>{{/each}}</table>", { users });
```

## 12 Mock: saved examples as a server

A request can carry saved `[[examples]]` (status, headers, body, optional query/header matching and delay).
`rigel mock` serves them:

```sh
rigel mock examples/showcase --port 4010
rigel run examples/showcase --folder 12-mock --env-var base=http://127.0.0.1:4010
```

The Rust test starts the mock on a free port and runs the folder against it; the same request also passes
against the real app, which makes the saved example a contract check.

### Verify what the mock received, and make it misbehave

`rigel run <collection> --mock <dir>` serves the saved examples of `<dir>` on loopback for the duration of the
run (global `rigel_mock_base`) and enables `rigel.mock`:

```js
await rigel.mock.verify({ method: "POST", path: "/orders", bodyContains: "sku-42", times: 1 });
await rigel.mock.verify({ method: "DELETE", path: "/orders/*", never: true });      // never called
await rigel.mock.verifyInOrder([{ path: "/login" }, { path: "/orders" }]);          // in this order
const calls = await rigel.mock.calls({ method: "POST" });                            // what it received
await rigel.mock.fault({ kind: "status", status: 503, path: "/orders", times: 2 });  // inject a fault
await rigel.mock.clearFaults();
```

A failed `verify` names the expected and actual counts and lists the calls received. Expectations take
`method`, `path` (`:param`, `*`, trailing `*`), `query`, `headers`, `bodyContains` and one of `times`, `atLeast`,
`atMost`, `never` (default: at least once). Faults: `latency` (`ms`), `status`, `drop` (the connection is cut),
`slow` (the body arrives in small chunks, `ms` apart) and `garbage` (a body that is not valid for any content type).
`rigel run --mock-fault 'GET /orders=status:503@2'` and `rigel mock --fault ... --log` set faults from the
command line (`@N` limits a fault to the first N matching requests).

### Mock from an OpenAPI spec

Importing a spec turns every documented response into a saved example: the spec's `example` / `examples`
(including `$ref`s to `components/examples`), else a body generated from the schema (deterministic;
`readOnly` fields kept, `writeOnly` dropped). `rigel mock --spec` serves a spec directly, at its paths (the
server's base path is not part of the route):

```sh
rigel mock --spec openapi.yaml --port 4010             # spec examples or schema-generated bodies
rigel mock --spec openapi.yaml --validate              # bad requests get 400 application/problem+json
curl -H 'Prefer: code=404' http://127.0.0.1:4010/pets/1         # pick a documented status
curl -H 'Prefer: example=200 empty' http://127.0.0.1:4010/pets  # pick a named example
```

When several examples match, a 2xx one wins, then the first declared. `--validate` checks required query
and header parameters, parameter schemas, a required body and the JSON body schema; requests for paths the
spec does not describe get the usual `404` hint. In the desktop app: Mock servers > Open spec, then the
Validate switch.

### Mock from any file

```sh
rigel mock --from openapi.yaml          # also: Postman v2.0/v2.1 .json, .har, a collection folder
rigel mock --from api.postman.json --port 4010
curl -H 'x-rigel-example: not found' http://127.0.0.1:4010/pets   # pick an example by name
```

The format is detected. Postman saved responses and HAR responses become examples (HAR credential
headers such as `Set-Cookie` are dropped); requests with no saved response answer a generated `200` (empty
body, or the request's JSON body for POST/PUT/PATCH) and are listed on start, followed by the route table
on stdout. `:id`, `{id}` and `{{var}}` path segments match any value. In the desktop app: Mock servers >
Mock from file… starts the server at once.

### Record examples from the real API

```sh
RIGEL_SECRET_TOKEN=... rigel mock record examples/shop -e staging   # one pass against the real API
rigel mock examples/shop                                            # serve the recordings offline
```

Each response is saved as a `Recorded <status>` example on its request file (re-recording replaces it). The
recording never holds credentials: `Authorization`, `Cookie` and `Set-Cookie` are dropped, other credential
headers keep their name with `[REDACTED]`, values of secret variables and of credential headers sent on the
wire are masked wherever they appear, and anything the secret scanner flags becomes `[REDACTED]`. Binary
bodies are not recorded (a warning names the request). `--dry-run` shows what would be saved; `--folder`
limits the pass. In the desktop app: Mock servers > pick the environment > Record.

## 13 Regression: what changed since the last good run?

Assertions check what you thought of. A baseline catches the rest: every stored run keeps each
response (status, headers, body, secrets masked), so two runs can be compared field by field.

```sh
rigel run --config runs/smoke.run.toml          # stores the run, responses included
rigel runs baseline latest                      # pin it as the known-good run of "smoke"
# ... change the app ...
rigel run --config runs/smoke.run.toml --against-baseline
echo $?   # 1 when a response differs beyond runs/diff.toml
rigel runs diff baseline latest                 # what changed, path by path
```

```text
users/list.req.toml  GET  2 change(s)  (41 ms -> 44 ms)
  status 200 -> 206
  ~ $.items[id=42].email: "ada@example.com" -> null
```

Fields that legitimately change on every run (timestamps, generated ids) go in `runs/diff.toml`:

```toml
ignore = ["$.createdAt", "$..requestId"]
[requests."users/list"]
ignore = ["$.items[*].lastSeen"]
```

Volatile headers (`Date`, `X-Request-Id`, `traceparent`, `Set-Cookie` values, ...) are skipped
already. Arrays whose elements carry a unique `id` are matched by it, so a reordered list is not a
change. See [cli.md](cli.md#stored-responses-run-diff-and-baselines) for caps and modes.

## 99 Failures demo: what a failure looks like

The folder `99-failures-demo` fails on purpose (wrong status, wrong field, missing key, schema violation,
an error thrown inside a test). It is tagged `quarantine`, so a normal run reports it but stays green.
To see it as a real failure:

```sh
rigel run examples/showcase -e local --folder 99-failures-demo --no-quarantine \
  --report-html failures.html --report-junit failures.xml
echo $?   # 1
```

```text
→ 99 Failures demo / 01 Wrong status code
  GET http://127.0.0.1:49756/health [200 OK, 73 B, 13 ms]
  ✗ expects 201 but the app answers 200
    expected response to have status 201 but got 200 OK
  ✓ this one passes

→ 99 Failures demo / 02 Wrong JSON field and a missing key
  GET http://127.0.0.1:49756/users/1 [200 OK, 119 B, 3 ms]
  ✗ name is Grace (it is Ada)
    expected "Ada" to equal "Grace"
  ✗ has a phone field (it does not)
    expected {"id":1,"name":"Ada",...} to have property "phone"

→ 99 Failures demo / 04 Error thrown inside a test
  ✗ throws inside the test
    undefinedFunction is not defined

                executed  failed
  iterations           1       0
  requests             4       0
  tests                6       5

  seed: 757266799 · run id: 5ca79f3a
  ✗ failures
```

JUnit (`failures.xml`) carries each failure:

```xml
<testsuites name="rigel: Rigel Showcase" tests="6" skipped="0" failures="5" errors="0" time="0.859">
  <testsuite name="99 Failures demo / 01 Wrong status code" tests="2" failures="1">
    <testcase name="expects 201 but the app answers 200" classname="99 Failures demo / 01 Wrong status code">
      <failure message="expected response to have status 201 but got 200 OK"/>
    </testcase>
```

The HTML report lists a summary, the failures with their messages, the slowest requests and every
request grouped by iteration, with a failures-only filter. The markdown report has a collapsible entry per
failed request for PR comments. Reports from the full run: `rigel-report.html`, `rigel-report.xml`,
`rigel-report.json`, `rigel-report.md` (the paths you gave, or those defaults).

---

## Testing with databases

Your app writes to a database; a good end-to-end test checks the row, not only the response. Today:

**1. `rigel db` from the shell or CI.** It is read-only unless the connection file says
`allow_writes = true` or you pass `--allow-writes`; `--production` asks for confirmation on writes. Secrets
(passwords, URLs) come from `password_var` / `url_var`, never from the file: a secret variable,
the keychain, or the `RIGEL_SECRET_<NAME>` environment variable (a bare `<NAME>` is not read). Supported kinds include
SQLite, PostgreSQL, MySQL (MariaDB) and SQL Server.

**2. `--json` for any language.** Every `rigel db` command prints one JSON envelope on stdout
(`data.columns`, `data.rows`, `data.truncated`) and uses the documented exit codes, so any test framework
can call it as a subprocess and parse the rows. Bind parameters with `--param` instead of building SQL strings:

```sh
rigel --json db query examples/showcase local -e local --env-var db_file=./showcase.db \
  --sql "SELECT id, name FROM users WHERE role = ?" --param admin
```

```json
{
  "schema": 1, "command": "db", "ok": true, "exit_code": 0,
  "data": {
    "columns": [{ "name": "id", "type_name": "INTEGER" }, { "name": "name", "type_name": "TEXT" }],
    "rows": [{ "id": 1, "name": "Ada" }],
    "truncated": false, "elapsed_ms": 33
  },
  "warnings": [], "error": null
}
```

Python with pytest (this helper was run against the showcase database):

```python
import json, subprocess

def rigel_query(sql, *params):
    cmd = ["rigel", "--json", "db", "query", "examples/showcase", "local",
           "-e", "local", "--env-var", "db_file=./showcase.db", "--sql", sql]
    for p in params:
        cmd += ["--param", str(p)]
    out = subprocess.run(cmd, capture_output=True, text=True, check=True).stdout
    return json.loads(out)["data"]["rows"]

def test_signup_created_the_admin_row():
    rows = rigel_query("SELECT name FROM users WHERE role = ?", "admin")
    assert [r["name"] for r in rows] == ["Ada"]
```

The same works from a Rust `std::process::Command` (this is what `showcase.rs` does), Node `execFile`, Go
`exec.Command`, or a shell script in CI between `rigel run` steps (seed with `rigel db query --file`, run the
collection, assert with `rigel db query --sql`).

**3. Around a run.** Seed before and verify after in one pipeline:

```sh
rigel db query ./c local --file db/schema.sql --allow-writes
rigel db query ./c local --file db/seed.sql   --allow-writes
rigel run ./c -e local --capture -r junit
rigel --json db query ./c local --sql "SELECT count(*) AS n FROM orders" | jq -e '.data.rows[0].n == 1'
```

**Upcoming (not available yet).**

* `rigel.db` inside scripts (query the database from a test or a hook, for example to assert the row a request
  created, or to clean up in a teardown). Another lane is building it; the showcase does not use it.
* Code-first tests: the same engine driven from a test file in your language instead of TOML, so a database
  assertion sits next to the request that caused it.

Until then, keep database assertions in the shell or CI step (as above) or in your language's test runner
through `--json`, and keep request assertions in the collection.

## Testing with message brokers: publish, then wait

`rigel.messages` is two-way. `waitFor` and `listen` read what the app emits; `publish` sends the event
that starts a flow, so a test can drive an event-driven app without a helper service.
`examples/e2e-orders` does the whole loop against Kafka: publish `order.created`, poll the API until
the order appears, then wait for `order.processed`.

```js
await rigel.messages.listen("kafka:order-events");               // buffer first
const receipt = await rigel.messages.publish({
  source: "kafka:orders",            // kind:target, same as waitFor
  key: "ord-1",
  value: { type: "order.created", order_id: "ord-1", total: 42 },   // string, or JSON-encoded
  headers: { "x-test-run": rigel.run.id },
  // partition: 0,
  // schema: { subject: "orders-value" },   // Schema Registry wire format (or { id: 7 })
});
// Kafka receipt: { partition, offset }
await rigel.eventually(async () => { /* GET /orders/ord-1 must be 200 */ });
await rigel.messages.waitFor({ source: "kafka:order-events", match: { json: { path: "$.type", value: "order.processed" } } });
```

What each source accepts. Connection settings come from `messaging/<kind>.toml` or a named
connection (`messaging/<name>.toml` with `kind = "amqp"`, picked with `connection: "<name>"`);
secrets are named with `*_var` keys (variables, OS keychain, `RIGEL_SECRET_<NAME>`), never
written in the file. For example:

```toml
# messaging/orders-rabbit.toml (safe to commit)
kind = "amqp"
environments = ["dev", "staging"]   # absent: every environment
url = "amqp://app@{{rabbit_host}}:5672"
password_var = "ORDERS_RABBIT_PASSWORD"
```

Kafka connections live in the same folder (`kind = "kafka"`, `brokers`, `sasl_mechanism`,
`sasl_username`, `sasl_password_var`, or the nested `[sasl]`/`[tls]`/`[registry]` tables);
`kafka/<name>.kafka.toml` still loads with a one-line deprecation warning.

| Source | Sends | Receipt | Extra options |
|---|---|---|---|
| `kafka:<topic>` | produce | `{partition, offset}` | `key`, `headers`, `partition`, `schema: {subject\|id, message?}` (the profile needs `[registry]`) |
| `sqs:<queue url>` | SendMessage | `{id}` | `headers` as message attributes, `delaySeconds`, `groupId`, `dedupId` |
| `sns:<topic arn>` | Publish | `{id}` | `headers` as attributes, `subject`, `groupId`, `dedupId` |
| `redis:channel:<name>` | PUBLISH | `{receivers}` | |
| `redis:stream:<name>` | XADD (an object becomes the fields, anything else one `body` field) | `{id}` | |
| `mqtt:<topic>` | publish | `{ok}` | `qos` (default 1), `retain` |
| `amqp:<queue>` | basic.publish | `{ok}` | `exchange`, `contentType`, `correlationId`, `messageId`, `headers` |
| `nats:<subject>` | publish | `{ok}` | `headers`, `reply` |
| `pubsub:<topic>` | publish (profile: `project`, optional `token_env`, `endpoint`) | `{id}` | `headers` as attributes, `orderingKey` |
| `servicebus:<queue or topic>` | send (profile: `connection_string_env`) | `{ok}` | `contentType`, `messageId`, `sessionId`, `subject`, `headers` as properties |

`pubsub` and `servicebus` can publish but not yet be waited on. Strings go out as written; anything
else is JSON-encoded.

Publishing is a side effect, so it is guarded:

* Untrusted (restricted) collections run no scripts, so nothing is published; the hub refuses too.
* Set `allow_publish = false` in a profile (for example one that points at a shared cluster) and tests
  cannot publish through it.
* Every broker host is checked against the policy deny list (`rigel policy`) before connecting;
  credentials in URLs are stripped from the check and from errors.
* Each publish is a `messages publish` step in the end-to-end timeline with its source and the
  receipt; payloads, keys, headers and secret values are never written to reports.

* In a production environment (red, or a name containing "prod" but not "preprod"/"non-prod"),
  publishing needs `--allow-prod-publish`; the desktop asks you to type the environment's name.

`rigel test` (code-first) and `rigel send` on a request file wire `rigel.db` and `rigel.messages` the same way
as `rigel run`, and take `--production` / `--allow-prod-writes` / `--allow-prod-publish`.

To try the example without a broker, the test suite swaps the two Kafka sources for in-process ones
(`cargo test -p rigel-cli orders_example`). Kafka publishing against a real broker runs with
`RIGEL_TEST_KAFKA=host:9092 cargo test -p rigel-cli kafka_publish_against`.

## Where to go next

* [cli.md](cli.md): exit codes, `--json`, trust, reporters, lint, docs.
* [testing.md](testing.md): hooks, `rigel.eventually`, fixtures, seeds, retries and OTP in detail.
* [capture.md](capture.md): the mail, webhook and SMS capture servers.
* [TESTING_STRATEGY.md](TESTING_STRATEGY.md): how Rigel itself is tested.
