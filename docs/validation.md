# Validation protocols and evidence

Rigel can run a validation protocol and keep the proof (ADR 0041): requirements, the tests
that verify them (automated and manual), and an evidence folder a reviewer can check.

## Project files

* `requirements.toml`: `[[requirement]]` with `id`, `text`, `risk`.
* Any item with a `[validation]` table (`verifies`, `risk`, `phase`, `expected`), and
  `*.manual.toml` items (`instructions`), are the steps of the protocol.
* `rigel validate .` checks that every requirement has a test and every cited id exists.

## `rigel protocol run`

```sh
rigel protocol run <project> --env qa --tester "Ada Lovelace" [--out <dir>] [--folder <path>] [--trust]
```

Runs every item that has `[validation]` (or only those below `--folder`) the way `rigel run`
does: same trust rule, same connection policy, production stays read-only (writes are never
enabled). Manual steps are recorded as `pending` and completed with `sign-step` or in the
desktop app. Exit code: 0 every step passed, 1 any deviation (a failed or errored step), 2
setup error. The evidence path is printed.

The evidence folder defaults to `<project>/.rigel/evidence/<UTC time>-<short commit>/`. It is
never overwritten: an existing folder is an error.

| File | Content |
|---|---|
| `evidence.json` | protocol, commit, `clean_tree`, `dry_run`, environment, tester, start/end (UTC), tool version, steps, deviations, traceability |
| `report.html` | self-contained, printable report: header, traceability matrix, steps, deviations, hash of `evidence.json` |
| `captures/<n>-<step>.json` | request and response of each automated step (body up to 256 KiB), secrets masked |
| `log.jsonl` | append-only record of every write (what, who, when) |
| `screenshots/` | screenshots attached to manual steps |
| `SHA256SUMS` | SHA-256 of every other file, in `sha256sum` format |

Secrets are masked with the same rules as stored runs: known secret values, credential
headers and detected credentials.

### Dry runs

The commit is `git rev-parse HEAD` and the tree is clean when `git status --porcelain` is
empty (`.rigel/` is ignored). With uncommitted changes, or without git, the evidence says
`"dry_run": true` and the report shows **DRY RUN - NOT EVIDENCE (uncommitted changes)**.
Commit first, then run, to produce evidence.

## `rigel protocol sign-step`

```sh
rigel protocol sign-step <evidence-dir> <step-path> --result pass|fail --tester "Name" [--comment "..."] [--screenshot shot.png]
```

Records a manual step (time in UTC), copies the screenshot into the folder, updates
`evidence.json`, `report.html` and the traceability, appends to `log.jsonl` and rewrites
`SHA256SUMS`. A step that already has a result cannot be changed, and a folder that fails
verification is not modified.

## `rigel protocol verify`

```sh
rigel protocol verify <evidence-dir>
```

Re-hashes every file against `SHA256SUMS` and prints `OK` or each `MISMATCH`, `MISSING` and
`EXTRA` file. Exit code 1 on any difference. `sha256sum -c SHA256SUMS` gives the same check.

## Library API (`rigel_assure::protocol`)

* `run_protocol(ProtocolOptions) -> Result<ProtocolRun, String>` (async); `ProtocolOptions::new(root, tester)`.
* `sign_step(dir, SignOptions) -> Result<Evidence, String>` (blocking).
* `verify(dir) -> Result<VerifyReport, String>` (blocking).
* `git_state(root) -> GitState` (blocking).
