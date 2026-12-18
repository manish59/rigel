# Set up your AI assistant

Rigel ships an MCP server (`rigel mcp`). Register it once with your assistant; it works in
every project. The entry is `rigel mcp --profile validation` (no absolute paths; plain
`rigel mcp` serves only the `core` tools, without the validation ones): the server finds your project
by walking up from the folder the assistant starts it in, like git. In a folder with no
project it starts anyway and the assistant creates one.

## Connect everything at once

```sh
rigel mcp status                                   # which assistants were found, which are connected
rigel mcp install --client all --scope user --write --profile validation   # connect every one found
rigel mcp uninstall --client all --scope user --write # disconnect again
```

The install script (`install.sh`, `install.ps1`) offers this at the end of the installation
when it finds an assistant: it asks once, and only edits the other tool's config if you
answer yes (or pass `--with-mcp`; `--no-mcp` skips the question). It never turns on
`--trust` or `--allow-agent-writes`. Uninstalling Rigel with the script removes the entries
again; with an MSI, run the `uninstall` line first. Only the `rigel` entry is touched. For Claude Code the change is made with its own `claude mcp add` / `claude mcp remove` when `claude` is installed, because its config file is live state. Do not run these commands with `sudo`: the scripts skip the question when run as root or in CI.

## From the app

Open **Settings > AI assistants**. Each assistant shows Found or Not found and whether Rigel is
connected. **Connect** adds Rigel to that assistant's own config file (only the `rigel` entry),
**Connect all found** does every one found, and **Disconnect** removes the entry again. The page
says which file changed; restart the assistant to pick it up. An existing `rigel` entry that
runs something else is shown but never overwritten. The page also lists the terminal command for
each assistant. It never turns on `--trust` or `--allow-agent-writes`.

## Install one assistant

Run one line for your assistant. Without `--write` it only prints the snippet, so you can read
it first; with `--write` it merges the entry into the file and prints the full path it wrote.

| Client | Command | File written (`--write`) | Applies to |
|---|---|---|---|
| Claude Code | `rigel mcp install --client claude --profile validation` | `.mcp.json` in the project (`--scope user`: `~/.claude.json`) | this project |
| GitHub Copilot in VS Code | `rigel mcp install --client vscode --profile validation` | `.vscode/mcp.json` | this project |
| Gemini CLI | `rigel mcp install --client gemini --profile validation` | `.gemini/settings.json` (`--scope user`: `~/.gemini/settings.json`) | this project |
| Cursor | `rigel mcp install --client cursor --profile validation` | `.cursor/mcp.json` (`--scope user`: `~/.cursor/mcp.json`) | this project |
| Codex CLI | `rigel mcp install --client codex --profile validation` | `~/.codex/config.toml` (`--scope project`: `.codex/config.toml`) | every project |
| GitHub Copilot CLI | `rigel mcp install --client copilot --profile validation` | `~/.copilot/mcp-config.json` | every project |
| Antigravity (not part of `--client all`: its docs name this file, but the IDE may read another one; check "Copy Config File Path" in its MCP Servers screen) | `rigel mcp install --client antigravity --profile validation` | `~/.gemini/config/mcp_config.json` (`--scope project`: `.agents/mcp_config.json`) | every project |
| Any other client | `rigel mcp install --client generic` | nothing: prints the command | - |

A file in your home folder (Codex, Copilot CLI, Antigravity) applies to every project, so you
set it up once. Other servers and settings in the file are kept. Codex's file is TOML: Rigel
appends a `[mcp_servers.rigel]` table and leaves everything else (comments included) alone; if
the table already exists it refuses and tells you, rather than rewriting your file. Any other
client: run `rigel mcp install --client generic` and add the command `rigel mcp --profile validation` (stdio) in
its MCP settings.

By default the assistant can read and author files and run single requests and tests. It
cannot run a protocol. To allow that (always with your approval in the chat, each time), add
`--trust`, which makes the server trust the project it found (its scripts run, and
`run_protocol` becomes possible; each protocol run still needs your approval in the chat). Use
it only in a per-repository file, because a user-level file would trust every project you
open, including cloned ones you have not read. `--trust` is therefore refused for a home-folder
config; use `--scope project`:

```sh
rigel mcp install --client claude --write --trust --profile validation
rigel mcp install --client codex --scope project --write --trust --profile validation
```

## From an empty folder

Create an empty repository, open your assistant in it, and say:

```text
Set up Rigel validation for this repo.
```

With no project there, the assistant calls `create_project` (it only works in that folder, never
in your home folder; the new project is trusted only after you restart the server with `--trust`
in a project-scope config),
reads the guide with `validation_guide`, then adds the requirements and tests below, all
through MCP tools. You never run `rigel new` yourself.

Secrets stay out of the model's context: Rigel injects them when it sends. Put them in the
OS keychain or in `RIGEL_SECRET_<NAME>` variables of your shell; the assistant sees names
only.

## Start a conversation

The server offers `validation_guide` as a tool, a prompt and a resource (some assistants cannot
call prompts, so the tool is the one to rely on), with the platform (`databricks`, `aws`,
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
2. `create_project` if needed, then `add_requirement` for each requirement.
3. `create_test_case` for each test (automated, or manual with `instructions`), always with
   `verifies`, `phase` and `expected` (`create_cross_test` takes the same). IQ, OQ and PQ go in
   their own folders, and `set_folder_order` makes them run in that order. Inside a folder a
   new item is appended after the existing ones (creation order is run order); pass `seq` to
   place a manual step elsewhere.
4. `traceability` and `validate`: every requirement covered, no problems.
5. Runs one test at a time against a non-production environment to see that it can pass,
   and uses `prove` to see that it can fail.
6. Stops, and tells you to open a pull request.

Good to know:

* A project created in the session is untrusted. `run_protocol` and `protocol_status` need
  you to restart the MCP server with `--trust-project`, for example with
  `rigel mcp install --client <x> --scope project --trust --write`.
* `set_env_var` writes plain variables (URLs, ids, regions) into an environment file. It
  refuses anything that looks like a secret and production environments. Secrets go in the
  vault with the app or `rigel secrets`, or `RIGEL_SECRET_*` in CI.
* Assertions can compare with a saved value (`equals_var`) or require a difference
  (`not_equals`, `not_equals_var`). `distinct_from_vars` requires a value to differ from several
  saved values, and `all_distinct_vars` (for example `["id_a", "id_b", "id_c", "id_d"]`) checks
  that saved ids are all different from each other; both fail when a value was never saved.
* **The assistant asks before it changes data.** A `POST`, `PUT`, `PATCH` or `DELETE`, a
  database write or a message publish it starts outside the protocol run appears as a question
  in your chat, naming the method, host, path and environment (never the body or a secret).
  A folder run asks once and says how many writes it contains; what you approve is all it may write. Decline and nothing is sent. If
  your client cannot ask, the assistant is told you can allow writes for this server with
  `--allow-agent-writes` (`rigel mcp install --client <x> --allow-agent-writes --write`); it is
  never on by default, and production stays read-only.
* `send_request` sends one request that is not saved, and `delete_item` removes a test file or
  a folder of tests (you review the pull request anyway).
* Folders and items in one folder share a single order: sub-folder `seq` and item `seq` sort
  together, then by name.
* `validate` shows the same traceability warnings as `rigel validate`.
* A person freezes the protocol; the assistant can only read `protocol_status`.

## Review it like code

Open the pull request and read it as you would a protocol someone else wrote:

* Does each requirement say what you mean, with the right source document and risk?
* Does each test really check its requirement? Read the `expected` text and the assertion.
* Is a high-risk requirement covered by an automated test, not only a manual one?
* Is every query `SELECT` only? Is every secret a `{{variable}}`?

Only after the merge do you run the protocol. See
[Run a protocol and keep the evidence](run-and-evidence.md).
