# 0048: Agent parity: an agent with only the MCP server can build and check a whole protocol

- Status: proposed
- Date: 2026-12-16
- Builds on: 0041

## Context

ADR 0041's promise is that a team's own AI assistant writes the requirements and test cases
through Rigel's MCP server, and people approve and run them. A capability that exists in Rigel
but that an agent cannot discover, write or check over MCP does not meet that promise: the agent
falls back to the CLI, hand-written files, or guessing.

On 2026-12-16 an agent (Claude Code) built an IQ/OQ/PQ protocol for an external tool, a
PowerShell compliance kit, with Rigel's MCP server. These are the places where it had to leave
MCP or guess. None is specific to that tool.

| # | What happened | Why it matters |
|---|---|---|
| 1 | `create_project` refused because the MCP server had started in the user's home folder, even with `dir` naming a folder inside it. The agent used the CLI and wrote every file by hand. | Assistants are often started outside any repository. The rule protects against walking the home folder, not against creating one named folder. |
| 2 | The Python sandbox's limits (only `json` importable, no `open`) were not in the guide. The agent learned them by writing a throwaway test that tried each import. | Wasted runs. An agent may also design a whole protocol around something the sandbox refuses. |
| 3 | The secret scanner refused a query parameter named `continuationToken` whose value (`'2026-12-03%7C1'`) is a short, low-entropy paging cursor, not a credential. The agent moved the value into a script variable to get past it. | False positives teach agents to route around the scanner, which is worse than the false positive. |
| 4 | `create_cross_test` steps have no `params` or `[auth]`, so the agent wrote raw TOML through `create_test_case` instead. | Two ways to write the same thing, and the structured one is incomplete. |
| 5 | A stateful mock (a throttle that answers 429 once) had to be restarted by a person before every run. MCP has no tool to start or reset test services, though the CLI has `rigel mock` and `rigel services`. | A protocol that needs a fixture cannot be run end to end by the agent or by CI from MCP alone. |
| 6 | `rigel run` takes `--folder`, but `rigel prove` takes the folder as its path argument. | Small, but agents copy flags between commands. |

## Decision

1. **Parity rule:** every capability that a protocol can use ships with all four of:
   - a section in `rigel://docs/file-format` or `validation_guide`;
   - `validate` checks with a fix hint;
   - MCP authoring support (structured fields in the create tools, not only raw TOML);
   - one worked example.
   
   This applies to ADRs 0044 to 0047 and to every later feature.
2. **Fix the six gaps above:**
   1. `create_project` with an explicit `dir` inside the home folder is allowed after the user
      confirms it in the client (MCP elicitation, or the client's own approval). Creating a
      project *at* the home folder or a filesystem root, and discovery in or above home, stay
      refused.
   2. The sandbox's allowed modules and missing builtins are listed in the guides, and
      `validate` reports a disallowed import or `open()` statically (see 0046).
   3. The secret scanner weighs the value as well as the key name: a short, low-entropy value
      under a paging-style name (`continuationToken`, `cursor`, `nextPageToken`) is not a
      credential.
      - A person, never an agent, can mark a specific field as not secret in review, through a
        reviewed file.
      - Every override shows in `validate`.
   4. `create_cross_test` steps gain `params` and `auth`, with the same validation as items.
   5. **Fixtures:** folder `setup` and `teardown` may start, reset and stop Rigel's own test
      services (`rigel mock` from saved examples or an OpenAPI spec, and the `rigel services`
      stack). The MCP server gains tools to do the same.
      - Only Rigel's own services, never arbitrary programs. The sandbox stays closed.
      - A protocol can then bring up its fixtures itself, and a stateful scenario starts fresh
        on every run.
   6. `rigel prove` accepts `--folder` like `rigel run`.
3. **Acceptance check:** a reference scenario is kept in the repository: a small external
   system with a mock, plus a requirements list. An agent given only the MCP server must
   produce a protocol that validates clean and whose automated steps pass and survive
   `rigel prove`:
   - with no CLI fallback;
   - with no hand-written files outside the create tools;
   - with no throwaway probe runs.
   
   It runs before each release.

## Consequences

- Features take slightly longer to ship, because docs, validation and the MCP surface are part
  of "done".
- The reference scenario becomes the regression test for agent usability, which no unit test
  covers today.
- Items 1 and 3 touch security boundaries. Each gets its own audit entry before release.
