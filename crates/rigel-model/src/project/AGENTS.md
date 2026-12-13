# Notes for AI agents

This folder is a Rigel project: tests for one app, written as plain TOML files that people
read in git and run in the Rigel app or with `rigel run`. You write the files; the user
reviews, edits and runs them.

- **Format.** Every file you may write, with a full cross-service example (call an API, query
  the database with the result, wait for the Kafka event, check Redis):
  <https://github.com/manish59/rigel/blob/main/docs/file-format.md>. Over MCP it is the
  resource `rigel://docs/file-format`.
- **Layout.** `rigel-project.toml`; `environments/<name>.toml` (all variables);
  `connections/databases|messaging|storage|observability/<name>.toml`;
  `collections/<service>/` with `rigel.toml`, folders (`folder.toml`) and `*.req.toml` items.
- **Check.** `rigel validate .` lists every problem as `file:line` with a fix hint (exit 1 on
  errors). Run with `rigel run collections/<service> -e local`.
- **MCP.** `rigel mcp` (run from this folder or below; it finds the project like git does)
  serves `project_overview`, `create_connection`, `test_connection`, `create_item`,
  `update_item`, `create_cross_test`, `validate` and `run`. `--trust-project` lets runs use
  scripts, databases and brokers.

## Validation protocols (GxP / SOX, audits)

If the user asks for validation, a protocol, requirements or a traceability matrix: **call the
tool `validation_guide` first** (with `platform`: databricks, aws, snowflake, postgres or
mysql). Then, entirely through MCP tools:

1. `create_project` if the tools say there is no project yet (this folder already is one).
2. `list_requirements`, then `add_requirement` for each (one testable sentence, `risk`,
   `source`). Never delete requirements.
3. `create_test_case` for each test, automated or a manual step (`instructions`), always with
   `validation`: `verifies` (requirement ids), `phase` (IQ, OQ or PQ), `expected`.
   `create_cross_test` takes the same `validation` (written into every step: a failing step
   fails the requirement). Keep IQ, OQ and PQ in separate folders
   and set their run order with `set_folder_order` (1, 2, 3).
4. `traceability` until every requirement is covered; `validate` until clean.
5. Stop and tell the user to review the files in a pull request. `run_protocol` (needs the
   user's approval in the chat and a trusted project) writes the evidence folder;
   `verify_evidence` re-checks its hashes.

Rules:

1. Never write a secret value. Use `{{name}}` and add `name` to every environment with
   `secret = true` and an empty value; the user stores the value in the OS keychain.
2. SQL values go in `params` with placeholders (`$1`, `?`, `@P1`), never `{{name}}` in `sql`.
3. A variable you use must be in every environment file, or be set by an earlier step
   (`rigel.environment.set("order_id", ...)`).
4. Items name connections by file name (`connection = "orders-db"`). Connection files hold
   no passwords: `password_var = "ORDERS_DB_PASSWORD"`.
5. Write scripts in Python (`lang = "python"`) unless the project already uses JavaScript.
6. Scripts use `rigel.` (`rigel.test`, `rigel.response`, ...). `pm` is the same object under
   its Postman name; leave `pm.` in imported scripts as it is.
