# 0049: MCP tool profiles, `verify_change`, and GUI-safe install paths

- Status: proposed
- Date: 2026-12-18
- Builds on: 0041, 0048

## Context

As Rigel's MCP server grew to cover API exploration, cross-service test authoring, GxP/SOX
validation protocols, fixtures, connections, and audit history (38 tools), advertising every
tool on every session pushed `tools/list` above 42 KB (~10.7K tokens) before an agent made a
single call. Most day-to-day API and E2E coding sessions only need the core explore/author/run/
verify loop; validation protocols need requirements, traceability, fixtures, and reporting.

Three related gaps surfaced in practice:

1. **Context overhead vs. capability:** Teams using Rigel for routine API/E2E verification pay
   for 21 validation and admin tool schemas they never invoke, while regulated validation
   sessions (ADR 0048) need the complete validation + authoring + fixture surface.
2. **Change-scoped verification:** After editing repository files, agents either ran the entire
   collection blindly or hand-picked individual requests, risking broken multi-step `save`
   chains or accidental writes.
3. **GUI client launch reliability:** `rigel mcp install` wrote bare `"command": "rigel"` for
   every client. On macOS, desktop GUI apps (`antigravity`, `cursor`, `vscode`) launched from
   Finder/Spotlight often lack `~/.local/bin` on `PATH`, so user-scope configs failed to start.

## Decision

1. **Three explicit MCP tool profiles (`--profile core|validation|all`, or `RIGEL_MCP_PROFILE`):**
   - `core` (17 tools, CLI default): essential explore, author, run, prove, and `verify_change`
     workflow (`create_project`, `project_overview`, `list_collections`, `list_requests`,
     `describe_request`, `list_environments`, `run_request`, `send_request`, `get_response`,
     `run`, `run_collection`, `create_item`, `update_item`, `create_cross_test`, `validate`,
     `prove`, `verify_change`).
   - `validation` (34 tools): `core` plus every tool required by GxP/SOX validation and the
     ADR 0048 agent-parity workflow (`validation_guide`, `list_requirements`, `add_requirement`,
     `update_requirement`, `create_test_case`, `traceability`, `run_protocol`,
     `protocol_status`, `verify_evidence`, `render_report`, `set_env_var`, `set_folder_order`,
     `delete_item`, `summarize`, `start_fixtures`, `reset_fixtures`, `stop_fixtures`).
   - `all` (38 tools, `McpConfig::with_defaults` default for library backwards compatibility):
     `validation` plus `create_connection`, `test_connection`, `history`, `coverage`.
   - **Explicit classification rule:** Every registered MCP tool must be listed in exactly one
     of `CORE_TOOLS`, `VALIDATION_ONLY_TOOLS`, or `ALL_ONLY_TOOLS` (enforced by unit test so no
     new tool silently falls through).
   - **Coherent surface:** `list_tools`, `call_tool`, `get_info` instructions, `list_prompts`/
     `get_prompt`, `list_resources`/`read_resource`, and empty-project messages all follow the
     active profile. Calling a disabled tool returns an actionable error naming `--profile
     validation` or `--profile all`.
   - **Migration:** Existing CLI configs that invoke bare `rigel mcp` now receive `core`;
     validation and agent-parity setups pass `--profile validation` (or `--profile all`, or set
     `RIGEL_MCP_PROFILE=validation`).
   - **Guided setups register `all`:** the desktop app's Connect button and the install
     scripts' "Connect Rigel?" step write `rigel mcp --profile all`, so an assistant connected
     the easy way can run everything the app can (validation included). The scripts pass the
     flag only when the installed release knows it. An entry without `validation` or `all`
     shows as "Connected (core tools only)" in the app. The validation guide's install
     commands pass `--profile validation`. `core` stays the default of bare `rigel mcp` for
     hand-written configs.

2. **`verify_change` (in `core`):**
   - Maps changed file paths or endpoint/table/topic keywords (`paths`) against saved request
     paths, folders, names, URLs (templates stripped), SQL, Kafka topics, message sources, gRPC
     service/method, and WebSocket URLs.
   - Expands any match inside a folder to the whole folder so cross-service `save` chains stay
     intact and execution matches `prove`'s folder scope.
   - If nothing matches specifically, returns available folders and requests without running
     anything blindly.
   - Executes matched folders/items through `execute_with` (identical agent policy, governance
     guard, rate limiter, session-start hosts, write-approval elicitation, and redaction path as
     `run`). When `prove = true` (trusted, non-production, passing run), fault-tests each
     matched folder via `do_prove` (which re-runs the matched folder's approved writes per fault
     variant and prompts for write approval separately from the initial run) and records
     per-folder errors without discarding the `run` result.

3. **GUI user-scope absolute-path exception for `rigel mcp install`:**
   - Project-scope configs (`--scope project`) always stay portable (`"command": "rigel"`) so
     they can be committed to git.
   - User-scope configs (`--scope user`) for desktop GUI clients (`antigravity`, `cursor`,
     `vscode`) resolve `command` to an absolute installed `rigel` executable path (preferring
     the matching symlink on `PATH` / `~/.local/bin` / Homebrew dirs before falling back to
     `current_exe`, so `cargo run` does not persist `target/debug/rigel`).

4. **Server identity:**
   - `RigelMcp::get_info` sets `server_info` to `Implementation::new("rigel",
     env!("CARGO_PKG_VERSION"))` with title `"Rigel"`, replacing `rmcp`'s default identity.

## Consequences

- Default CLI sessions cut `tools/list` by ~47% (~5K tokens saved per session), guarded by
  absolute byte-budget assertions in tests (`core <= 24,000`, `all <= 44,000`).
- Validation and agent-parity installs explicitly opt in with `--profile validation`, while
  library callers of `McpConfig::with_defaults` remain backwards compatible (`ToolProfile::All`).
- Every new MCP tool requires an explicit profile decision at authoring time.
