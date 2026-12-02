# Wave 7: finish the desktop app, engine hardening, Postman-parity gaps

Ten parallel lanes plus the server lane (`server-github-sso.md`). Same rules as
`wave6.md` ("Rules for every lane"), with one change: **run clippy and tests only for the
crates you change** (`-p ...`); the lead runs the full workspace gates after merge. Before you
start, run `git merge main` in your worktree so you have all of wave 6.

Review findings referenced below are in the session reviews folder; the lead pastes the
relevant items into each lane's brief. Add-only conflicts in `app.rs`, `render.rs`,
`palette.rs`, `actions.rs`, `panels/mod.rs`, `Cargo.toml` are expected.

| # | Lane | Owns |
|---|---|---|
| 1 | Catalog update | `docs/features.toml`, `scripts/feature_report.py` (read-only unless a bug) |
| 2 | Engine network security | `crates/rigel-engine/src/{http.rs,net/**,auth/sigv4.rs}`, engine tests |
| 3 | Engine runner hooks for MCP | `crates/rigel-engine/src/{runner.rs,single.rs}`, `crates/rigel-mcp/**`, `docs/ai.md` |
| 4 | Dependabot alerts | root `Cargo.toml`, `Cargo.lock`, call sites of upgraded crates |
| 5 | Desktop core: data safety, save, perf | `app.rs` (except add-only hooks of lane 6), `exec.rs`, `request_bar.rs`, `main.rs`, `crates/rigel-workspace/**` |
| 6 | Desktop wiring | `render.rs`, `palette.rs`, `actions.rs`, `panels/response/mod.rs`, `panels/request/scripts*`, tool-window hosts; add-only in `app.rs` |
| 7 | Model additions, saved examples, mock server | `crates/rigel-model/**`, new `crates/rigel-mock/**`, `rigel-cli` `mock` subcommand, `panels/examples/**` |
| 8 | Cookie manager + response compare | `panels/cookies/**`, `panels/compare/**` |
| 9 | GraphQL introspection + autocomplete | new `crates/rigel-engine/src/graphql.rs`, `panels/request/body/graphql*` |
| 10 | HTML reporter, OpenAPI export, CLI JSON | `crates/rigel-cli/src/{report_html.rs,json_out.rs}`, `crates/rigel-import/src/export/openapi.rs` |
