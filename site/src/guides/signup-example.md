# Worked example: sign-up sends a code

**The story.** A user signs up. The app saves the user, publishes a `user.registered` event,
and emails a six digit code. The user types the code and the account becomes verified.

A test that only checks `POST /signup` returns `202` proves very little. This test follows the
whole flow:

1. `POST /signup` is accepted.
2. The **database** has the user, not yet verified.
3. The **email** arrives and holds a code (Rigel reads it from its mailbox).
4. `POST /verify` with that code works.
5. A **Kafka** event `user.verified` was published.
6. The test user is removed, even if a step failed.

The repository has a runnable version in
[`examples/e2e-signup`](https://github.com/manish59/rigel/tree/main/examples/e2e-signup). The
bigger [ShopKit example](../connecting/shopkit.md) does the same with a real five-service app.

## The project

```text
e2e-signup/
  rigel-project.toml
  rigel.toml                       # collection: a teardown script
  environments/local.toml          # base_url, db_path
  connections/
    databases/app.toml             # the app's database
    messaging/kafka.toml           # the broker
  01-signup.req.toml
  02-verify.req.toml
```

## Point the app at the mailbox

Your app must send its mail to Rigel's mailbox: `127.0.0.1:1025`, no TLS, no login. When you run
with `--capture`, the values are `{{rigel_smtp_host}}` and `{{rigel_smtp_port}}`. See
[the per-framework settings](capture.md#point-your-app-at-them). That is the only change to
your app, and later you point it at the real mail provider with the same environment variables.

## Connections and environment

```toml
# environments/local.toml
name = "local"

[[variables]]
key = "base_url"
value = "http://localhost:8080"

[[variables]]
key = "db_path"
value = "app.db"
```

```toml
# connections/databases/app.toml
kind = "sqlite"
database = "{{db_path}}"
allow_writes = true        # the teardown deletes the test user
```

```toml
# connections/messaging/kafka.toml
kind = "kafka"
brokers = "localhost:9092"
```

## Step 1: sign up

```toml
# 01-signup.req.toml
name = "Sign up"
method = "POST"
url = "{{base_url}}/signup"

[body]
type = "json"
text = '{"email": "run-{{$runId}}+signup@test.local"}'

[scripts.pre_request]
code = '''
// Start buffering the event stream before the app can publish to it.
rigel.test("listening for events", async () => {
  await rigel.messages.listen("kafka:user-events");
});
'''

[scripts.tests]
code = '''
rigel.test("accepted", () => rigel.response.to.have.status(202));

rigel.test("user row exists and is unverified", async () => {
  const user = await rigel.db.one("app",
    "SELECT id, email, verified FROM users WHERE email = ?", [rigel.run.email("signup")]);
  rigel.expect(user.verified).to.equal(0);
});

rigel.test("welcome mail has a code", async () => {
  const mail = await rigel.mail.waitFor(
    { to: rigel.run.email("signup"), subject: "Welcome", runOnly: true },
    { timeout: 5000 });
  rigel.collectionVariables.set("code", mail.code());
});
'''
```

Three things happen in one request: the HTTP status, a database row, and the email. The mail's
code is saved as the run value `code`, for the next step.

## Step 2: verify

```toml
# 02-verify.req.toml
name = "Verify"
method = "POST"
url = "{{base_url}}/verify"

[body]
type = "json"
text = '{"email": "run-{{$runId}}+signup@test.local", "code": "{{code}}"}'

[scripts.tests]
code = '''
rigel.test("verified", () => rigel.response.to.have.status(200));

rigel.test("user.verified event published", async () => {
  const m = await rigel.messages.waitFor(
    { source: "kafka:user-events",
      match: { json: { path: "$.type", value: "user.verified" },
               bodyContains: rigel.run.email("signup") } },
    { timeout: 5000 });
  rigel.expect(m.json.user_id).to.exist;
});
'''
```

## Clean up

```toml
# rigel.toml
name = "e2e-signup"

[scripts.teardown]
code = '''
// Leave no test data behind, even if a request failed.
rigel.test("test user removed", async () => {
  await rigel.db.exec("app", "DELETE FROM users WHERE email = ?", [rigel.run.email("signup")]);
});
'''
```

## Add an SMS

If sign-up also texts a code, add a step. Point your app's Twilio base URL at
`http://127.0.0.1:8025`, then:

```js
rigel.test("the SMS code arrives", async () => {
  const sms = await rigel.sms.waitFor({ to: "+15550001111" }, { timeout: 5000 });
  rigel.collectionVariables.set("sms_code", sms.code());
});
```

## Run it

Start your app with its mail settings pointing at the capture server, then:

```sh
rigel run e2e-signup --capture \
  --env-var base_url=http://localhost:8080 \
  --report-html e2e.html
```

The run starts the mailbox, runs both steps, and stops the mailbox. The HTML report lists, for
every request, each database query, message wait and mail wait with its duration and result.


In the desktop app, the same mail appears in the Capture inbox:


Row data, query parameters, message bodies and secret values are never written to reports.

> The sample scripts call `rigel.run.email("signup")` for an address unique to the run, so repeated
> and parallel runs never read each other's mail.
