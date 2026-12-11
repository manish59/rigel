# Snowflake: GxP laboratory results

A complete validation protocol (IQ / OQ / PQ) for laboratory results in Snowflake (`LIMS.PUBLIC.SAMPLE_RESULTS`, loaded by the task `LOAD_SAMPLE_RESULTS` from `LIMS.RAW.SAMPLE_RESULTS_LANDING`), through the **SQL API** (`POST /api/v2/statements`) and the task resource (`GET /api/v2/databases/.../tasks/...`).

It is a normal Rigel project. Open the folder in Rigel, or use the CLI. Every host, id and name
here is a placeholder: nothing runs until you point `environments/qa.toml` at your own system.
All checks are `SELECT`/`GET` only.

## What it checks

| Requirement | Phase | Check |
|---|---|---|
| REQ-001 no duplicate `result_id` | OQ | `COUNT(*) - COUNT(DISTINCT RESULT_ID)` is 0 |
| REQ-002 no nulls in mandatory columns | OQ | rows with a null mandatory column: 0 |
| REQ-003 audit columns populated | OQ | rows without `ENTERED_BY` / `ENTERED_AT`: 0 |
| REQ-004 landing equals curated | OQ | landing count minus curated count for today's load is 0 |
| REQ-005 table and task exist | IQ | `INFORMATION_SCHEMA.TABLES` lookup; the task state is `started` |
| REQ-006 restricted role denied | OQ | running as `ANALYST_RESTRICTED` gives 403 or 422 with an access control error |
| REQ-007 load is fresh | PQ | newest `LOADED_AT` is within 26 hours |
| REQ-008 quality review | PQ | **manual**: a reviewer compares ten results with the signed lab notebook |

`requirements.toml` holds the requirements; each test cites them in its `[validation]` table
(`verifies`, `risk`, `phase`, `expected`). `rigel validate .` reports no problems: every
requirement has a test and no test cites an unknown requirement.

## Set it up

1. Copy the folder into your own repository (or keep the project next to your code) and edit
   `environments/qa.toml`:

| Variable | Meaning |
|---|---|
| `snowflake_account` | Account identifier (the part before `.snowflakecomputing.com`) |
| `snowflake_warehouse`, `snowflake_role` | Warehouse and a role with `SELECT` only |
| `snowflake_restricted_role` | A role that must be denied |
| `snowflake_token_type` | `KEYPAIR_JWT` (default) or `OAUTH`; not a secret |
| `snowflake_token` (secret) | Key-pair JWT or OAuth token of the validation user |

2. Secrets are never in files. Put the secret values in the OS keychain (the app's environment
   editor) or, in CI, export RIGEL_SECRET_SNOWFLAKE_TOKEN.
3. Adapt the queries to your schema. Change the database, schema, table and column names in the `statement` fields. A statement that runs longer than its `timeout` answers 202 with a `statementHandle`: keep checks short, aggregate in SQL.
4. `rigel validate .` must stay clean.

## Run it

```sh
rigel validate examples/validation-snowflake
rigel protocol run examples/validation-snowflake --env qa --tester "Ada Lovelace"
```

Commit first. A run with uncommitted changes is a **dry run** and is labelled "not evidence".
The automated steps run, the manual step is recorded as pending. Sign it in the desktop app
(Requirements, then Protocol), or on the command line:

```sh
rigel protocol sign-step <evidence-dir> collections/snowflake/pq/<manual step>.manual.toml --result pass --tester "Ada Lovelace" --comment "Checked" --screenshot shot.png
rigel protocol verify <evidence-dir>
```

Keep the evidence folder and write the printed **fingerprint** into your change ticket. See
`docs/validation.md` for what the hashes do and do not prove.

## Let your AI assistant write your own version

In your copy of this project:

```sh
rigel mcp install --client claude --project . --write     # or --client vscode, --client gemini
```

Then ask the assistant, for example: "Use Rigel's validation_guide prompt for snowflake. Describe the databases, the load task and the roles; point the assistant at your Terraform or schemachange scripts.
Draft the requirements and the IQ/OQ/PQ test cases, SELECT only, then show me the traceability."
The assistant writes files; you review them in a pull request; only after it merges do you run
`rigel protocol run`. The assistant can run the protocol itself only in a trusted project and only
with your approval in the chat.

## Tests

The files load and trace in `crates/rigel-assure/tests/validation_examples.rs`.
