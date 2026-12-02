# 0004. Apache-2.0, fully open source, no paid edition

- **Status:** accepted (2026-12-02)
- **Sources:** `REQUIREMENTS.md` ("Product focus", *Fully open source*), `LICENSE`, `NOTICE`,
  `deny.toml`, `CONTRIBUTING.md`

## Context

Most API clients are open core: a permissive or copyleft client, plus paid tiers for sync,
SSO, RBAC, audit or larger teams (see `docs/COMPETITIVE_ANALYSIS.md`). Enterprises that would
adopt Rigel need a patent grant and no licensing surprises. Contributors need to know their
work will not be relicensed into a paid edition.

## Decision

All of Rigel is **Apache-2.0**, which includes a patent grant. There is:
- no paid edition and no feature flags behind a license;
- no seat or workspace limits;
- no required account and no telemetry.

Every server-side piece must be self-hostable and able to run offline. This includes the
enterprise features when they are built. Dependencies must have licenses compatible with
Apache-2.0; `cargo deny check licenses` enforces the allow-list in `deny.toml`.
Contributions are Apache-2.0 under the DCO (`git commit -s`).

## Consequences

- There is no revenue from feature gating; sustainability has to come from elsewhere
  (support, sponsorship, hosting by others). That is not decided here.
- Copyleft (GPL, AGPL) and source-available dependencies are excluded. A tool under such a
  license can still be *integrated* as an external process, but not linked.
- `NOTICE` must stay current for bundled third-party code, such as the JavaScript libraries
  behind `require`.
