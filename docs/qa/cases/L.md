# QA cases L — Inbox, mock, proxy, network checks, storage, logs and traces

Tests live in `apps/rigel-desktop/src/e2e_tests/qa_inbox.rs` and `qa_traffic.rs`. Everything
runs on loopback with raw SMTP and HTTP clients and `rigel_testkit::fixture::Fixture`, so the
tests always run. Ports come from `closed_port()`.

**Test data:** the test mail reads "Your code is 482913" and links to
`https://app.test/confirm?t=qa1`. The Twilio-style SMS is a form `POST` to
`/2010-04-01/Accounts/AC1/Messages.json`.

Screenshots will go in `docs/qa/screenshots/L/` (pending the `--qa` harness).

| ID | Preconditions | Steps | Expected | Screenshots |
|---|---|---|---|---|
| L1.1 | Inbox open | Type the SMTP and HTTP ports, click Start | Status "Listening…" | `L1.1-listening` |
| L1.2 | L1.1 | Send a mail, a webhook POST and a Twilio SMS | Three rows appear | `L1.2-three-items` |
| L1.3 | L1.2 | Click the All, Mail, Webhooks and SMS chips | The list shows 3, 1, 1 and 1 rows | `L1.3-chips` |
| L1.4 | L1.2 | Type "Welcome" in Search | Only the mail is listed | `L1.4-search` |
| L1.5 | L1.4 | Click the row, then the link | The detail lists the link; clicking copies it ("Link copied") and never opens it | `L1.5-detail` |
| L1.6 | L1.2 | Click Clear | The list is empty | — |
| L1.7 | L1.1 | Click Stop | Not running; the SMTP port closes | — |
| L1.8 | Settings | Set Reject recipients matching to `^bounce@`, click Save, click Start; send to bounce@ and to qa@ | 550 for bounce@, 250 for qa@ | `L1.8-settings` |
| L1.9 | SMTP port already in use | Click Start | Fails with a message; nothing runs | `L1.9-port-busy` |
| L1.10 | App with a request whose tests use `pm.mail.waitFor` and `pm.webhook.waitFor`; Inbox started from the palette | Send the request | Both tests pass: the OTP is read and the link matches | `L1.10-tests-pass` |
| L1.11 | Same, waiting for a mail that never comes | Send | The test fails with "timed out" and the app stays up | `L1.11-timeout` |
| L2.1 | Collection with an example | Mock: open servers; type the port, click Start; GET `/orders` | Answers `[1,2]`; the call is in the log | `L2.1-mock-running` |
| L2.2 | L2.1 | Faults tab: pick Status, enter path `/orders` and code 503, click Add fault | `/orders` answers 503 | `L2.2-fault` |
| L2.3 | L2.1 | Click Stop | The port closes | — |
| L2.4 | — | Add a Status fault with code 999 | Refused; no fault is added | `L2.4-bad-fault` |
| L3.1 | Proxy | Type the port, click Start; send a GET through it; click the row | The exchange is listed with status 200 | `L3.1-traffic` |
| L3.2 | L3.1 | Rules tab: pick Block, enter the host, click Add rule | The host is no longer reached | `L3.2-block-rule` |
| L4.1 | HTTP fixture | Type the target, click Run checks | TCP open; HTTP healthy | `L4.1-healthy` |
| L4.2 | Self-signed TLS fixture | Run checks on its https URL | The chain is read and reported as not trusted | `L4.2-tls` |
| L4.3 | Closed port | Run checks | TCP closed; HTTP unhealthy | `L4.3-closed` |
| L5.1 | S3 (MinIO, live) | `pm.storage` put, get, head, list and delete; wrong secret; read-only connection | Covered by `rigel-integrations/tests/live.rs`; passed against the QA stack | — |
| L5.2 | Loki (live) | Query a pushed line; run the error scan | Covered by the same suite; passed | — |
| L5.3 | Jaeger and OTLP (live) | Find a span by trace id and by service | Covered by the same suite; passed | — |
| L5.4 | Desktop Runs with storage, logs and traces connections | Run a collection that uses them | Manual. Depends on connections; re-do after the redesign | — |
| L5.5 | `pm.browser` | Run a browser step | Manual | — |
