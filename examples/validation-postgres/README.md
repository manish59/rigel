# Postgres: SOX general ledger

A complete validation protocol (IQ / OQ / PQ) for a SOX-relevant general ledger in PostgreSQL (`finance.journal_entries`, `finance.subledger_entries`), through a Rigel **database connection** (`connections/databases/warehouse-pg.toml`) and `kind = "db"` items. Values go in `params` (`$1`), never into the SQL text.

It is a normal Rigel project. Open the folder in Rigel, or use the CLI. Every host, id and name
here is a placeholder: nothing runs until you point `environments/qa.toml` at your own system.
All checks are `SELECT`/`GET` only.

## What it checks

| Requirement | Phase | Check |
|---|---|---|
| REQ-001 no duplicate `journal_id` | OQ | `count(*) - count(DISTINCT journal_id)` is 0 |
| REQ-002 no nulls in mandatory columns | OQ | rows with a null mandatory column: 0 |
| REQ-003 audit column populated | OQ | rows without `posted_by`: 0 |
| REQ-004 debits equal credits, sub-ledger reconciles | OQ | unbalanced periods: 0; sub-ledger minus GL total: 0 |
| REQ-005 columns and primary key exist | IQ | `information_schema` lookups |
| REQ-006 reporting role is read-only | OQ | `has_table_privilege('report_reader', ..., 'INSERT, UPDATE, DELETE')` is false |
| REQ-007 ledger is fresh | PQ | newest `posted_at` is within 26 hours |
| REQ-008 controller sample | PQ | **manual**: the controller checks ten entries against source documents |

`requirements.toml` holds the requirements; each test cites them in its `[validation]` table
(`verifies`, `risk`, `phase`, `expected`). `rigel validate .` reports no problems: every
requirement has a test and no test cites an unknown requirement.

## Set it up

1. Copy the folder into your own repository (or keep the project next to your code) and edit
   `environments/qa.toml`:

| Variable | Meaning |
|---|---|
| `pg_host` | Postgres host of the QA copy of the ledger |
| `window_start` | Only entries posted on or after this date are checked (bound as `$1`) |
| `PG_USER`, `PG_PASSWORD` (secret) | Read-only database user; the connection names them with `user_var` / `password_var` |

2. Secrets are never in files. Put the secret values in the OS keychain (the app's environment
   editor) or, in CI, export RIGEL_SECRET_PG_USER and RIGEL_SECRET_PG_PASSWORD.
3. Adapt the queries to your schema. Change the schema, table and column names in the `sql` fields. The connection is read-only: never set `allow_writes` for a protocol. MySQL works the same way with `kind = "mysql"` and `?` placeholders.
4. `rigel validate .` must stay clean.

## Run it

```sh
rigel validate examples/validation-postgres
rigel protocol run examples/validation-postgres --env qa --tester "Ada Lovelace"
```

Commit first. A run with uncommitted changes is a **dry run** and is labelled "not evidence".
The automated steps run, the manual step is recorded as pending. Sign it in the desktop app
(Requirements, then Protocol), or on the command line:

```sh
rigel protocol sign-step <evidence-dir> collections/postgres/pq/<manual step>.manual.toml --result pass --tester "Ada Lovelace" --comment "Checked" --screenshot shot.png
rigel protocol verify <evidence-dir>
```

Keep the evidence folder and write the printed **fingerprint** into your change ticket. See
`docs/validation.md` for what the hashes do and do not prove.

## Let your AI assistant write your own version

In your copy of this project:

```sh
rigel mcp install --client claude --project . --write     # or --client vscode, --client gemini
```

Then ask the assistant, for example: "Use Rigel's validation_guide prompt for postgres. Describe the schema (or point the assistant at your migrations) and the roles and grants.
Draft the requirements and the IQ/OQ/PQ test cases, SELECT only, then show me the traceability."
The assistant writes files; you review them in a pull request; only after it merges do you run
`rigel protocol run`. The assistant can run the protocol itself only in a trusted project and only
with your approval in the chat.

## Tests

The files load and trace in `crates/rigel-assure/tests/validation_examples.rs`. A real Postgres is needed to run them, so they are not run in CI.
