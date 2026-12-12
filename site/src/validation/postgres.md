# Postgres: general ledger (SOX)

The example validates a general ledger in PostgreSQL through a Rigel **database connection** and `db` items. Values go in `params`, never in the SQL text.

Find it in the repository at
[`examples/validation-postgres`](https://github.com/manish59/rigel/tree/main/examples/validation-postgres).
Copy the folder into your own repository, point `environments/qa.toml` at your system and
adapt the queries.

## What it validates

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

## One test case

`collections/postgres/oq/04-debits-equal-credits.req.toml`:

```toml
name = "Debits equal credits in every period"
seq = 4
kind = "db"

[db]
connection = "warehouse-pg"
sql = "SELECT count(*) AS unbalanced FROM (SELECT period FROM finance.journal_entries WHERE posted_at >= $1::date GROUP BY period HAVING sum(debit) <> sum(credit)) p"
params = ["{{window_start}}"]

[scripts.tests]
lang = "python"
code = '''
@rigel.test("every period balances")
def _():
    rows = rigel.response.json()["rows"]
    assert int(rows[0]["unbalanced"]) == 0, rows
'''

[validation]
verifies = ["REQ-004"]
risk = "high"
phase = "OQ"
expected = "The query returns 0: no period is out of balance."
```

The connection file names its secrets (`user_var`, `password_var`) and is read-only: never set `allow_writes = true` for a protocol. MySQL is the same with `kind = "mysql"` and `?` placeholders.

## Run it

```sh
rigel validate examples/validation-postgres
rigel protocol run examples/validation-postgres --env qa --tester "Ada Lovelace"
```

Secrets are never in files: put them in the OS keychain or export `RIGEL_SECRET_<NAME>`
(see the example's README for the names). The manual step stays pending until a person signs
it; see [Run a protocol and keep the evidence](run-and-evidence.md).

To have your assistant write the version for your own system, follow
[Set up your AI assistant](ai-assistant.md) and use the `validation_guide` prompt with
platform `postgres`.
