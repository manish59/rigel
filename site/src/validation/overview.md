# Validate a data platform with your AI assistant

Regulated teams (GxP in life sciences, SOX in finance) have to show that a system does what
its requirements say, and keep the proof. Rigel turns that into plain files in your git
repository: **requirements**, **test cases** that cite them (automated and manual), and an
**evidence folder** each time the protocol runs.

Your own AI assistant (Claude Code, GitHub Copilot in VS Code, Gemini CLI) can draft the
requirements and test cases for you. It reads your code and infrastructure and writes them
through Rigel's MCP server. It never approves anything.

## The flow

1. **The AI drafts.** The assistant reads your SQL, dbt models, Terraform and job definitions,
   then writes `requirements.toml` and test cases linked to the requirements.
2. **A person approves, by pull request.** The files are ordinary text. A reviewer reads them
   in a pull request, asks for changes, and merges. The merged commit is the approved
   protocol. Rigel has no accounts or e-signatures of its own: your git hosting is the audit
   trail. A "signed" manual step in Rigel records a typed name and a time; it is not an
   electronic signature, and using Rigel does not by itself make a process Part 11, GxP or
   SOX compliant.
3. **Rigel runs it.** `rigel protocol run` (or the Run protocol button in the desktop app)
   runs the automated steps. People complete the manual steps in the app.
4. **Evidence.** The run writes a folder with a printable report, a JSON record, one capture
   per request and a hash manifest. `rigel protocol verify` re-checks it later.

```text
AI assistant --MCP--> requirements.toml + test cases --pull request--> approved commit
                                                                          |
                          evidence folder  <--  rigel protocol run  <-----+
```

## What you get in the evidence folder

| File | What it is |
|---|---|
| `report.html` | One self-contained page: verdict, traceability matrix, every step with expected and actual result, deviations |
| `report.pdf` | The same report as a PDF, added on request (**Export PDF** in the app, or `rigel protocol report`) |
| `evidence.json` | The same facts as data: commit, whether the tree was clean, environment, tester, tool version, steps, deviations |
| `captures/` | The request and response of every automated step, with secrets masked |
| `log.jsonl` | Append-only record of every change to the folder (who, when) |
| `SHA256SUMS` | SHA-256 of every other file |

## Honest limits

* **Hashes detect accidental or naive change, not a determined one.** Anyone with write access
  to the folder can change a file and rewrite `SHA256SUMS` too. Record the **fingerprint**
  (printed by `run`, `sign-step` and `verify`) outside the folder: in the change ticket, in
  a commit, or in write-once storage. A reviewer compares it with what `rigel protocol verify`
  prints.
* **Rigel produces evidence. Your quality system stays yours.** Your SOPs, roles, training
  records, risk assessment, periodic review and the decision that a system is validated are
  not something a test tool can do for you. Rigel helps you execute and record tests.
* **A run with uncommitted changes is a dry run.** The evidence says so in capital letters,
  and it is not evidence.
* **The AI can be wrong.** It can write a test that asserts nothing, or misread your schema.
  That is why a person reviews the pull request. Rigel helps: `traceability` shows
  every requirement covered, `summarize` says in plain English what each test checks, and
  `prove` shows that a test can fail.
* **Checks are read-only.** The examples use `SELECT` and `GET` only. Rigel refuses writes on
  production environments and on database connections without `allow_writes`.

## Where to go next

* [Set up your AI assistant](ai-assistant.md)
* [Requirements and test cases](requirements.md)
* [Run a protocol and keep the evidence](run-and-evidence.md)
* One finished example per platform: [Databricks](databricks.md), [AWS](aws.md),
  [Snowflake](snowflake.md), [Postgres](postgres.md)
* Validating Rigel itself: the tool qualification pack in `docs/qualification/` of the
  repository
