# 0014: Proxy and interceptor record plain HTTP and tunnels, no man-in-the-middle

**Status:** accepted

## Context

Rigel is an end-to-end testing tool: the rule "capture what the app sends out" means the
app under test should be able to talk to Rigel instead of the real world. Mail, webhooks and
SMS already have local fakes. Outbound HTTP needs a forward proxy (`HTTP_PROXY`) that lists
what the app calls, lets a tester save an exchange as a request, and can block, delay or
answer a host. Reading HTTPS needs a man-in-the-middle certificate authority that every app
under test would have to trust.

## Decision

`rigel-capture::proxy` is a loopback forward proxy.

- Plain HTTP requests are forwarded and recorded in full (headers and bodies, capped).
- HTTPS arrives as `CONNECT`: the proxy tunnels the bytes and records host, port, byte counts
  and timing. It does not decrypt.
- Per-host rules (`pass`, `block`, `delay`, `respond`) apply to both; the first match wins.
- It binds loopback only. Binding another address needs an explicit opt-in because an open
  proxy relays for anyone who can reach it.
- No CA is generated or installed.

The mock server (`rigel-mock`) records every call and carries fault rules; both are exposed
to scripts as `pm.mock` through the existing capture-service channel
(`channel: "mock"`), so engine plumbing is unchanged.

## Consequences

- A tester sees full requests for HTTP targets (local services, test doubles) and host-level
  traffic for HTTPS. Inspecting HTTPS bodies stays out of scope until there is a safe,
  opt-in, per-session CA design; the UI says so instead of pretending.
- Nothing about the system trust store changes, so there is no new key material to protect.
- The proxy reads each request into memory (16 MB cap) and closes the connection after one
  exchange; keep-alive and streaming bodies are not goals.
