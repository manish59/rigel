# Set up your AI assistant

Rigel ships an MCP server (`rigel mcp`). Register it with your assistant once per project.

## Install

Run this in your project folder (the one that holds `rigel-project.toml`). Without `--write` it
only prints the snippet, so you can read it first.

```sh
rigel mcp install --client claude      # Claude Code: .mcp.json
rigel mcp install --client vscode      # GitHub Copilot in VS Code: .vscode/mcp.json
rigel mcp install --client gemini      # Gemini CLI: .gemini/settings.json
```

Add `--write` to merge the entry into the client's file (other servers and keys in the file
are kept; a file that is not valid JSON is refused and left alone). Commit the file if the
whole team should use it.

By default the assistant can read and author files and run single requests and tests. It
cannot run a protocol. To allow that (always with your approval in the chat, each time), add
`--trust`:

```sh
rigel mcp install --client claude --write --trust
```

Secrets stay out of the model's context: Rigel injects them when it sends. Put them in the
OS keychain or in `RIGEL_SECRET_<NAME>` variables of your shell; the assistant sees names
only.

## Start a conversation

The server offers a prompt called `validation_guide` with the platform (`databricks`, `aws`,
`snowflake`, `postgres` or `mysql`). It teaches the assistant the order of work, IQ/OQ/PQ,
the safety rules and a working request example for that platform. Most clients list it as a
slash command or a prompt you can attach.

An example prompt:

```text
Use the Rigel validation_guide prompt for Databricks. Our system: a nightly job loads GxP
batch records into gxp.mes.batch_records from gxp.raw.batch_records. The URS is in
docs/URS-MES.md. Read the dbt models and the Terraform in this repository, then:

1. Draft the requirements (one sentence each, with risk and the URS section as source).
2. Write IQ, OQ and PQ test cases, SELECT only, each linked to its requirements.
3. Add one manual step for what only a person can check.
4. Show me the traceability, run validate, and stop. I will review the pull request.
```

What the assistant does, in order:

1. Reads your repository, then `project_overview` and the file-format documentation.
2. `add_requirement` for each requirement.
3. `create_test_case` for each test (automated, or manual with `instructions`), always with
   `verifies`, `phase` and `expected`.
4. `traceability` and `validate`: every requirement covered, no problems.
5. Runs one test at a time against a non-production environment to see that it can pass,
   and uses `prove` to see that it can fail.
6. Stops, and tells you to open a pull request.

## Review it like code

Open the pull request and read it as you would a protocol someone else wrote:

* Does each requirement say what you mean, with the right source document and risk?
* Does each test really check its requirement? Read the `expected` text and the assertion.
* Is a high-risk requirement covered by an automated test, not only a manual one?
* Is every query `SELECT` only? Is every secret a `{{variable}}`?

Only after the merge do you run the protocol. See
[Run a protocol and keep the evidence](run-and-evidence.md).
