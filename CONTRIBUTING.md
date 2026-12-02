# Contributing to Rigel

Thanks for your interest! Rigel aims to be a fast, lean, open-source API client.
Every change should keep it that way.

## Before you start

- **Bugs:** search [existing issues](https://github.com/manish59/rigel/issues) first, then
  open one with the bug template.
- **Features:** open an issue or a discussion before writing a large change, so we can agree
  on the design. Small fixes can go straight to a pull request.
- **Security issues:** do not open a public issue. See [SECURITY.md](SECURITY.md).

## Development setup

You need Rust 1.93 or newer (`rustup update stable`).

```sh
git clone https://github.com/manish59/rigel && cd rigel
cargo build
cargo run -p rigel-desktop -- --demo    # desktop app with a built-in demo API
```

On Linux install: `libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan-dev
libx11-xcb-dev libfontconfig-dev cmake`.

## Quality gates

Every pull request must pass these (CI runs them too):

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Tests that need Docker (Kafka, Postgres) run only when `RIGEL_DOCKER_TESTS=1` is set.

## Coding guidelines

- **Performance is a feature.** No needless clones of large bodies, no blocking I/O on async
  threads. Keep work proportional to what changed or what is visible. See the budgets in
  [ARCHITECTURE.md](ARCHITECTURE.md).
- **No `unwrap()`/`expect()` on user input** in library code; return errors.
- **No network in tests.** Use `wiremock` or in-process servers.
- **New dependencies** need a reason in the PR description: what it does, why the standard
  library or an existing dependency is not enough, its license, and its build/binary cost.
  Licenses must be compatible with Apache-2.0 (`cargo deny check` enforces this).
- **Public APIs** get a one-line `///` doc comment.
- **Secrets** must never be logged, written to disk or shown unmasked.

## Commits and pull requests

- Commit messages: imperative mood, `area: summary` (for example `auth: add digest`).
- Keep pull requests focused; one logical change each. Add tests for behaviour changes.
- Update docs and `CHANGELOG.md` (under *Unreleased*) for user-visible changes.

## Developer Certificate of Origin

By contributing you certify the [Developer Certificate of Origin](https://developercertificate.org/).
Sign off each commit with `git commit -s`, which adds a `Signed-off-by` line.

## License

By contributing, you agree that your contributions are licensed under the
[Apache License 2.0](LICENSE).
