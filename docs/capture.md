# Capture servers: test e-mail, webhooks, SMS and push

End-to-end tests need to see what the app under test *sends*: the sign-up e-mail,
the payment webhook, the one-time SMS code. Rigel ships local fakes for these and
script APIs to wait for them. Nothing is relayed anywhere: mail stays in memory (or
a local file), and every server binds to loopback by default.

To start these together with a fake identity provider (Google, Entra, GitHub, Okta, ...)
and mock APIs as one set per project, use **Test services** (desktop rail) or
`rigel services up`: see [test-services.md](test-services.md).

## Quick start

```sh
# Terminal 1: run the servers and watch what arrives (add --json for JSON lines).
rigel capture serve

# Or let a run manage them: starts the servers, enables rigel.mail/rigel.webhook/rigel.sms,
# stops them when the run ends.
rigel run ./my-collection --capture
```

| Server | Default address | What it does |
|---|---|---|
| SMTP | `127.0.0.1:1025` | Accepts any mail, never relays. EHLO/HELO, MAIL, RCPT, DATA, RSET, NOOP, VRFY, QUIT, `AUTH PLAIN`/`LOGIN` (any credentials). |
| HTTP | `127.0.0.1:8025` | `/hooks/**` webhook catcher; fake Twilio, AWS SNS and FCM v1 endpoints. |

STARTTLS and TLS are **not** supported (the servers speak plain text on loopback). Turn
TLS/STARTTLS off, or set "enable STARTTLS auto" to false, in the app's mail settings.

With `rigel run --capture` these run values are set for the run, so a collection can use
them in URLs, bodies and scripts: `{{rigel_run_id}}`, `{{rigel_smtp_host}}`,
`{{rigel_smtp_port}}`, `{{rigel_http_base}}`.

## Run ids: per-run inboxes

Parallel and repeated runs must not see each other's mail. Every captured item is tagged
with a run id taken from:

* the recipient address: `run-<id>+anything@example.test` (mail),
* the first path segment after `/hooks/`: `/hooks/run-<id>/stripe` (webhooks),
* the `X-Rigel-Run-Id` header (webhooks, SMS/push, and mail),
* for SMS/push, an account SID / project name of the form `run-<id>`.

Use `runOnly: true` in a script filter to see only the current run's items. A good
pattern is to sign up as `run-{{rigel_run_id}}+alice@example.test`.

## Script API

All calls return promises; `await` them inside `rigel.test(name, async () => { ... })`.

```js
rigel.test("welcome mail", async () => {
  const mail = await rigel.mail.waitFor(
    { to: "alice@example.test", subject: "^Welcome", runOnly: true },
    { timeout: 10000 });                     // ms, default 10000
  rigel.expect(mail.subject).to.include("Welcome");
  const code = mail.code("code is (\\d{6})"); // first capture group, or whole match
  rigel.collectionVariables.set("otp", code);
  rigel.expect(mail.otp()).to.eql(code);          // a 4-8 digit code; otp(6) for exactly 6
  rigel.expect(mail.links[0]).to.match(/\/verify\?token=/);
  const verify = mail.link("/verify");          // first link matching, or null
  rigel.expect(mail.attachments[0].filename).to.eql("invoice.pdf");
});

const all = await rigel.mail.list({ runOnly: true });  // oldest first
await rigel.mail.clear({ runOnly: true });             // forget this run's mail

## Sending mail

`rigel.mail.send` (and the Email request kind) send through a project SMTP connection, so a test
can trigger a reply-by-email flow and then `rigel.mail.waitFor` the app's answer:

```toml
# connections/messaging/smtp.toml   (to the capture server: host = "127.0.0.1", port = 1025)
kind = "smtp"
host = "{{smtp_host}}"
port = 587
security = "starttls"          # none | starttls | tls
username = "mailer"
password_var = "SMTP_PASSWORD" # a secret name; never the password
```

```js
const r = await rigel.mail.send({
  to: "support@app.test", subject: "Re: ticket 42", text: "Thanks!",
  headers: { "In-Reply-To": "<42@app.test>" },
});
rigel.expect(r.accepted).to.include("support@app.test");   // also r.messageId, r.reply
```

CR/LF in addresses and headers is refused, attachments are limited to 10 MiB together, and in a
production environment sending asks first (`--allow-prod-publish` for `rigel run`).

const hook = await rigel.webhook.waitFor({ path: "/hooks/run-abc/*", method: "POST" });
rigel.expect(hook.json.status).to.eql("paid");

const sms = await rigel.sms.waitFor({ to: "+15550001111" });
const otp = sms.code();                            // default: first 4-8 digit number
```

Filters (all optional, all must match): mail: `to` (To/Cc/Bcc/envelope, substring,
case-insensitive), `from`, `subject` (regex); webhook: `path` (exact, or prefix when it
ends with `*`), `method`; sms: `to`, `from`; any: `runOnly`, `runId`, `since`/`until`
(epoch ms), `afterId`.

Returned mail: `subject, from, fromName, to[], cc[], bcc[], envelopeFrom, envelopeTo[],
date, text, html, headers{lowercase}, links[], attachments[{filename, contentType, size,
content(base64)}], code(regex?), otp(digits?), link(pattern?)`. Python has the same helpers
(`m.otp()`, `m.link("/verify")`). Webhook: `method, path, query, headers, body, json`.
SMS/push: `provider (twilio|sns|fcm), to, from, body, raw, code(regex?)`.

`waitFor` returns the oldest matching item that exists or arrives within the timeout; it
wakes on arrival (no polling). On timeout it throws, which fails the test cleanly. The
wait uses the `timeout` you pass (up to 5 minutes), even past the script timeout
(`--timeout-script`, default 5000 ms): time spent blocked in an explicit wait does not
count against the script. Without a `timeout` the wait is capped by the script's remaining
time. A running script cannot be cancelled mid-wait; it ends at its timeout.

## SMTP settings for common frameworks

Point the app at the catcher, no auth and no TLS needed.

* **Rails**: `config.action_mailer.smtp_settings = { address: "127.0.0.1", port: 1025, enable_starttls_auto: false }`
* **Django**: `EMAIL_HOST = "127.0.0.1"`, `EMAIL_PORT = 1025`, `EMAIL_USE_TLS = False`
* **Node (nodemailer)**: `nodemailer.createTransport({ host: "127.0.0.1", port: 1025, secure: false, ignoreTLS: true })`
* **Spring Boot**: `spring.mail.host=127.0.0.1`, `spring.mail.port=1025`, `spring.mail.properties.mail.smtp.starttls.enable=false`
* **Laravel**: `MAIL_MAILER=smtp MAIL_HOST=127.0.0.1 MAIL_PORT=1025 MAIL_ENCRYPTION=null`
* **Anything else**: `swaks --server 127.0.0.1:1025 --to run-abc+me@example.test` to try it.

When the app runs in Docker, use the host's address (`host.docker.internal`) and start
the servers with `--smtp 0.0.0.0:1025 --allow-remote`. Binding a non-loopback address
prints a warning: anyone who can reach the port can push items into your store.

## Webhooks

Configure the app's webhook URL as `http://127.0.0.1:8025/hooks/run-<id>/<name>`. Any
method and path under `/hooks/` is recorded (method, path, query, headers, body) and
answered `200 {"ok":true}` unless a route says otherwise:

```sh
rigel capture serve \
  --hook-route 'POST /hooks/run-abc/pay/*=503:200' \   # status 503 after a 200 ms delay
  --hook-route '/hooks/flaky=500'
```

The rule is `[METHOD ]PATH=STATUS[:DELAY_MS]` (a trailing `*` makes PATH a prefix; there
are no other wildcards); the first matching rule wins. Use it to
test the sender's retry behaviour.

## SMS and push

Override the provider's base URL so the SDK talks to `http://127.0.0.1:8025`:

* **Twilio** (`POST /2010-04-01/Accounts/{sid}/Messages.json`, form-encoded `To`, `From`
  or `MessagingServiceSid`, `Body`): point the SDK's API base URL at
  `http://127.0.0.1:8025` (most Twilio SDKs accept a custom base URL; otherwise route
  `api.twilio.com` to the capture server). Returns `201` with a realistic message
  resource (`sid`, `status: "queued"`, ...). Missing `To`/`Body` give Twilio's real
  error codes (21201, 21602). Credentials are accepted and ignored.
* **AWS SNS** (`Action=Publish`, form-encoded, `PhoneNumber`/`TopicArn`/`TargetArn` and
  `Message`): set the SNS endpoint URL to `http://127.0.0.1:8025` (for example
  `AWS_ENDPOINT_URL_SNS`). Returns the `PublishResponse` XML with a `MessageId`.
* **FCM v1** (`POST /v1/projects/{project}/messages:send`, JSON `{"message": {...}}`
  with `token`, `topic` or `condition`): override the FCM base URL. Returns
  `{"name": "projects/{project}/messages/{id}"}`. Authorization headers are accepted
  and ignored.

Other SNS actions and other paths return `404`.

## Faults for retry testing

```sh
rigel capture serve --fail-rcpt '^bounce@' --fail-rcpt-code 550   # permanent RCPT failure
rigel capture serve --fail-rcpt '^slow@' --fail-rcpt-code 451     # temporary RCPT failure
rigel capture serve --tempfail-first 2 --smtp-delay-ms 300        # 451 to the first two messages
```

Messages that fail with `451` are dropped, so a retrying app shows up as a later,
successful capture.

## Limits and persistence

* `--max-items` (default 1000): the oldest items are evicted first.
* `--max-size` (default 10 MiB): SMTP answers `552`, HTTP answers `413`.
* `--persist DIR`: appends every item to `DIR/capture.jsonl` and reloads it on start.

## The Inbox (desktop)

The Capture inbox lists mail, webhooks and SMS as they arrive. Search covers subjects,
addresses, bodies and run ids; the Run chips show one run's inbox. A mail has three
tabs:

* **Plain**: the text part.
* **HTML**: the HTML part, sanitized and shown as text (the app never renders mail).
  **Open preview** writes a sanitized copy (scripts, event handlers, frames, forms and
  non-web links removed) under a strict Content-Security-Policy to the cache folder and
  opens it in your browser. Remote images and CSS stay blocked unless you switch on
  **Load remote images**, so opening a preview does not tell a tracker you read it.
* **Raw**: the message as received.

Attachments are listed with **Save…** (the file name is cleaned of folders and reserved
characters). Links are listed and copied on click, never opened.

## Embedding (for UIs)

`rigel-capture` exposes `CaptureStore::subscribe()`, a broadcast receiver of
`Arc<Item>` for each new item, plus `list(&Filter)`, `clear(&Filter)` and
`wait_for(&Filter, timeout)`. The desktop Inbox window is built on these.
