# AWS: SOX revenue ledger on Athena and Redshift

A complete validation protocol (IQ / OQ / PQ) for a SOX-relevant revenue ledger on AWS: the ledger table in the Glue catalog, queried with **Athena** (`StartQueryExecution`, `GetQueryExecution`, `GetQueryResults`), and a reporting copy of the general ledger in **Redshift** (Data API: `ExecuteStatement`, `DescribeStatement`, `GetStatementResult`). Every call is signed with `aws_sigv4`.

It is a normal Rigel project. Open the folder in Rigel, or use the CLI. Every host, id and name
here is a placeholder: nothing runs until you point `environments/qa.toml` at your own system.
All checks are `SELECT`/`GET` only.

## What it checks

| Requirement | Phase | Check |
|---|---|---|
| REQ-001 ledger reconciles to GL | OQ | ledger entries of the period with no matching GL posting: 0 |
| REQ-002 no duplicate `journal_id` | OQ | `count(*) - count(DISTINCT journal_id)` is 0 |
| REQ-003 no nulls in mandatory columns | OQ | rows with a null mandatory column: 0 |
| REQ-004 segregation of duties | OQ | entries where `posted_by = approved_by`: 0 |
| REQ-005 table and workgroup configured | IQ | Glue `GetTable` lists the columns; Athena `GetWorkGroup` is enabled, enforced and encrypted |
| REQ-006 restricted principal denied | OQ | the restricted keys get `AccessDeniedException` |
| REQ-007 GL volume in Redshift | PQ | the period holds at least the expected number of postings |
| REQ-008 controller review | PQ | **manual**: the controller compares the close checklist with this evidence |

The four OQ controls come from **one** Athena query (`oq/01`), read by `oq/03` to `oq/06`
through `GetQueryResults`. The query id travels between steps with an `[[extract]]` rule.

`requirements.toml` holds the requirements; each test cites them in its `[validation]` table
(`verifies`, `risk`, `phase`, `expected`). `rigel validate .` reports no problems: every
requirement has a test and no test cites an unknown requirement.

## Set it up

1. Copy the folder into your own repository (or keep the project next to your code) and edit
   `environments/qa.toml`:

| Variable | Meaning |
|---|---|
| `aws_region` | Region, for example `eu-west-1` |
| `athena_workgroup` | The Athena workgroup the checks run in |
| `close_period` | The period being validated, `YYYY-MM` |
| `redshift_cluster`, `redshift_database`, `redshift_db_user` | Redshift Data API target (temporary credentials through `DbUser`) |
| `aws_access_key_id`, `aws_secret_access_key` (secret) | Keys of a read-only validation role |
| `aws_restricted_access_key_id`, `aws_restricted_secret_access_key` (secret) | Keys of a principal that must be denied |

2. Secrets are never in files. Put the secret values in the OS keychain (the app's environment
   editor) or, in CI, export RIGEL_SECRET_AWS_ACCESS_KEY_ID, RIGEL_SECRET_AWS_SECRET_ACCESS_KEY, RIGEL_SECRET_AWS_RESTRICTED_ACCESS_KEY_ID and RIGEL_SECRET_AWS_RESTRICTED_SECRET_ACCESS_KEY.
3. Adapt the queries to your schema. Change the table and column names in the controls query of `oq/01`. If you rename or reorder its output columns, update the column index in `oq/03` to `oq/06`. For a query that runs longer than a few seconds, wrap the assertion of `oq/02` in `rigel.eventually(...)`. Set the minimum posting count in `pq/03` to what your period really holds.
4. `rigel validate .` must stay clean.

## Run it

```sh
rigel validate examples/validation-aws
rigel protocol run examples/validation-aws --env qa --tester "Ada Lovelace"
```

Commit first. A run with uncommitted changes is a **dry run** and is labelled "not evidence".
The automated steps run, the manual step is recorded as pending. Sign it in the desktop app
(Requirements, then Protocol), or on the command line:

```sh
rigel protocol sign-step <evidence-dir> collections/aws/pq/<manual step>.manual.toml --result pass --tester "Ada Lovelace" --comment "Checked" --screenshot shot.png
rigel protocol verify <evidence-dir>
```

Keep the evidence folder and write the printed **fingerprint** into your change ticket. See
`docs/validation.md` for what the hashes do and do not prove.

## Let your AI assistant write your own version

In your copy of this project:

```sh
rigel mcp install --client claude --project . --write     # or --client vscode, --client gemini
```

Then ask the assistant, for example: "Use Rigel's validation_guide prompt for aws. Describe the Glue tables, the workgroup and the IAM policies; point the assistant at your Terraform or CloudFormation.
Draft the requirements and the IQ/OQ/PQ test cases, SELECT only, then show me the traceability."
The assistant writes files; you review them in a pull request; only after it merges do you run
`rigel protocol run`. The assistant can run the protocol itself only in a trusted project and only
with your approval in the chat.

## Tests

The files load and trace in `crates/rigel-assure/tests/validation_examples.rs`. Athena and Redshift are not mocked: SigV4 signing is covered by the engine's own tests, and the Databricks example is the one that runs end to end against a mock.
