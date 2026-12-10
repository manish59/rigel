# 0039. HTTP/3 with quinn and h3 behind the engine's send path

- **Status:** accepted (2026-12-10); supersedes 0011
- **Sources:** `crates/rigel-engine/src/net/h3.rs`, `crates/rigel-engine/src/http.rs`,
  `crates/rigel-engine/tests/http3.rs`, reqwest 0.13.5 `Cargo.toml`

## Context

`http.http3` ships in 1.0 and the owner approved new dependencies for it. Two routes exist:
reqwest's `http3` feature, or `quinn` + `h3` + `h3-quinn` called directly.

## Decision

Use `quinn` 0.11 (aws-lc-rs provider, tokio runtime), `h3` 0.0.9 and `h3-quinn` 0.0.12
directly, inside the engine's existing send path. Not reqwest's `http3` feature.

Why not reqwest's feature:

- It needs `RUSTFLAGS="--cfg reqwest_unstable"`. That flag recompiles every crate and is
  overridden by any `RUSTFLAGS` a CI job or packaging script sets, so it cannot be set
  cleanly for all builds on Windows, macOS and Linux.
- QUIC dials do not go through reqwest's connector, so Rigel's resolver (aliases, the address
  filter that guards against SSRF and DNS rebinding) and timing hooks would be skipped. This
  was the blocking finding in 0011.
- It gives no control to force h3 without fallback, remember `Alt-Svc` per origin, or
  report QUIC connect time.

What the direct route does:

- One `H3Client` per network configuration, cached with the same key as the reqwest client
  (TLS inputs, aliases, address-filter flag) and pooling one QUIC connection per origin.
  TLS is the same rustls 0.23 config as HTTP/1-2 (platform verifier or custom roots, extra
  CAs, client certificate, `verify_tls`), with ALPN `h3`. The workspace still has one rustls.
- Name resolution is done by Rigel (aliases first, then the host override, then the system),
  and every address passes the request's address filters before a packet is sent, so
  the guarantee of 0011 holds for QUIC.
- The response is returned as a `reqwest::Response`, so redirects, cookies, size caps, spooling,
  progress, timeouts and cancellation are the code HTTP/1-2 already uses.
- `HttpVersion::Http3` forces QUIC: no TCP fallback, a plain error if UDP is blocked or the
  server does not speak h3, an error for `http://` URLs and for any hop that would use a proxy.
  `Auto` keeps negotiating HTTP/1.1 or HTTP/2 and tries h3 only for an origin that sent
  `Alt-Svc: h3` (remembered in memory per client, `ma` clamped to 30 days, cleared by
  `clear`) and only when the request's proxy mode is explicitly "none": with a system or
  manual proxy Auto stays on TCP, so a proxy (corporate, Fiddler, Charles) is never skipped.
  If the QUIC dial fails, Auto uses TCP and does not try or re-learn that origin for 5
  minutes.

## Consequences

- New supply-chain surface: `quinn`, `h3`, `h3-quinn` (and `http` as a direct dependency).
- Timing for QUIC reports DNS and one combined connect+TLS time (`tls` is 0).
- Over HTTP/3 only `zstd` is decoded (the engine already links zstd), so `Accept-Encoding`
  advertises just that. gzip/brotli/deflate bodies, if a server sends them anyway, arrive
  undecoded; adding decoders would mean new dependencies.
- No 0-RTT, no connection migration, no HTTP/3 server push, trailers are ignored.
- HTTP/3 through an HTTP proxy is unsupported by design (CONNECT-UDP is not implemented).
