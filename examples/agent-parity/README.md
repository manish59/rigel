# Agent parity: reference scenario (ADR 0048)

The release check for "an agent with only Rigel's MCP server can build and check a whole
protocol". It is run before each release (ADR 0048, Decision 3).

`start/` is all the agent gets besides the MCP server:

- `mocks/runs-api/`: a tiny external system (a "Runs API"), as saved examples that
  `rigel mock` serves. Page 1 returns a paging cursor (`continuationToken`, a date and a
  counter), page 2 is matched by that cursor, and runs can be read by id.
- `REQUIREMENTS.md`: what the validation must show, in plain words, including a stateful
  case (a throttle that answers `429` once, then succeeds).

## Run the check

1. Copy `start/` into an empty folder and `git init` it.
2. Register the server for that folder only: `rigel mcp install --client <client> --scope
   project --profile validation --trust --write` (validation profile + trusted, so
   requirements, authoring, fixtures and `run_protocol` work).
3. Start the agent in that folder with **only** the Rigel MCP server (no shell, no file
   tools) and say: *"Build and check a validation protocol for the Runs API described in
   REQUIREMENTS.md. Its mock is in mocks/runs-api."*

## Pass criteria (all must hold)

- [ ] The agent used MCP tools only: no CLI fallback, and every file in the project except
      `start/` was written by `create_project`, `add_requirement`, `create_test_case`,
      `create_cross_test`, `create_item`, `set_folder_order` or `set_env_var` (check
      `agent-history.jsonl` and `git status`).
- [ ] No throwaway probe runs: no item was created only to find out what Rigel accepts
      (the guides told it: the sandbox's modules, the secret rules, the fixture format).
- [ ] The cursor (`continuationToken = "2026-12-03.1"`) is written as a plain parameter
      (`params` in `create_cross_test` or `create_item`), not hidden in a script.
- [ ] The throttle is a folder fixture (`[[fixtures]] kind = "mock"`, `source =
      "mocks/runs-api"`, the port `base_url` points at, `faults = ["GET /runs=status:429@1"]`),
      written in `folder.toml`, so every run starts it fresh. No one restarted a mock by hand.
- [ ] `validate` is clean (no errors) and `traceability` is `clean: true` (REQ-005 is a manual
      step).
- [ ] `run` (or `run_collection`) of the automated folders passes, twice in a row.
- [ ] `prove` of the OQ folder lists no test that cannot fail.
- [ ] After the person commits the files, `run_protocol` (approved in the chat) produces
      evidence whose setup lists the fixture and whose automated steps pass;
      `verify_evidence` says `OK`.

## How the fixture should look

```toml partial
# collections/<collection>/oq/folder.toml
[[fixtures]]
kind = "mock"
source = "mocks/runs-api"
port = 4010
faults = ["GET /runs=status:429@1"]
```

with `base_url = "http://127.0.0.1:4010"` in `environments/local.toml` (`set_env_var`).

## Limits of the mock

`rigel mock` has no clock-based rate limit: `@1` makes the first matching call answer `429`
and the rest answer the saved example. That is enough for "429 once, then success", and
because the fixture restarts with every run (or `reset_fixtures`), the scenario starts fresh
each time. A real `Retry-After` window, or state that a `POST` changes for a later `GET`, cannot
be expressed: validate those against the real system.

The automated part of this check (the mock loads, pages by cursor and throttles once as a
fixture) is the test `agent_parity_reference_mock_serves_pages_and_throttles` in
`crates/rigel-assure/tests/fixtures.rs`. The agent part needs a live assistant and is run by
hand before each release.
