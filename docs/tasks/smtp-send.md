# SMTP send request

Owner approved 2026-12-09. Rigel could only receive mail (capture SMTP server, inbox,
`pm.mail.waitFor`). This lane adds sending, so a test can trigger a reply-by-email or support
inbox flow in the app under test and then wait for what the app sends back.

## What exists after this lane

| Piece | Where |
|---|---|
| SMTP client and MIME builder (EHLO, STARTTLS / TLS, AUTH PLAIN / LOGIN, dot-stuffing, multipart, attachments) | `crates/rigel-messaging/src/smtp.rs` |
| Request kind `mail`, `[mail]` section (`MailSpec`), `RequestKind::Mail`, connection kind `smtp` | `crates/rigel-model/src/kinds.rs`, `connection.rs`, `lib.rs` |
| `{op: "mail"}` on the message hub: connection, secrets, production rule, policy guard | `crates/rigel-hubs/src/messages/mail.rs` |
| Item runner (`mail_arg`, attachments read from inside the collection) | `crates/rigel-engine/src/protocol.rs` |
| `pm.mail.send` (JavaScript and Python) | `crates/rigel-script/src/extras.js`, `python/prelude.py` |
| Validation (`rigel check`), summaries, MCP item listing | `crates/rigel-workspace`, `rigel-assure`, `rigel-mcp` |
| Email screen, New SMTP connection form, picker entry | `apps/rigel-desktop/src/panels/protocols/mail/**`, `picker.rs`, `tab.rs`, `bind.rs` |

## Design

- **Client**: written over the tokio and rustls already in the tree (`tokio-rustls` was already
  locked for four crates; `rigel-messaging` now lists it). `lettre` was not added: its tokio +
  rustls build pulls a second MIME and address stack, and the part Rigel needs (one message,
  PLAIN or LOGIN, STARTTLS) is small enough to audit in one file. The risky parts are handled
  in one place: header and address validation, the STARTTLS buffer check, and password scrubbing.
- **Connection** (`connections/messaging/<name>.toml`, `kind = "smtp"`): `host`, `port`,
  `security` (`none`, `starttls`, `tls`), `username`, `password_var` or `password = "{{VAR}}"`,
  optional default `from`, `insecure`, `helo`, `allow_publish = false`. One set of values;
  environments differ through `{{variables}}` (no `[env.*]` UI). A literal `password` is
  refused when the file loads, as for every messaging kind.
- **Item** (`kind = "mail"`, `[mail]`): `connection` (default `smtp`), `from`, `to`, `cc`,
  `bcc`, `subject`, `body`, `html`, `headers`, `attachments` (paths inside the collection).
- **Result** (`pm.response.json()` and the Sent log): `accepted`, `rejected`, `messageId`,
  `reply`, `size`.

## Safety

- CR, LF or another control character in an address, subject, header name or header value is
  refused before connecting. Headers Rigel writes itself (`Subject`, `From`, `Bcc`,
  `Content-Type`, ...) cannot be set as custom headers. Bcc is envelope only.
- Attachments together are capped at 10 MiB (`MAX_ATTACHMENT_BYTES`), checked while reading.
  Item attachment paths must stay inside the collection (no absolute path, `..` or symlink out).
  Scripts pass attachment content inline and cannot read files.
- A password is never sent unencrypted to a remote host (`security = "none"` with a login is
  allowed only for loopback, where the capture server listens). STARTTLS that the server does
  not offer is an error, never a silent downgrade; bytes buffered before the handshake are
  refused.
- Errors never contain the password: failed logins report only the SMTP code, and every error
  is scrubbed of the password and of the AUTH blobs. Nothing is logged.
- Production: sending asks first, like a publish. The desktop shows the typed-confirmation box;
  `rigel run` refuses unless `--allow-prod-publish`; scripts in a production run are refused
  (a script cannot be asked). The send goes through the policy guard (`PUBLISH`,
  `smtp://host:port/`).

## Not done

- No per-environment connection overrides, by design (the sidebar lane makes connections
  project scope).
- The desktop screen does not apply the environment's `[hosts]` aliases or the workspace policy
  guard (runs and scripts do).
- Inline images (`Content-ID`), DKIM and SMTPUTF8 addresses are out of scope.
