# Databricks: batch records (GxP)

The example validates a nightly-loaded batch record table in Unity Catalog. Checks run as SQL through the **SQL Statement Execution API**; the load job is checked through the Jobs API.

Find it in the repository at
[`examples/validation-databricks`](https://github.com/manish59/rigel/tree/main/examples/validation-databricks).
Copy the folder into your own repository, point `environments/qa.toml` at your system and
adapt the queries.

## What it validates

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

## One test case

`collections/databricks/oq/01-no-duplicate-batches.req.toml`:

```toml
name = "No duplicate batch_id in gxp.mes.batch_records"
seq = 1
method = "POST"
url = "{{databricks_url}}/api/2.0/sql/statements"

[auth]
type = "bearer"
token = "{{databricks_token}}"

[body]
type = "json"
text = '''
{
  "warehouse_id": "{{databricks_warehouse_id}}",
  "statement": "SELECT COUNT(*) - COUNT(DISTINCT batch_id) AS dupes FROM gxp.mes.batch_records",
  "wait_timeout": "30s",
  "on_wait_timeout": "CANCEL"
}
'''

[scripts.tests]
lang = "python"
code = '''
@rigel.test("statement succeeded")
def _():
    assert rigel.response.code == 200, rigel.response.text()
    assert rigel.response.json()["status"]["state"] == "SUCCEEDED", rigel.response.text()

@rigel.test("no duplicate batch ids")
def _():
    assert rigel.response.json()["result"]["data_array"][0][0] == "0", rigel.response.text()
'''

[validation]
verifies = ["REQ-001"]
risk = "high"
phase = "OQ"
expected = "The query returns 0: no two rows share a batch_id."
```

The only per-platform difference from the `validation_guide` example is `{{databricks_url}}` instead of `https://{{databricks_host}}`, so the test suite can point the same project at a local mock. A test in the repository runs this protocol end to end against that mock and asserts PASS evidence.

## Run it

```sh
rigel validate examples/validation-databricks
rigel protocol run examples/validation-databricks --env qa --tester "Ada Lovelace"
```

Secrets are never in files: put them in the OS keychain or export `RIGEL_SECRET_<NAME>`
(see the example's README for the names). The manual step stays pending until a person signs
it; see [Run a protocol and keep the evidence](run-and-evidence.md).

To have your assistant write the version for your own system, follow
[Set up your AI assistant](ai-assistant.md) and use the `validation_guide` prompt with
platform `databricks`.
