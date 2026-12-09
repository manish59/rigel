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
- **MCP.** `rigel mcp . --trust .` serves `project_overview`, `create_item`, `update_item`,
  `create_cross_test`, `validate` and `run` (`--trust` lets runs use scripts, databases and
  brokers).

Rules:

1. Never write a secret value. Use `{{name}}` and add `name` to every environment with
   `secret = true` and an empty value; the user stores the value in the OS keychain.
2. SQL values go in `params` with placeholders (`$1`, `?`, `@P1`), never `{{name}}` in `sql`.
3. A variable you use must be in every environment file, or be set by an earlier step
   (`pm.environment.set("order_id", ...)`).
4. Items name connections by file name (`connection = "orders-db"`). Connection files hold
   no passwords: `password_var = "ORDERS_DB_PASSWORD"`.
5. Write scripts in Python (`lang = "python"`) unless the project already uses JavaScript.
