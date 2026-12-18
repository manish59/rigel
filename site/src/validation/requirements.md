# Requirements and test cases

Everything is plain text in the project, so it diffs and reviews in a pull request.

## `requirements.toml`

At the project root:

```toml
[[requirement]]
id = "REQ-001"
text = "The curated batch record table never holds two rows with the same batch_id."
risk = "high"                 # low | medium | high
source = "URS-MES-4.1"        # optional: the document and section
```

The id is unique and stays fixed. Write one testable sentence per requirement. Risk is how
bad it is when the requirement fails: high means harm to patients, money or compliance.

## Test cases

Any request can carry a `[validation]` table. That makes it a **step** of the protocol:

```toml
[validation]
verifies = ["REQ-001"]        # one or more requirement ids
risk = "high"                 # optional
phase = "OQ"                  # IQ | OQ | PQ
expected = "The query returns 0: no two rows share a batch_id."
```

| Phase | Question | Typical checks |
|---|---|---|
| **IQ** installed | Is it set up as specified? | the table, columns, job, grants and workgroup exist and are configured |
| **OQ** operates | Does it behave as specified? | no duplicate keys, no nulls in mandatory columns, audit columns populated, source equals target, a restricted role is denied |
| **PQ** performs | Does it hold up in real use? | freshness, volumes, job duration; aggregate in SQL and do not pull rows |

Write `expected` in plain English: it is what a reviewer reads in the report next to the
actual result.

Automated steps are ordinary Rigel requests: an HTTP call to a platform API (Databricks SQL
statements, Athena, Snowflake SQL API) or a `db` item over a database connection, with a
test script that asserts the result. The [platform pages](databricks.md) show real ones.

## Manual steps

Some checks need a person: compare a dashboard, review a signed paper record, sample
documents. A manual step is a file named `*.manual.toml`:

```toml
kind = "manual"
name = "QA release dashboard matches the table"
instructions = """
1. Open the QA release dashboard and note today's number of released batches.
2. Run the count from the curated table in the SQL editor.
3. Compare. Attach a screenshot.
"""

[validation]
verifies = ["REQ-008"]
phase = "PQ"
expected = "Both numbers are identical."
```

Rigel never sends it. When a protocol runs, a manual step is recorded as **pending**, and the
tester signs it later with pass or fail, a comment, a screenshot, their name and the time.

## Checking coverage

```sh
rigel validate .
```

reports a requirement no test verifies, a test that cites an unknown requirement, and a
high-risk requirement checked only by manual steps. The same check is available to your
assistant as the `traceability` tool.

## In the app

* **Validation tab.** Every request has a Validation tab: pick the requirements it verifies
  from your `requirements.toml` (unknown ids show in red), set risk, phase and expected.
* **Manual step.** New item, then **Manual step**, creates a `*.manual.toml` file with an
  instructions editor.
* **Requirements screen.** Open it with the **Requirements** button on the left rail (the
  list-with-checkmarks icon, below Runs), **View > Requirements & Traceability** in the menu
  bar on macOS, Ctrl+Alt+V (Cmd+Option+V on macOS), or right-click the project tree and choose
  **Requirements...**. On it you add, edit and delete
  requirements, and see for each one its tests (click to open), its status from the latest
  protocol run (Untested, Not run, Passed, Failed) and any problems.
