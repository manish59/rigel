# 0040: Outbound mail uses a small hand-written SMTP client

Date: 2026-12-10. Status: accepted. Applies to the Email request kind, the `smtp` connection and
`pm.mail.send` (`docs/tasks/smtp-send.md`).

## Context

Rigel sends test mail to a capture server or a real relay. `lettre` is the usual Rust crate, but
it is not in the workspace. Adding it pulls in its own TLS wiring (native-tls or its rustls
feature set), `email_address`, `idna`, `quoted_printable`, `httpdate` and more, and it owns the
socket, so Rigel's rules (policy guard, `[hosts]` aliases, verification against the original
host name, secret scrubbing, deadlines, injection checks) would have to be wrapped around code
we do not control. The product rule is "no new dependency without a reason".

## Decision

- A client of about a thousand lines in `crates/rigel-messaging/src/smtp.rs` on the existing
  `tokio` and `tokio-rustls` (aws-lc-rs, the provider the rest of Rigel uses; ADR 0008).
  The only new dependency edge is `tokio-rustls` for this crate, already in the workspace.
- It speaks the small part of SMTP a test needs: EHLO, STARTTLS or implicit TLS, AUTH PLAIN and
  LOGIN, MAIL, RCPT, DATA with dot-stuffing, QUIT; MIME text, HTML and multipart attachments.
- Safety is in the client, not around it: CR/LF refused everywhere, EHLO name limited to
  host-name characters, STARTTLS refused when data was buffered before the handshake, bounded
  reply lines, header and recipient caps, an attachment cap, one deadline for the whole send,
  and the password scrubbed from every error.

## Consequences

- We own the protocol bugs. Mitigation: tests against the in-process capture server and a
  scripted rogue server, plus real TLS through `rigel-testkit`.
- No DKIM, no OAuth2 (XOAUTH2), no pipelining, no SMTPUTF8, no mail-merge. A test tool does not
  need them; revisit if a user asks, and prefer adding `lettre` then over growing this client.
