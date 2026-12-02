# Task specs

Each file here is a self-contained brief for one agent. Common rules live in
`/CLAUDE.md` (quality gates, stay in your lane, no network in tests).

Workflow: spec (Opus) → implement in a git worktree (Sonnet) → gates
(`fmt`, `clippy -D warnings`, `test`) → diff review (Opus) → merge.

| Task | Owner files | Status |
|---|---|---|
| [auth-digest](auth-digest.md) | `crates/rigel-engine/src/auth/digest.rs` | ✅ merged |
| [auth-oauth2](auth-oauth2.md) | `crates/rigel-engine/src/auth/oauth2.rs` | ✅ merged |
| [auth-sigv4](auth-sigv4.md) | `crates/rigel-engine/src/auth/sigv4.rs` | ✅ merged |
| [auth-jwt](auth-jwt.md) | `crates/rigel-engine/src/auth/jwt.rs` | ✅ merged |
| [import-postman](import-postman.md) | `crates/rigel-import/src/postman.rs`, `crates/rigel-import/tests/postman*` | ✅ merged |
| [import-curl](import-curl.md) | `crates/rigel-import/src/curl.rs`, `crates/rigel-import/tests/curl*` | ✅ merged |
| [gui-spike](gui-spike.md) (×3: gpui, iced, tauri) | `apps/spike-<fw>/`, `docs/spikes/<fw>.md` | batch 2 |
| [perf-script-runtime](perf-script-runtime.md) | `crates/rigel-script/src/js.rs`, `prelude.js`, perf tests | batch 2 |
| [workspace-fast-open](workspace-fast-open.md) | `crates/rigel-workspace/` | batch 2 |
| [auth-batch3](auth-batch3.md) (A–E) | `auth/{oauth2,oauth2_flow,jwt,asap,pem,oauth1,hawk,akamai,ntlm}.rs`, postman importer | batch 3 |
| [vcs-github](vcs-github.md) | `crates/rigel-vcs/`, CLI subcommands | batch 3 |
| [desktop-foundation](desktop-foundation.md) | `apps/rigel-desktop/`, `docs/desktop.md` | batch 4 |
| [batch5](batch5.md) (10 tasks) | codegen, import-openapi, import-export, mcp, kafka, realtime, grpc, net, scripting-plus, server-foundation | batch 5 |
| [wave6](wave6.md) (13 lanes) | GUI panels, integration, GitHub A+B+C, secrets, templating | wave 6 |
| [server-github-sso](server-github-sso.md) | `crates/rigel-server/**`, `deploy/**`, `docs/server.md` | wave 7 |
| [wave7](wave7.md) (10 lanes) | desktop finish, engine hardening, Postman gaps | wave 7 |
| [wave8](wave8.md) | every client-side feature: e2e testing, capture, databases, plugins, protocols | wave 8 |
| [wave9-server](wave9-server.md) (11 lanes) | team server and enterprise, all open source | wave 9 |
