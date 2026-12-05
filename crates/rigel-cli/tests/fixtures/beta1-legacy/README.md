Golden backward-compatibility fixture (ADR 0030). `rigel.toml`, `databases/app.toml` and
`environments/` are copied unchanged from `templates/database` at `v0.9.0-beta.1`; the three
request files were added for `tests/compat_beta1.rs`. Do not edit the copied files: they are what
a beta.1 user has on disk.
