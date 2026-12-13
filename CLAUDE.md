# Rigel — agent instructions

Rigel is a fast, native, open-source API client (Postman alternative) in Rust.
Read `ARCHITECTURE.md` for the design and `REQUIREMENTS.md` for scope.

## Read first

- `REQUIREMENTS.md` → "Product focus": Rigel is one tool for **end-to-end testing of
  full-stack apps**. Judge every feature by its rules: testing first; integrate, don't
  rebuild; capture what the app sends out; fast and native; safe by default; fully open
  source (Apache-2.0, no paid edition); one engine for visual and code-first tests; desktop first with a
  lean baseline. Nothing is deferred: server and enterprise (`srv.*`, `ent.*`) are planned in
  `docs/tasks/wave9-server.md` (ADR 0010).
- `docs/PROJECT_AUDIT.md`: what exists, what works, risks, next steps.
- `docs/decisions/`: why things are the way they are (ADRs). Add one for a new decision.
- `docs/TESTING_STRATEGY.md`: test layers, opt-in suites, benchmarks, catalog updates.
- `SECURITY.md` → "Threat model" before touching scripts, network, MCP, capture, mock,
  database or plugin code.
- `docs/features.toml` (+ `python3 -I scripts/feature_report.py`) and `docs/tasks/`.

## Quality gates (all must pass before you report done)

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Rules

- **Stay in your lane.** A task spec in `docs/tasks/` lists the files you own.
  Do not edit other files. If the contract (a type or signature you were
  given) seems wrong, stop and report it — do not change it yourself.
- **No new dependencies** unless the task spec allows them. Workspace deps are
  declared in the root `Cargo.toml`.
- **No network in tests.** Use `wiremock` (a local mock server) or pure
  functions with fixed inputs. Prefer published test vectors (RFCs, AWS docs).
- **No `unwrap()`/`expect()` on user input** in library code; return errors.
  Tests may unwrap.
- **Performance matters** (it is the product's reason to exist): no needless
  clones of large bodies, no blocking I/O on async threads.
- Keep public APIs documented with a one-line `///` doc comment.
- Commit messages: imperative mood, `area: summary` (e.g. `auth: add digest`).
- **Remove old builds** after every fix or task: delete build outputs that are no longer
  needed (a merged lane's `.claude/worktrees/agent-*/target`, stale `target/debug`,
  scratch profiles under `target/`, superseded `Rigel.app` copies). Keep the build
  currently in use, and never touch a worktree or build another live session owns.

## Layout

| Crate | Purpose |
|---|---|
| `rigel-model` | Data model + on-disk TOML format. No I/O deps beyond `fs.rs`. |
| `rigel-script` | Sandboxed scripting. JSON contract in/out; JS (`rigel.*`, alias `pm.*`) via QuickJS. |
| `rigel-engine` | Variables, HTTP, auth schemes, collection runner. |
| `rigel-import` | Importers (Postman, cURL, …) → `Collection`. |
| `rigel-cli` | `rigel` binary: `run`, `import`, `new`. |
