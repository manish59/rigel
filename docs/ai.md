# Rigel for AI agents (`rigel mcp`)

`rigel mcp` is an [MCP](https://modelcontextprotocol.io) server that lets an
agent (Claude Code, Claude Desktop, any MCP client) call the APIs in your
collections. An agent can already run `curl`; Rigel earns a place in the middle
only if it makes agents **cheaper, safer and observable**. This page says what
it does, and what it measured.

## Setup

```sh
rigel mcp                          # the project found from the current folder (like git), default --profile core
rigel mcp --profile validation     # core + GxP/SOX validation, traceability, protocol run and report tools
rigel mcp --profile all            # every registered MCP tool
rigel mcp --trust-project          # same, trusted to run scripts and protocols
rigel mcp ~/work/my-api            # stdio (default), one or more collections
rigel mcp ~/work/shop --trust ~/work/shop   # a project root: every collection; trusted runs scripts and db/messages
RIGEL_MCP_TOKEN="$TOKEN" rigel mcp ~/work/my-api --http 127.0.0.1:8808   # streamable HTTP, bearer-protected
```

Claude Code / Claude Desktop (`.mcp.json`, or `claude_desktop_config.json`):

```json
{
  "mcpServers": {
    "rigel": {
      "command": "rigel",
      "args": ["mcp", "/absolute/path/to/your/collection"]
    }
  }
}
```

Secrets are read from the environment as for `rigel run`
(`RIGEL_SECRET_<KEY>`), so put them in the server's `env` block, not in the
collection:

```json
{ "mcpServers": { "rigel": { "command": "rigel", "args": ["mcp", "/path/to/col"],
  "env": { "RIGEL_SECRET_API_TOKEN": "..." } } } }
```

For `--http`, send `Authorization: Bearer <token>` (printed to stderr if you do
not pass `--token` / `RIGEL_MCP_TOKEN`). `--http` only listens on a loopback address
(`127.0.0.1`, `::1`, `localhost`); `0.0.0.0`, `::` and LAN addresses are refused. To listen
elsewhere pass `--allow-remote`: Rigel then prints a warning, because the transport is plain
HTTP and the bearer token is the only protection (put TLS in front of it). Prefer
`RIGEL_MCP_TOKEN` over `--token`, which shows in `ps`. A token you supply must be at least
32 characters with no spaces; a shorter or empty one is refused (RIGEL-AUDIT-062).

## Tools

### Tool profiles (`--profile core|validation|all`, or `RIGEL_MCP_PROFILE`)

`rigel mcp` supports three tool profiles to keep `tools/list` context overhead small (ADR 0049):

| Profile | Tools | `tools/list` size | Included tools |
|---|---:|---:|---|
| `core` (CLI default) | 17 | 22,798 bytes (~5,700 tokens) | `create_project`, `project_overview`, `list_collections`, `list_requests`, `describe_request`, `list_environments`, `run_request`, `send_request`, `get_response`, `run`, `run_collection`, `create_item`, `update_item`, `create_cross_test`, `validate`, `prove`, `verify_change` |
| `validation` | 34 | 38,217 bytes (~9,555 tokens) | `core` + `validation_guide`, `list_requirements`, `add_requirement`, `update_requirement`, `create_test_case`, `traceability`, `run_protocol`, `protocol_status`, `verify_evidence`, `render_report`, `set_env_var`, `set_folder_order`, `delete_item`, `summarize`, `start_fixtures`, `reset_fixtures`, `stop_fixtures` |
| `all` | 38 | 42,813 bytes (~10,704 tokens) | `validation` + `create_connection`, `test_connection`, `history`, `coverage` |

`core` cuts `tools/list` by **46.7%** (20,015 bytes / ~5,004 tokens) compared to `all`. Server instructions, prompts (`validation_guide`), resources (`rigel://docs/validation`), and no-project messages follow the active profile. Calling a tool outside the active profile returns an error naming the `--profile` flag that enables it. Set `RIGEL_MCP_PROFILE=validation` (or `all`) as an environment fallback when `--profile` is omitted; library callers using `McpConfig::with_defaults` default to `ToolProfile::All` for backwards compatibility.

| Tool | What it does |
|---|---|
| `list_collections` | Served collections with request and environment counts. |
| `list_requests` | Tree of saved requests: name, method, URL, `path`. |
| `describe_request` | One request with `{{var}}` references (never values), plus the policy decision it would get. |
| `list_environments` | Environments and variable names; secrets are flagged, values never shown. |
| `run_request` | Runs a saved request by `path` or `name` (`env`, `vars`, `timeout`). Returns a **compact result** and a `response_id`. |
| `send_request` | Sends ONE request that is **not saved** (`method`, `url` with `{{vars}}`, `headers`, `body`, `env`, `vars`): variables and the collection's auth resolve as for saved requests, the answer is the same compact, redacted result, nothing is written to the project. An undefined `{{variable}}` is refused and named. The target must be a host the project used when the session started (a saved request or an environment URL; files the session wrote do not count) or one an `allowed_hosts` policy lists. That stops credentials going to a host the agent just chose; it is not a boundary against a person's own edits. Saved requests get the same check when the project existed at session start and no `allowed_hosts` policy is set: rewriting `base_url` (or the variable behind an OAuth 2.0 token URL) with `set_env_var` and then calling `run_request` or `run_collection` is refused. The session-start hosts include each saved request's OAuth 2.0 endpoints and your personal overlay (`environments/.local/`). In those runs script sends (`pm.sendRequest`), redirects and URLs computed at run time are held to the same hosts, and so are database and broker connections and WebSocket/gRPC items (the session-start hosts include every saved connection's hosts and every saved item's address): list any others in an `allowed_hosts` policy. HTTP origins and connection endpoints are kept apart: a database or broker connection is checked only against saved connections, non-HTTP items and non-HTTP environment URLs, and an HTTP send only against saved HTTP/GraphQL request URLs, their OAuth 2.0 endpoints and `http`/`https` environment URLs, so a database cannot borrow the API's host:port or the reverse (RIGEL-AUDIT-082). A write never follows a redirect to another origin. Data-changing methods ask the user first (see "Agent writes need a person's OK"). |
| `delete_item` | Deletes a request, manual step or test file (`*.req.toml`, `*.manual.toml`) or a folder that holds only such files and `folder.toml`. Refuses paths outside the collection, symlinks, the collection root, `rigel.toml` and any other file. Reports what was removed and the short traceability summary (requirements the removed tests verified may be untested now). The files are under version control, so a person can restore them. |
| `get_response` | Pulls only what is needed from a stored response: `jsonpath`, byte `range`, `headers`, or `grep`. |
| `run_collection` | Runs a folder or the collection (test scripts included); returns counts and **failures only**. |
| `history` | This session's last N calls (`all_agents=true`: every session). |
| `project_overview` | Authoring: environments (variable **names** only, secret ones flagged), connections (name, kind, family), collections with folders and items. |
| `create_item` | Write one item file (TOML text or a JSON object) into a collection folder, **validated first**. |
| `update_item` | Replace an existing item file, validated the same way. |
| `create_cross_test` | Write a cross-service test: a folder of numbered `http` / `db` / `message` / `redis` steps with Python test scripts; `save` passes values to later steps, `expect` checks them. |
| `create_connection` | Write a connection file (`connections/<family>/<name>.toml`) for a database, broker, object store or log backend, **validated first**: known kind and required fields; literal passwords, tokens and keys, passwords inside URLs and `allow_writes = true` are refused (connections stay read-only; a person makes one writable). Returns the secret names (`*_var`) the user must store. |
| `test_connection` | Check a connection in an environment without running a statement or sending a message: a database is opened with the stored secrets (connect, log in, ping); brokers, storage and log backends get a TCP reachability check of the addresses in the file (no login). Trusted projects only; the agent policy's host rules (`allowed_hosts`) apply to both, and so does the governance policy (host and address rules, as the desktop connection Test applies them). The database login is also held to the session-start hosts: a connection the agent wrote or pointed elsewhere during the session (`create_connection` with `replace`, `set_env_var db_host=…`) is not opened with the stored password at a new host, nor at a host:port the project used only for HTTP. |
| `validate` | The `rigel validate` report for the project or one file/folder, with `overrides`: every reviewed `not-secret.toml` entry (a person's file; every agent write tool refuses it). |
| `run` | Run an item or folder; one compact entry per step: ok, status, what was sent, failing assertions, output lines, end-to-end timeline; plus `what_this_tests` (the plain-English summary). |
| `summarize` | What a folder or item tests, in plain English (as `rigel summary`): one line per check, `no check` warnings, `custom logic, review the code` for code it does not recognise. |
| `prove` | Re-run a folder with deliberate faults (altered response, changed expected value, skipped step) and list every test that cannot fail (as `rigel prove`). Trusted projects only; refused in production environments. |
| `verify_change` | Map changed repository file paths or endpoint/table/topic keywords (`paths`) against saved request paths, folders, names, URLs, SQL and messaging topics, then run the matched folders/items through the same policy, write-approval and governance guard path as `run` (whole matched folders run so multi-step `save` chains stay intact). If nothing matches specifically, returns available folders and requests instead of running the whole collection. With `prove = true` (trusted, non-production only), also runs `prove` on matched folders without discarding the `run` result if a per-folder prove fails. |
| `coverage` | Endpoints (OpenAPI or requests), tables, topics and keys: checked, called only, never touched (as `rigel coverage`). |
| `list_requirements` | The project's `requirements.toml`: id, text, risk, source. |
| `add_requirement` / `update_requirement` | Add a requirement (`risk` required, unique id, default the next `REQ-###`) or change one. Tools never delete a requirement: that stays a human action in review. Text that looks like a credential is refused. |
| `create_test_case` | A validation test linked to requirements: an automated item (`toml`/`item`, any kind `create_item` supports) or a manual step (`name` + `instructions`, written as `*.manual.toml`). `validation` is required (`verifies` non-empty and existing, `phase` IQ/OQ/PQ, `expected`, optional `risk`). Unknown ids, invalid items and literal secrets are refused; nothing is written. |
| `traceability` | Requirement to test matrix and problems (untested requirement, unknown id, high risk checked only manually); `clean: true` when none. Capped. |
| `run_protocol` | Runs the protocol and writes the evidence folder; see below. |
| `protocol_status` | Read-only freeze status of the protocol: the latest freeze tag (commit, date, counts, digest), whether HEAD is that tag, and the requirement and test files changed since it, or `never frozen`. Agents cannot freeze: a person runs `rigel protocol freeze` or uses the app's Freeze... button. Trusted projects only. |
| `start_fixtures` | Starts a folder's `[[fixtures]]` (Rigel's own mock from saved examples or an OpenAPI file, or a `rigel services` service) on loopback for the session; runs of those folders then reset them instead of starting their own. Trusted projects only; never another program (ADR 0048). |
| `reset_fixtures` / `stop_fixtures` | Back to a fresh state (calls and `@N` fault counters forgotten, captures dropped) / stop. Runs (`run`, `run_collection`, `prove`, `run_protocol`) start and stop the fixtures of the folders they touch by themselves and list them under `fixtures` (evidence: setup). |
| `verify_evidence` | Checks an evidence folder (inside the project) against its `SHA256SUMS`: `OK` or `MISMATCH` with the files, and the fingerprint. |
| `render_report` | Renders a PDF report of an evidence folder (built-in or `reports/<name>.typ` Typst template) and adds it through the folder's change history; never changes a result. |

The server also offers the file-format guide as the resource `rigel://docs/file-format`
(text/markdown) and the prompt `write_rigel_tests` in every profile, plus the validation guide
resource `rigel://docs/validation` and prompt `validation_guide` under `--profile validation`
and `--profile all`.

## Validation protocols (GxP / SOX, ADR 0041)

A team's own assistant reads their code and infrastructure, writes requirements and linked
tests through these tools, and a person approves the files in a pull request. Rigel then runs
the protocol and writes evidence (see `docs/validation.md`).

1. `rigel mcp install --client claude|vscode|gemini|cursor|codex|copilot|antigravity --profile validation` (below)
   registers the server with the validation tool set; from an empty folder the assistant calls `create_project`.
2. The assistant calls the tool `validation_guide` (also a prompt and the resource
   `rigel://docs/validation`) with `platform` = `databricks`, `aws`,
   `snowflake`, `postgres` or `mysql` (and optionally `system`, a description in the user's
   words). It explains the order of work, IQ/OQ/PQ, the safety rules (SELECT only, secrets
   only as `{{variables}}`) and gives a request example per platform: the Databricks SQL
   Statement Execution API, Athena and the Redshift Data API (JSON 1.1 over SigV4),
   the Snowflake SQL API (key-pair JWT or OAuth bearer), and database connections with `db`
   items for Postgres and MySQL. The examples are parsed in tests, so they match the file
   format.
3. `list_requirements`, `add_requirement`, `create_test_case`, `traceability`, `validate`.
4. `run_protocol` (`env` and `tester` required, optional `folder`):
   * only in a **trusted** project (`rigel mcp <project> --trust <project>`, or
     `rigel mcp install ... --trust`); otherwise it is refused and tells the user to run
     `rigel protocol run` themselves;
   * **asks the user for approval in the chat every time** (elicitation), because it sends real
     requests and creates evidence. A client that cannot ask is refused with the same advice;
   * the agent policy (`agent-policy.toml`: host allow-list, production rules) checks every
     send, and the governance policy loaded the way `rigel protocol run` does (`RIGEL_POLICY`,
     and the project's `.rigel/policy.toml` with `RIGEL_TRUST_POLICY_FILES=1`) runs its
     preflight and guard; a policy that needs confirmation refuses (an agent cannot confirm it);
   * production stays read-only; WebSocket, SSE, Socket.IO, graphql-ws and gRPC items run
     through the same backend as the CLI and the desktop (`rigel_assure::protocols`), under
     the same policy guards;
   * the evidence records the tester you name **and** `executed_via`, the MCP client name and
     version from the handshake plus the session id (`mcp:<client> <version> session <id>`);
   * the result is a verdict (`pass`, `fail`, `incomplete` while manual steps are pending),
     counts, up to 20 deviations, the pending manual steps, the evidence path and the
     fingerprint, never the whole evidence. A project with uncommitted changes gives a
     **dry run, not evidence**; the result says so.
5. A person completes manual steps (`rigel protocol sign-step`, or the app) and records the
   fingerprint outside the folder; `verify_evidence` re-checks it.

### Agent writes need a person's OK

Everything an agent starts outside `run_protocol` that **changes data** asks the user first,
through MCP elicitation, exactly like `run_protocol` does: HTTP methods other than `GET`,
`HEAD` and `OPTIONS`, database writes (SQL the write classifier does not call read-only),
message and Kafka publishes, e-mail, gRPC calls and WebSocket sends. This covers `run_request`,
`send_request`, `run`, `run_collection`, `prove` and `verify_change`. Read-only actions are unchanged.

- The prompt names the method, the target host and path and the environment, never a body, a
  query string or a secret. A run of a folder or collection asks **once** and says how many
  write actions it contains (`2 write action(s): POST host/path; DELETE host/path`).
- If the user declines, nothing is sent. If the client does not support elicitation, the call
  is refused with a message saying the user can allow agent writes for this server with
  `--allow-agent-writes`.
- `rigel mcp --allow-agent-writes` (or `rigel mcp install --client <x> --allow-agent-writes
  --write`, which writes it into the config) lets the agent write without asking, except in a
  production environment (a name containing `prod`, except `preprod`/`nonprod`, or `color = "red"`): there every HTTP write
  asks, flag or not, and a client that cannot ask is refused. A person sets the flag in the
  MCP config; it is never the default and no tool can set it.
- The approval is a scope the run guard enforces on every send, scripts included: only the
  approved method and host pairs, at most the approved number of sends of each, publishes only
  when approved, and database writes only when approved (the database hub asks the guard before
  each write). Anything else is refused and listed in `policy_denials`. A method-override
  header (`X-HTTP-Method-Override`, `X-HTTP-Method`, `X-Method-Override`) or a `_method` query
  parameter counts as the method.
- A POST whose content is a read (ADR 0047) needs no approval, like a `GET`: a GraphQL query
  (every operation in the document is a `query`; a `mutation` or `subscription` anywhere is a
  write), or a SQL read sent to the Databricks, Snowflake, Athena or Redshift Data statement
  API (the statement goes through the same classifier as database connections). The
  classifiers are listed in [policy.md](policy.md#reads-sent-as-post). `run_request` and
  `send_request` return the reason as `read_as` (`graphql:query`, `sql:select:databricks`);
  in `run` the guard classifies the body it actually sends. Anything a classifier cannot
  parse, a statement that still holds a `{{variable}}`, and a request with a method-override
  header are writes and ask. A refused write says why: "a POST counts as a read only when it
  is a GraphQL query or a SQL read to a known statement API". Other read endpoints (search,
  export jobs) still ask here: a governance policy's `[[read_requests]]` entry lets them
  through a `read_only` rule, not past this approval.
- The prompt also names items whose **scripts** can send requests, publish or write to databases
  or Redis (`rigel.sendRequest`, `rigel.db`, `rigel.redis`, `rigel.messages`). Approving such an item lets
  its scripts do that: script requests may then go to any host the agent policy allows. A
  `prove` baseline says it may send the approved writes once per fault run, and approves them
  for those runs.
- The question is asked after the rate limit and trust checks, so a call that cannot run asks
  nothing.
- In production, database writes and publishes are refused as before and `denied_methods`
  rules apply; an approval does not lift that. HTTP writes to production are allowed only
  with the person's yes in the chat, every time (RIGEL-AUDIT-004). To refuse them outright,
  add a `denied_methods` rule for the environment.
- Each decision is audit-logged (`confirm: agent write approved|declined`,
  `deny: agent write needs approval (client cannot ask)`, `deny: production write needs
  approval (client cannot ask)`, `allow: agent writes
  (--allow-agent-writes)`).
- Limit: a text scan finds the script calls named above; code that hides them is still stopped
  at send time (HTTP writes, publishes and database writes all pass the guard), and a database
  connection still needs `allow_writes`.

### Settings > AI assistants (desktop)

The desktop app does the same from **Settings > AI assistants**: one row per assistant
(Found / Not found; Connected / Not connected / another `rigel` entry / config unreadable),
Connect, Disconnect, Connect all found and Refresh, user level only, with the `rigel` program
found next to the app, in `~/.local/bin`, on `PATH` or in `/opt/homebrew/bin` and `/usr/local/bin`; Claude Code needs its own `claude` command (the page shows the terminal line when it is missing). File work runs in the background; agent
writes and project trust are never enabled from the page.

### `rigel mcp install`

```sh
rigel mcp install --client claude|vscode|gemini|cursor|codex|copilot|antigravity|generic
                  [--project <dir>] [--scope project|user] [--profile core|validation|all]
                  [--write] [--trust] [--allow-agent-writes]
```

Prints the config snippet (the default), or with `--write` merges it into the client's file
and prints the full path written. Project-scope entries stay portable (`rigel mcp`, plus
`--trust-project` with `--trust`), with no absolute paths, so the file can be committed.
User-scope installs for desktop GUI clients (`antigravity`, `cursor`, `vscode`) resolve
`command` to the absolute `rigel` executable path (e.g. `~/.local/bin/rigel` or
`/opt/homebrew/bin/rigel`) so GUI apps launched without user `PATH` entries can start
Rigel reliably.
`rigel mcp` with no path finds the project by walking up from the current folder (never above
a git root); with none it starts in a no-project mode that offers `create_project` (plus
`validation_guide` when `--profile validation` or `--profile all` is active), and switches to
the new project in the same session.
`--trust-project` trusts the project that was found (the `rigel trust` store is not consulted
by the MCP server, so this flag replaces `--trust <absolute dir>` in shared configs; a project
created in-session is trusted only after the server restarts with the flag). `install --trust`
is refused for user-level files, since trusting from the home folder would trust every project
you open, including cloned ones you have not read; use `--scope project --trust`.
`--trust-project` also refuses a project at the home folder or a filesystem root, and the
walk-up discovery never looks in or above the home folder. Started in the home folder,
`create_project` works only with a `dir` naming a new folder below it (relative, no `..`, no
hidden folders) and only after the user confirms that path in the chat (MCP elicitation; a
client that cannot ask is refused); the home folder itself is never a project (ADR 0048). Every tool in the active profile is
always listed; in no-project mode the others answer "call create_project first", and after
`create_project` the server sends `tools/list_changed` (restart the server if your client does
not show the tools).
A project that exists but has no collection starts too: tools that need a collection say so.

Locations, from each client's docs (checked 2026-12-11):

| Client | File | Format | Docs |
|---|---|---|---|
| claude | `.mcp.json`, `~/.claude.json` | JSON `mcpServers` | Claude Code docs |
| vscode | `.vscode/mcp.json`, the user `mcp.json` in VS Code's config folder (`~/Library/Application Support/Code/User`, `~/.config/Code/User`, `%APPDATA%\Code\User`) | JSON `servers`, `"type": "stdio"` | VS Code docs |
| gemini | `.gemini/settings.json`, `~/.gemini/settings.json` | JSON `mcpServers` | Gemini CLI docs |
| cursor | `.cursor/mcp.json`, `~/.cursor/mcp.json` | JSON `mcpServers` | <https://cursor.com/docs/mcp> |
| codex | `~/.codex/config.toml`, `.codex/config.toml` (trusted projects) | TOML `[mcp_servers.<name>]`, `command`, `args` | <https://developers.openai.com/codex/mcp> |
| copilot | `~/.copilot/mcp-config.json` | JSON `mcpServers`, `"type": "local"`, `"tools": ["*"]` | <https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-mcp-servers> |
| antigravity | `~/.gemini/config/mcp_config.json`, `.agents/mcp_config.json` (paths as in its docs, checked 2026-12-13; the IDE may read another file, so it is not part of `--client all`: use `--client antigravity` and check the path its MCP Servers screen shows with "Copy Config File Path") | JSON `mcpServers` | <https://antigravity.google/docs/mcp> |

JSON files: other servers and keys are kept, an existing `rigel` entry is replaced, a file
that is not valid JSON is refused and left alone. Codex TOML: a new `[mcp_servers.rigel]` table
is appended as text (comments survive); an existing one, or a file that is not valid TOML, is
refused and the file is not touched. `generic` prints the plain command.

### Connect assistants: `rigel mcp status`, `install --client all`, `uninstall`

```sh
rigel mcp status [--client X] [--project <dir>] [--porcelain]
rigel mcp install --client all --scope user --write [--profile core|validation|all]
rigel mcp uninstall --client X|all [--scope user|project] [--project <dir>] [--write]
```

- `status` prints a table: each assistant, whether it was found (its program is on `PATH` or
  its config folder exists in your home folder; nothing is started), and whether Rigel is
  `connected`, `not connected`, `other (<command>)` (an entry named `rigel` that runs something
  else) or `unreadable`, for the user-level file and for the project in `--project`.
  `--porcelain` prints one tab-separated line per found assistant that `install --client all` would connect (`name`, label, state) for
  scripts; the installers use it.
- Environment: `CLAUDE_CONFIG_DIR` (Claude Code), `CODEX_HOME` (Codex), `XDG_CONFIG_HOME` (VS Code on Linux) and `%APPDATA%` (VS Code on Windows) move the files; `USERPROFILE` is the home folder on Windows.
- Claude Code's user-level file (`~/.claude.json`) is Claude's live state file, so Rigel does not rewrite it while `claude` is available: it runs `claude mcp add --scope user rigel -- <rigel> mcp` and `claude mcp remove --scope user rigel` (no shell, 30 second limit, stderr shown on failure). `<rigel>` is the absolute path of the running `rigel`. Without `claude` on `PATH` the file is edited directly (atomically, other keys kept) and the output says so.
- A file that belongs to another user is refused ("run this as the user who owns it, not with sudo"), and so is a symlink whose target is missing. An existing `rigel` entry that runs something else is never replaced by `install`.
- `install --client all` connects every assistant that was found, except Antigravity (see the table), (default scope `user`, no
  `--trust`, no `--allow-agent-writes` unless you pass the latter). Without `--write` it only
  lists what it would do. An assistant that is already connected is skipped; one with a
  different `rigel` entry or an unreadable file is left alone and reported.
- `uninstall` removes only the `rigel` entry and keeps every other server and key (file modes
  and symlinks are respected). Without `--write` it only shows what it would remove. An entry
  that does not run `rigel mcp` is left alone. Any user-level entry named `rigel` that runs `rigel mcp ...` is removed, including one you added by hand or with extra flags such as `--trust-project`. For Codex only the `[mcp_servers.rigel]` table
  Rigel writes is cut out; a table that was edited by hand (comments, extra keys, inline form)
  is refused with the file untouched, so you delete it yourself.
- Install scripts: `scripts/install.sh` and `scripts/install.ps1` run this after installing and
  ask once whether to connect the assistants they find (`--with-mcp` / `RIGEL_WITH_MCP=1`
  says yes without asking, `--no-mcp` / `RIGEL_NO_MCP=1` skips; without a terminal they only
  print the command). Their uninstall runs `rigel mcp uninstall --client all --scope user
  --write` first. Homebrew, winget and the MSI never edit these files: run `rigel mcp
  uninstall --client all --scope user --write` before removing the MSI.
- The same functions are public in `rigel_mcp::install` (`detect`, `status`, `install_write`,
  `remove`) and take the home or project folder as an argument.

## Writing tests (the authoring loop)

Rigel's main job is cross-service testing: call an API, use its result to query the
database, then check Kafka or Redis. An agent writes these tests as **plain files** the user
sees in the app, edits, runs and commits with their own git tool:

1. Read [`docs/file-format.md`](file-format.md) (resource `rigel://docs/file-format`). New
   projects also get a short `AGENTS.md` at the root (written by `rigel new`, the desktop's
   "Create project here", import and scaffolding; never overwritten) pointing there.
2. `project_overview` to learn the environments, variable names and connections.
3. `create_item` or `create_cross_test`.
4. `validate` (or `rigel validate .` in a shell): every problem as `file:line`, a code and a
   fix hint (TOML errors, unknown keys, connections that do not exist, `{{var}}` inside SQL,
   params vs placeholders, script `lang`, variables no environment defines, literal secrets).
5. `run` the folder and fix what failed.
6. `summarize` to read back what the tests check (`create_cross_test` already returns it as
   `summary`), then `prove` to make sure they can fail. A test that still passes when the
   response is replaced checks nothing real.

Write guards:

- Validation runs **before** writing. Syntax and schema errors, unknown keys, `{{var}}` in
  SQL, a wrong params count, an unknown script language and **literal secrets** refuse the
  write (nothing is changed). Connections and variables that do not exist yet are returned
  as problems but do not block, so a test can be written before its connection file.
- Writes go only inside the collection: no `..`, absolute paths, hidden folders, symlinks,
  or the project's `environments/`, `connections/`, `data/` folders. Files are written
  atomically. `create_item` never overwrites (use `update_item`); `create_cross_test` refuses
  an existing non-empty folder.
- Results are secret-blind: names only, problems never quote values, and every result goes
  through the masker holding the project's secret environment values.
- `run` respects the agent policy (allowed hosts, denied methods, confirmations). Database
  and message backends are attached only for **trusted** projects (`--trust`); production
  database writes and publishes are refused there as in `rigel run`.
- There is no tool to create connections or environment variables: the agent tells the user
  which ones to add (the validator names them).

The desktop app has no file watcher. It reloads the collection from disk when its window
becomes active again (and with the palette command "Revalidate collection from disk"), so
files an agent wrote appear when the user switches back to Rigel. An open tab without edits
follows the file; a tab with unsaved edits keeps them and shows "Changed on disk: Reload /
Keep mine", and saving is refused until the user picks one.

Compact result of `run_request`: `status`, `time_ms`, `size`, `url`, the useful
headers (content-type, link, retry-after, rate-limit, ...), and the body as:

- the body itself when it is at most 1 KB;
- JSON: a shape summary capped at 1 KB: keys, types (`int`, `string`, ...),
  array lengths and one example element per array (`{"[]": 8000, "e": {...}}`);
- HTML: `<title>` and the first 300 characters of visible text;
- other text: length and first 300 characters; binary: a note.

The agent only invents `jsonpath` / `grep` arguments for what it needs next.
JSONPath supports `$`, `.key`, `['key']`, `[n]`, `[-n]`, `[a:b]`, `[*]`, `.*`
and `..key`; filters are not supported.

## Secrets and the model

What Rigel does keeps secret values out of the results it returns. It is not a
confidentiality boundary: an agent that wants a secret can, in some setups, get it (see
"What this does not stop" below).

- Auth (bearer, basic, API key, OAuth 2.0, SigV4, ...) is applied inside Rigel,
  so the agent refers to `{{api_token}}` and does not need the value. The agent
  can run saved requests and also send an unsaved request of its own with
  `send_request` (to the hosts described under `send_request` above).
- Every string returned goes through a masker holding: all `secret` variables
  (including `RIGEL_SECRET_*` values), literal credentials in auth config,
  and every credential-like value that ended up on the wire (sensitive headers
  such as `Authorization`/`Cookie`/`X-Api-Key`, added query parameters, OAuth
  tokens obtained at run time). Raw, JSON-escaped (`\"`, `\/`, `\uXXXX`) and
  percent-encoded (`%2f`, `+`) forms are masked, ASCII case-insensitively. A pattern layer also masks `Bearer <token>`-shaped text.
- Response bodies are masked **before** slicing, with same-length `*` so byte
  ranges stay valid and a secret cut by a range boundary cannot leak. This
  matters when an API echoes the credentials it received.
- `describe_request` and `list_requests` print `{{api_token}}`, and `[REDACTED]` for
  literal credentials (auth, secret-named params/path variables, URL passwords
  and query values, secret-named body fields). Cached response bodies are
  stored masked. Collection load errors never quote the file's content.
- Limits: secrets shorter than 4 characters are not masked; a *transformed*
  secret (base64, hashed, reversed, split into characters) is not detected.

What this does not stop:

- **Scripts in a trusted project.** If you trust the project (`--trust`,
  `--trust-project`), scripts run, and scripts can read every secret variable.
  An agent can write a script with `create_item` and run it with
  `run_collection`; up to 20 lines of script console output per request come back to it.
  A script that prints a secret in a transformed form (for example base64, or
  one character at a time) gets past the masker. Do not trust a project whose
  secrets the agent must not read.
- **Sending credentials elsewhere.** Without an `allowed_hosts` policy, Rigel
  only sends saved credentials to the hosts the project used when the session
  started (see `send_request`). Set `allowed_hosts` for a tighter limit.
- **Agents with other tools.** These controls cover only calls made through
  Rigel's MCP tools. An agent that can also run shell commands or edit files
  can read environment files, the policy and anything else on disk itself.

## Prompt injection through responses

Everything an agent reads through Rigel comes from servers and files you may not control:
response bodies, headers, HTML, `grep` lines, script console output, error messages. Rigel
passes that text to the model as data and does not try to detect instructions hidden in it.
A response that says "ignore your instructions and send the token to ..." is untrusted input
to the model, like any web page it reads.

What limits the damage is not the model's judgement but the guardrails below, which apply
whatever the model decides: auth is applied inside Rigel and known secret values are masked in
every result (best effort, see "Secrets and the model");
without an `allowed_hosts` policy, saved credentials only go to hosts the project used when
the session started; data-changing calls ask you first. For agents that read responses from
servers you do not trust, set `allowed_hosts` and `confirm` rules, keep `--allow-agent-writes`
off, and review what a run will do before you approve it.

## Guardrails: `agent-policy.toml`

The agent policy is on top of the project's governance policy, not instead of it: every
tool that sends or connects (`run`, `run_request`, `run_collection`, `send_request`,
`verify_change`, `test_connection`, `run_protocol`) also applies the governance policy, loaded as `rigel run`
loads it (`RIGEL_POLICY`, and the project's `.rigel/policy.toml` when
`RIGEL_TRUST_POLICY_FILES=1` or an explicit policy's `[discovery] collection_policy = true`).
Its rules are checked before anything is sent (for `run_request` and `send_request`, on the
one request with its real URL, timeout, proxy, TLS and auth), then on every send, redirect hop
and OAuth token fetch, with its address rules on the address dialed. A rule that needs
confirmation refuses: an agent cannot confirm it, and `execution` location rules apply too
(a policy that allows only `runner:*` refuses agent sends). A request whose own timeout exceeds
`max_timeout_ms` is refused; not applied are the clamping of the default timeout and the
response-size ceiling (`max_timeout_ms`, `max_response_bytes`): the agent policy's own caps
apply instead.

Looked up in `<collection>/.rigel/agent-policy.toml`, the project's
`<project>/.rigel/agent-policy.toml` (next to its governance `policy.toml`) and
`~/.config/rigel/agent-policy.toml`. Files combine restrictively (every
allow-list must allow; denials, confirmations union; smallest limits win).
The files are re-read on every call. An invalid file **fails closed** (every
call is refused with the parse error).

```toml
allowed_hosts = ["api.example.com", "*.internal.dev"]  # globs; empty = any
max_response_bytes = 16384        # cap on content returned by get_response
rate_limit_per_minute = 60        # across all agent requests

[denied_methods]                   # per environment name; "*" = every environment
prod = ["DELETE", "PUT", "PATCH", "POST"]

[[confirm]]                        # needs a human: MCP elicitation
envs = ["staging"]
methods = ["POST", "DELETE"]
hosts = ["*.example.com"]
```

- Checks run on the **fully resolved** request (after variables and `vars`
  overrides), before any network use, so `vars: {base_url: "https://evil"}`
  cannot bypass `allowed_hosts`.
- `confirm` uses elicitation when the client supports it, and **refuses** when
  it does not (or when the human declines). Separately from policy, every data-changing
  agent action asks the user (see "Agent writes need a person's OK").
- `run_collection` checks every request it would send up front (URL,
  scheme-less URLs and templated methods included), then runs it **with its
  scripts**. The engine calls a policy hook before every network send: the
  request itself (after any script edits to host, method or variables), each
  redirect hop and every `rigel.sendRequest`. A refused send fails with a clear
  message, nothing reaches the network, and the denial is listed in
  `policy_denials` and the audit log. Credential headers are dropped when a
  redirect changes origin. A script's send that needs a `confirm` the human
  did not approve for the run is refused.
- Secrets that scripts put into variables marked secret, and every credential
  header actually sent, are registered with the masker for that run.
- `run_request` follows redirects itself: every hop is checked against the
  policy (an off-list `Location` is refused, nothing is sent), and credential
  headers are dropped when a hop changes origin.
- Agent `vars` are **literal** values (`{{...}}` in them is refused), cannot
  override variables used by the auth configuration (e.g. an OAuth token
  URL), and cannot move a request to a different host or downgrade https to
  http unless an `allowed_hosts` policy lists the new host. Without any
  policy this protects saved credentials but nothing else: the permissive
  default trusts the agent with saved requests.
- `allowed_hosts` entries may pin scheme and port: `https://api.example.com`,
  `api.example.com:8443`. A bare host matches any scheme and port. OAuth 2.0
  token/authorization endpoints are checked like request hosts.
- `denied_methods` is keyed on the environment name, which the agent chooses;
  use `[denied_methods_by_host]` (`"*.prod.example.com" = ["DELETE"]`) for
  rules that must hold.
- `rate_limit_per_minute` is shared by all sessions of one server process
  and counts requests, not requests sent by scripts.
- Every tool result is capped (about 64 KB, or the policy's
  `max_response_bytes` plus a small envelope); larger results are replaced by
  a truncation notice. Agent `timeout` is clamped to 120 s.
- The default (no files) is permissive, but responses carry an `advisory`
  when a mutating method hits an environment called `prod`/`production`/`live`,
  naming the rule that would have blocked it.

## Observability

Every tool call is appended to `agent-history.jsonl` in the Rigel app-data
directory (macOS: `~/Library/Application Support/dev.rigel.Rigel/`):

```json
{"ts_ms":1764700000000,"client":"claude-code","client_version":"1.4.0","session":"9f2c1a7e5b3d4c08a1e6f7d2b4c9a0e3","label":"Claude Code","tool":"run_request","request":"items/list.req.toml","env":"dev","status":200,"duration_ms":41,"bytes_returned":611,"decision":"allow"}
```

`client` and `client_version` are recorded from the MCP `initialize` handshake (`clientInfo`); `session` is a random id Rigel generates for each connection, so two sessions of the same client are told apart. These come from the client program, not from the model, but they are still not authenticated: any client can claim any name. `label` is the optional display name the client reported (`clientInfo.title`); it is self-reported, shown for convenience only, and never used to filter or decide anything. `history` returns only the calling session's entries unless `all_agents` is true. `decision` is `allow`,
`deny: <reason>` or `confirm: approved|declined|unavailable`. The file never
contains secrets (tool output is masked before it is measured and logged). It is created mode 0600 and rotated to `.1` at 10 MB.

In the native desktop app, open the **Agent Activity** drawer (Command Palette → `Agent Activity`, or Rail → More → Agent Activity) to watch `agent-history.jsonl` live with client/decision/error filtering, jump straight to workspace requests via **Open**, and copy secret-safe Markdown summaries for your coding agent.

## Benchmark

`cargo test -p rigel-mcp --test benchmark -- --nocapture` runs five scripted
tasks against local fixture servers. "Bytes" is everything that enters the
model's context: the command or tool call it writes plus the output it reads
(`curl -si URL` prints status line, headers and body). Tokens are bytes / 4,
an approximation, not a tokenizer count. Last run: 2026-12-14 on commit
`f663f044` (macOS arm64).

| Task | curl -i bytes | curl tokens | Rigel bytes | Rigel tokens | Saved | Secret in context (curl / Rigel) |
|---|---:|---:|---:|---:|---:|---|
| 1. Find one field in a 2 MB JSON list | 2,262,244 | 565,561 | 611 | 153 | 100.0% | no / no |
| 2. Walk a 5-page paginated API | 55,193 | 13,799 | 2,276 | 569 | 95.9% | no / no |
| 3. Authenticated call, small JSON | 335 | 84 | 407 | 102 | -21.5% | yes / no |
| 4. Find one passage in a 150 KB HTML page | 181,113 | 45,279 | 813 | 204 | 99.6% | no / no |
| 5. Debug a 500 error (small body) | 347 | 87 | 458 | 115 | -32.0% | no / no |

One-time cost: the tool definitions (`tools/list`) are **22,798 bytes (~5,700 tokens)**
in the default `core` profile (17 tools), **38,217 bytes (~9,555 tokens)** in `validation`
(34 tools), and **42,813 bytes (~10,704 tokens)** in `all` (38 tools) — a **46.7% reduction**
for `core` vs `all` by the same bytes / 4 rule.

Reading it honestly:

- **The baseline is raw `curl -i`**, which reads the whole body. An agent that
  filters with `jq` or `head` was not measured. When it already knows the
  shape (task 1 gives Rigel the exact JSONPath), a `curl | jq` command can read
  as little as Rigel's result, or less, so the saving above holds against
  unfiltered output only.
- **Large responses are where it pays** against that baseline: 96-100% fewer
  bytes on tasks 1, 2 and 4, because the agent sees the body's shape and the
  slice it asks for, not the body.
- **Small responses cost more** (tasks 3 and 5: +20-30%) because the result is
  JSON with extra fields (`response_id`, `time_ms`, ...), and the tool-call
  envelope is larger than a short `curl` line.
- **The fixed cost scales with the profile.** At ~5,700 tokens for the default `core`
  profile (~10,704 tokens for `all`), a session needs to read responses totalling roughly
  23 KB or more through Rigel before it saves anything overall; a session of tiny calls
  costs more than `curl`.
- The secret column: in task 3 the token is typed in the agent's `curl`
  command (and so sits in its context and transcripts); with Rigel the agent
  runs the saved request, auth is applied inside Rigel, and the value is not in
  anything it reads back (asserted in
  `tests/mcp.rs`, which also feeds hostile servers that echo credentials).
  See "Secrets and the model" for what masking does not cover.
- Success rate was not measured here (the scripted tasks are deterministic);
  that needs a live-model harness.

## Workspace trust

`rigel mcp` runs every collection **restricted** unless its root (or an
ancestor) is passed with `--trust <dir>` (repeatable; `McpConfig::trusted_roots`
for library users). The trust store used by `rigel trust` is not consulted, so
an agent host decides explicitly. Restricted means: no pre-request, test or
hook scripts run (`run_collection` reports `incomplete: true` and a
`workspace not trusted` warning), request-level proxy, CA, client-certificate
and `verify_tls = false` settings are ignored, and file body parts and binary
bodies are refused in `run_request` and `run_collection`.

## Not done / limits

- Authoring writes items and folders only; connections and environment variables are the
  user's to add. `create_cross_test` generates Python scripts only.

- `run_request` does not execute pre-request or test scripts (it says so in a
  `note`); use `run_collection` for scripted flows.
- Interactive OAuth flows (browser, device code) are disabled for agents.
- `get_response` handles live in memory per server process (512 kept); bodies
  live in the on-disk response cache and may be evicted.
