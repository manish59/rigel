# Task specs

Each file here is a self-contained brief for one agent. Common rules live in
`/CLAUDE.md` (quality gates, stay in your lane, no network in tests).

Workflow: spec (Opus) → implement in a git worktree (Sonnet) → gates
(`fmt`, `clippy -D warnings`, `test`) → diff review (Opus) → merge.

| Task | Owner files | Status |
|---|---|---|
| [auth-digest](auth-digest.md) | `crates/rigel-engine/src/auth/digest.rs` | pilot |
| [auth-oauth2](auth-oauth2.md) | `crates/rigel-engine/src/auth/oauth2.rs` | pilot |
| [auth-sigv4](auth-sigv4.md) | `crates/rigel-engine/src/auth/sigv4.rs` | pilot |
| [auth-jwt](auth-jwt.md) | `crates/rigel-engine/src/auth/jwt.rs` | pilot |
| [import-postman](import-postman.md) | `crates/rigel-import/src/postman.rs`, `crates/rigel-import/tests/postman*` | pilot |
| [import-curl](import-curl.md) | `crates/rigel-import/src/curl.rs`, `crates/rigel-import/tests/curl*` | pilot |
