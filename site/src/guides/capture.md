# Capture mail, SMS and webhooks

End-to-end tests must see what the app **sends out**: the sign-up email, the one-time SMS code,
the payment webhook. Rigel ships local fakes for these and script calls that wait for them.

> Nothing is relayed anywhere. Mail stays in memory (or a local file), and every capture server
> binds to loopback (`127.0.0.1`) by default.

| Server | Default address | What it does |
|---|---|---|
| **Mailbox (SMTP)** | `127.0.0.1:1025` | Accepts any mail and never relays it. EHLO/HELO, MAIL, RCPT, DATA, RSET, NOOP, VRFY, QUIT, and `AUTH PLAIN` / `LOGIN` with any credentials |
| **HTTP** | `127.0.0.1:8025` | A webhook catcher at `/hooks/**`, plus fake Twilio, AWS SNS and FCM v1 endpoints |

STARTTLS and TLS are **not** supported: the servers speak plain text on loopback. Turn TLS or
STARTTLS off in your app's mail settings.

## Start the servers

**Desktop.** Open **Test services** (command palette) and switch on Mail, SMS and Webhooks,
then **Start**. Each service shows its address and the variables to put in your app, each with a
Copy button. See [Fake services](test-services.md).

![The Test services panel with Mail, SMS and Webhooks switched on and the address of each](../images/test-services-panel.png)

**CLI, to watch what arrives:**

```sh
rigel capture serve            # add --json for JSON lines
```

**CLI, let a run manage them:**

```sh
rigel run . --capture
```

This starts the servers, turns on `pm.mail`, `pm.webhook` and `pm.sms`, and stops them when the
run ends. These values are set for the run: `{{rigel_run_id}}`, `{{rigel_smtp_host}}`,
`{{rigel_smtp_port}}` and `{{rigel_http_base}}`.

## Point your app at them

| Framework | Setting |
|---|---|
| Rails | `config.action_mailer.smtp_settings = { address: "127.0.0.1", port: 1025, enable_starttls_auto: false }` |
| Django | `EMAIL_HOST = "127.0.0.1"`, `EMAIL_PORT = 1025`, `EMAIL_USE_TLS = False` |
| Node (nodemailer) | `nodemailer.createTransport({ host: "127.0.0.1", port: 1025, secure: false, ignoreTLS: true })` |
| Spring Boot | `spring.mail.host=127.0.0.1`, `spring.mail.port=1025`, `spring.mail.properties.mail.smtp.starttls.enable=false` |
| Laravel | `MAIL_MAILER=smtp MAIL_HOST=127.0.0.1 MAIL_PORT=1025 MAIL_ENCRYPTION=null` |
| Anything else | `swaks --server 127.0.0.1:1025 --to run-abc+me@example.test` |

When your app runs in Docker, use `host.docker.internal` as the host, and start the servers with
`--smtp 0.0.0.0:1025 --allow-remote`. Binding a non-loopback address prints a warning: anyone who
can reach the port can push items into your store.

## The mailbox

Every mail your app sends lands in the **Capture inbox** (rail, **More**, **Capture inbox**, or
⌥⌘M on macOS).

![The Capture inbox listing mail, with a verification email open and its Plain, HTML and Raw tabs](../images/capture-inbox-mail.png)

- Search covers subjects, addresses, bodies and run ids. The **Run** chips show one run's inbox.
- A mail has three tabs: **Plain** (the text part), **HTML** (sanitized, shown as text: the app
  never renders mail) and **Raw** (the message as received).
- **Open preview** writes a sanitized copy to the cache folder and opens it in your browser.
  Remote images and CSS stay blocked unless you switch on **Load remote images**.
- Attachments are listed with **Save…**. Links are listed and copied on click, never opened.

### Read mail from a test

```js
pm.test("welcome mail", async () => {
  const mail = await pm.mail.waitFor(
    { to: "alice@example.test", subject: "^Welcome", runOnly: true },
    { timeout: 10000 });                       // ms; default 10000
  pm.expect(mail.subject).to.include("Welcome");
  const code = mail.code("code is (\\d{6})");   // first capture group, or the whole match
  pm.expect(mail.otp()).to.eql(code);           // a 4-8 digit code; otp(6) for exactly 6
  pm.expect(mail.links[0]).to.match(/\/verify\?token=/);
  const verify = mail.link("/verify");           // first matching link, or null
});

const all = await pm.mail.list({ runOnly: true });   // oldest first
await pm.mail.clear({ runOnly: true });
```

`waitFor` returns the oldest matching item that exists or arrives within the timeout. It wakes
the moment mail arrives (no polling). On timeout it throws, which fails the test.

A mail has `subject`, `from`, `to[]`, `cc[]`, `text`, `html`, `headers`, `links[]` and
`attachments[]`, plus the helpers `code()`, `otp()` and `link()`. Python has the same helpers
(`m.otp()`, `m.link("/verify")`).

## SMS and push

Override the provider's base URL so the SDK talks to `http://127.0.0.1:8025`:

- **Twilio** (`POST /2010-04-01/Accounts/{sid}/Messages.json`): point the SDK's API base URL at
  the capture server. It returns `201` with a realistic message resource. Credentials are
  accepted and ignored.
- **AWS SNS** (`Action=Publish`): set the SNS endpoint URL, for example `AWS_ENDPOINT_URL_SNS`.
- **FCM v1** (`POST /v1/projects/{project}/messages:send`): override the FCM base URL.

![The Capture inbox on the SMS tab: a Twilio message with a one-time code](../images/capture-inbox-sms.png)

```js
const sms = await pm.sms.waitFor({ to: "+15550001111" });
const otp = sms.code();          // default: the first 4-8 digit number
```

An SMS or push item has `provider` (`twilio`, `sns` or `fcm`), `to`, `from`, `body` and `raw`.

## Webhooks

Set your app's webhook URL to `http://127.0.0.1:8025/hooks/run-<id>/<name>`. Any method and path
under `/hooks/` is recorded and answered `200 {"ok":true}`.

```js
const hook = await pm.webhook.waitFor({ path: "/hooks/run-abc/*", method: "POST" });
pm.expect(hook.json.status).to.eql("paid");
```

To test the **sender's retry behaviour**, make the catcher fail on purpose:

```sh
rigel capture serve \
  --hook-route 'POST /hooks/run-abc/pay/*=503:200' \
  --hook-route '/hooks/flaky=500'
```

The rule is `[METHOD ]PATH=STATUS[:DELAY_MS]`; the first matching rule wins.

## Run ids: a separate inbox for each run

Parallel and repeated runs must not see each other's mail. Every captured item carries a run id,
taken from:

- the recipient address: `run-<id>+anything@example.test` (mail),
- the first path segment after `/hooks/`: `/hooks/run-<id>/stripe` (webhooks),
- the `X-Rigel-Run-Id` header,
- for SMS and push, an account SID or project name like `run-<id>`.

Use `runOnly: true` in a filter to see only the current run's items. A good habit is to sign up
as `run-{{rigel_run_id}}+alice@example.test`, or use `pm.run.email("alice")`.

## Make the mail server misbehave

```sh
rigel capture serve --fail-rcpt '^bounce@' --fail-rcpt-code 550   # permanent failure
rigel capture serve --tempfail-first 2 --smtp-delay-ms 300        # 451 to the first two messages
```

A retrying app then shows up as a later, successful capture.

## Limits

`--max-items` (default 1000, oldest evicted first), `--max-size` (default 10 MiB per item), and
`--persist DIR` to keep items in `DIR/capture.jsonl` across restarts.

Next: the [worked example](signup-example.md).
