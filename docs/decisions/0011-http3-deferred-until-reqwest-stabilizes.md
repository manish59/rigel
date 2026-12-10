# 0011. HTTP/3: not enabled until reqwest stabilizes it

- **Status:** superseded by 0038 (2026-12-10); was accepted 2026-12-02
- **Sources:** `docs/tasks/wave8.md` (lane G), reqwest 0.13.5 `Cargo.toml` (`http3` feature,
  `reqwest_unstable` cfg), `crates/rigel-engine/src/net/{mod,timing,address}.rs`

## Context

Lane G asked to evaluate `http.http3` through reqwest's `http3` feature, and to add
`http_version = "3"` behind a cargo feature only if that left default builds untouched.

## Findings

- reqwest 0.13.5 declares `http3 = [rustls, h3, h3-quinn, quinn, tokio/macros]`, and its
  documentation requires building with `RUSTFLAGS="--cfg reqwest_unstable"`. That cfg is a
  workspace-wide compiler flag, not a per-crate feature: turning it on changes how every crate
  in the build is compiled, so it cannot be hidden behind a cargo feature of `rigel-engine`
  without also changing the build invocation (CI, packaging, `cargo test`).
- Rigel's network layer depends on hooks that sit on reqwest's TCP connector: the timing
  breakdown (DNS, connect, TLS), the resolve-time address filter (SSRF guard), PAC/proxy
  selection and the pinned-address guarantee. QUIC connections do not go through that
  connector, so an HTTP/3 request would silently skip the address filter. A guard that
  can be bypassed by a protocol upgrade (via `Alt-Svc` or a forced version) is worse than no
  HTTP/3.
- `rigel-model::HttpVersion` has no `Http3` variant and `rigel-model` is outside lane G.
- It adds `quinn`, `h3` and `h3-quinn` to the supply chain of a security-sensitive crate.

This was assessed from reqwest's feature list and design; no spike was built.

## Decision

Do not enable HTTP/3 now. Requests negotiate HTTP/1.1 or HTTP/2 only (ALPN), as before.

## Revisit when

reqwest stabilizes `http3` (no `reqwest_unstable`), and QUIC dialing can be routed through a
resolver/filter hook that Rigel controls (or Rigel owns the QUIC dial). Then: add
`HttpVersion::Http3` to the model, refuse HTTP/3 whenever an address filter, proxy or PAC file
is active unless the filter is applied at dial time, and test against a local `quinn` server.
