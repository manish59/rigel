# 0008. TLS: rustls with the aws-lc-rs provider

- **Status:** accepted (2026-12-02)
- **Sources:** `ARCHITECTURE.md` (decisions log, "TLS"), root `Cargo.toml` (`rustls`
  features), commit `2ad505e` (gRPC), `docs/tasks/wave8.md` ("TLS through rustls with
  `builder_with_provider` (aws-lc-rs)"), `docs/handoffs/CURRENT_SESSION_HANDOFF.md`

## Context

Rigel needs a memory-safe TLS stack that does not depend on the system's OpenSSL, behaves the
same on every platform, supports mTLS and custom CAs, and leaves a path to FIPS 140-3 for
enterprises. rustls offers two crypto providers: `ring`, and `aws-lc-rs`. The latter has a
FIPS-validated mode and is reqwest 0.13's default.

## Decision

All of Rigel's own TLS goes through **rustls with aws-lc-rs**. The workspace `rustls`
dependency enables only the `aws-lc-rs` feature. Code must build TLS configs with
`builder_with_provider(...)`, never the implicit `builder()`. The dependency graph also links
`ring`, and with both providers compiled in, rustls cannot pick a process default by itself.
`rigel-grpc` installs aws-lc-rs as the process default before it opens TLS connections.

## Consequences

- `ring` is still linked through third parties:
  - `gpui`'s `zed-reqwest` (desktop);
  - `rigel-grpc` itself, which enables rustls's `ring` feature and `tonic`'s `tls-ring`;
  - `reqwest 0.12` through `openidconnect`/`oauth2` (server only);
  - `sqlx` with `tls-rustls` (server only).

  Two crypto libraries cost binary size and build time, and a FIPS mode would need `ring`
  removed from the binaries that use it.
- `aws-lc-sys` needs a C toolchain, and CMake on some targets. Separately, `rdkafka` links
  OpenSSL (`openssl-sys` through `rdkafka-sys`) for Kafka's own TLS, which makes a third TLS
  stack in the CLI.
- Removing `ring` is tracked under dependency risks in `docs/PROJECT_AUDIT.md`.
