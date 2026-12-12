# Snowflake: laboratory results (GxP)

The example validates laboratory results loaded by a Snowflake task. Checks run through the **SQL API**; the task state comes from the REST task resource.

Find it in the repository at
[`examples/validation-snowflake`](https://github.com/manish59/rigel/tree/main/examples/validation-snowflake).
Copy the folder into your own repository, point `environments/qa.toml` at your system and
adapt the queries.

## What it validates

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

## One test case

`collections/snowflake/oq/05-restricted-role-denied.req.toml`:

```toml
name = "A restricted role is denied"
seq = 5
method = "POST"
url = "https://{{snowflake_account}}.snowflakecomputing.com/api/v2/statements"

[[headers]]
key = "Authorization"
value = "Bearer {{snowflake_token}}"

[[headers]]
key = "X-Snowflake-Authorization-Token-Type"
value = "{{snowflake_token_type}}"

[body]
type = "json"
text = '''
{
  "statement": "SELECT COUNT(*) AS denied FROM LIMS.PUBLIC.SAMPLE_RESULTS",
  "timeout": 60,
  "warehouse": "{{snowflake_warehouse}}",
  "role": "{{snowflake_restricted_role}}"
}
'''

[scripts.tests]
lang = "python"
code = '''
@rigel.test("access is denied")
def _():
    text = rigel.response.text().lower()
    assert rigel.response.code in [403, 422], text
    assert "access control" in text or "insufficient privileges" in text or "not authorized" in text, text
'''

[validation]
verifies = ["REQ-006"]
risk = "high"
phase = "OQ"
expected = "Snowflake refuses the query (HTTP 403, or 422 with an access control error)."
```

The restricted-role check asserts the refusal: HTTP 403, or 422 with an access control error. A test that only passes when access works would prove nothing about the control.

## Run it

```sh
rigel validate examples/validation-snowflake
rigel protocol run examples/validation-snowflake --env qa --tester "Ada Lovelace"
```

Secrets are never in files: put them in the OS keychain or export `RIGEL_SECRET_<NAME>`
(see the example's README for the names). The manual step stays pending until a person signs
it; see [Run a protocol and keep the evidence](run-and-evidence.md).

To have your assistant write the version for your own system, follow
[Set up your AI assistant](ai-assistant.md) and use the `validation_guide` prompt with
platform `snowflake`.
