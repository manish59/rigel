# Databricks: GxP batch record table

A complete validation protocol (IQ / OQ / PQ) for a GxP batch record table in Databricks (Unity Catalog `gxp.mes.batch_records`, loaded nightly from `gxp.raw.batch_records`), through the **SQL Statement Execution API** (`POST /api/2.0/sql/statements`) and the Jobs API (`GET /api/2.1/jobs/get`).

It is a normal Rigel project. Open the folder in Rigel, or use the CLI. Every host, id and name
here is a placeholder: nothing runs until you point `environments/qa.toml` at your own system.
All checks are `SELECT`/`GET` only.

## What it checks

| Requirement | Phase | Check |
|---|---|---|
| REQ-001 no duplicate `batch_id` | OQ | `COUNT(*) - COUNT(DISTINCT batch_id)` is 0 |
| REQ-002 no nulls in mandatory columns | OQ | count of rows with a null mandatory column is 0 |
| REQ-003 audit columns populated | OQ | rows without `created_by` / `created_at`: 0 |
| REQ-004 source equals target | OQ | raw count minus curated count for today's load is 0 |
| REQ-005 table, columns and job exist | IQ | `information_schema` lookups; the nightly job has a schedule and is not paused |
| REQ-006 restricted principal denied | OQ | the restricted token gets 403, or the statement FAILED with `PERMISSION_DENIED` |
| REQ-007 load is fresh | PQ | newest `loaded_at` is within 26 hours |
| REQ-008 dashboard matches table | PQ | **manual**: a person compares the QA release dashboard with the table |

`requirements.toml` holds the requirements; each test cites them in its `[validation]` table
(`verifies`, `risk`, `phase`, `expected`). `rigel validate .` reports no problems: every
requirement has a test and no test cites an unknown requirement.

## Set it up

1. Copy the folder into your own repository (or keep the project next to your code) and edit
   `environments/qa.toml`:

| Variable | Meaning |
|---|---|
| `databricks_url` | Workspace URL, for example `https://dbc-1234.cloud.databricks.com` (no trailing slash) |
| `databricks_warehouse_id` | The SQL warehouse that runs the checks |
| `databricks_job_id` | The nightly load job |
| `databricks_token` (secret) | Token of a service principal with `SELECT` and `USE` grants only |
| `databricks_restricted_token` (secret) | Token of a principal that must **not** be able to read the table |

2. Secrets are never in files. Put the secret values in the OS keychain (the app's environment
   editor) or, in CI, export RIGEL_SECRET_DATABRICKS_TOKEN and RIGEL_SECRET_DATABRICKS_RESTRICTED_TOKEN.
3. Adapt the queries to your schema. Change the catalog, schema, table and column names in the `statement` fields (`gxp.mes.batch_records` and friends). Each statement aliases its result column (`AS dupes`, `AS stale`); keep the alias when you rename things.
4. `rigel validate .` must stay clean.

## Try it without a Databricks account

`environments/local.toml` points at a local stand-in (`testenv/databricks-sim`: the same APIs
over DuckDB, with data that passes every check and a `broken` set that fails each one):

```sh
scripts/test-services.sh up databricks
export RIGEL_SECRET_DATABRICKS_TOKEN=sim-validator-token
export RIGEL_SECRET_DATABRICKS_RESTRICTED_TOKEN=sim-restricted-token
rigel protocol run examples/validation-databricks --env local --tester "Your Name" --trust
```

It checks your tests and Rigel, not Databricks: run against your workspace (`--env qa`) before
relying on the result.

## Run it

```sh
rigel validate examples/validation-databricks
rigel protocol run examples/validation-databricks --env qa --tester "Ada Lovelace"
```

Commit first. A run with uncommitted changes is a **dry run** and is labelled "not evidence".
The automated steps run, the manual step is recorded as pending. Sign it in the desktop app
(Requirements, then Protocol), or on the command line:

```sh
rigel protocol sign-step <evidence-dir> collections/databricks/pq/<manual step>.manual.toml --result pass --tester "Ada Lovelace" --comment "Checked" --screenshot shot.png
rigel protocol verify <evidence-dir>
```

Keep the evidence folder and write the printed **fingerprint** into your change ticket. See
`docs/validation.md` for what the hashes do and do not prove.

## Let your AI assistant write your own version

In your copy of this project:

```sh
rigel mcp install --client claude --project . --write     # or --client vscode, --client gemini
```

Then ask the assistant, for example: "Use Rigel's validation_guide prompt for databricks. Describe the lakehouse tables, the load job and the grants; point the assistant at your dbt models or Terraform.
Draft the requirements and the IQ/OQ/PQ test cases, SELECT only, then show me the traceability."
The assistant writes files; you review them in a pull request; only after it merges do you run
`rigel protocol run`. The assistant can run the protocol itself only in a trusted project and only
with your approval in the chat.

## Tests

`crates/rigel-assure/tests/validation_examples.rs` runs this protocol against a local mock workspace (no network) and asserts PASS evidence, so the files and the evidence format cannot drift apart.
