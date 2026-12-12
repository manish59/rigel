# AWS: revenue ledger on Athena and Redshift (SOX)

The example validates a revenue ledger in the Glue catalog, queried with **Athena**, and its reporting copy in **Redshift** through the Data API. Every request is signed with `aws_sigv4`; the keys are secret variables.

Find it in the repository at
[`examples/validation-aws`](https://github.com/manish59/rigel/tree/main/examples/validation-aws).
Copy the folder into your own repository, point `environments/qa.toml` at your system and
adapt the queries.

## What it validates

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

## One test case

`collections/aws/oq/03-ledger-reconciles-to-gl.req.toml`:

```toml
name = "Ledger reconciles to the general ledger"
seq = 3
method = "POST"
url = "https://athena.{{aws_region}}.amazonaws.com/"

[[headers]]
key = "X-Amz-Target"
value = "AmazonAthena.GetQueryResults"

[[headers]]
key = "Content-Type"
value = "application/x-amz-json-1.1"

[auth]
type = "aws_sigv4"
access_key = "{{aws_access_key_id}}"
secret_key = "{{aws_secret_access_key}}"
region = "{{aws_region}}"
service = "athena"

[body]
type = "raw"
text = '''
{"QueryExecutionId": "{{athena_query_id}}"}
'''

[scripts.tests]
lang = "python"
code = '''
# Row 0 is the header row; row 1 holds the values, in the column order of the controls query.
@rigel.test("every ledger entry has a matching GL posting")
def _():
    assert rigel.response.code == 200, rigel.response.text()
    rows = rigel.response.json()["ResultSet"]["Rows"]
    assert rows[1]["Data"][0]["VarCharValue"] == "0", rows[1]
'''

[validation]
verifies = ["REQ-001"]
risk = "high"
phase = "OQ"
expected = "The unmatched count is 0: every ledger entry of the period has a GL posting with the same amount."
```

A check that needs several calls shares state with an `[[extract]]` rule: `oq/01` starts one Athena controls query and stores its `QueryExecutionId`; `oq/03` to `oq/06` read one result column each, so each requirement has its own step in the evidence.

## Run it

```sh
rigel validate examples/validation-aws
rigel protocol run examples/validation-aws --env qa --tester "Ada Lovelace"
```

Secrets are never in files: put them in the OS keychain or export `RIGEL_SECRET_<NAME>`
(see the example's README for the names). The manual step stays pending until a person signs
it; see [Run a protocol and keep the evidence](run-and-evidence.md).

To have your assistant write the version for your own system, follow
[Set up your AI assistant](ai-assistant.md) and use the `validation_guide` prompt with
platform `aws`.
