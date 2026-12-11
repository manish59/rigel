# Validation protocols over MCP (ADR 0041)

## Why

A team's own AI assistant reads their code and infrastructure, writes validation test cases
through Rigel's MCP server, a person approves them in a git pull request, and Rigel runs them
(automated and manual) and produces evidence for GxP / SOX review. Target systems: data
platforms (Databricks, AWS, Snowflake, Postgres/MySQL).

## End-to-end flow (the acceptance test for the whole feature)

1. `rigel mcp install --client claude|vscode|gemini` prints or writes the client config.
2. The agent calls `validation_guide` (prompt) and `project_overview`, reads the user's repo,
   then `add_requirement` × N and `create_test_case` × N (automated + manual), linking each test
   to requirements.
3. `traceability` shows every requirement covered; `rigel validate` is clean.
4. The user opens a PR; a reviewer approves; it merges.
5. `rigel protocol run <project> --env qa --tester "Name"` (or the desktop Protocol screen)
   runs automated steps, then the tester completes manual steps in the app.
6. The evidence folder holds report.html, evidence.json, captures and SHA256SUMS;
   `rigel protocol verify <dir>` re-checks the hashes.

## Lanes (max 2 at a time)

| Lane | Scope | Owns | Depends on |
|---|---|---|---|
| V1 model | `requirements.toml`; item keys `verifies`, `risk`, `phase`, `expected`; `manual` item kind; traceability computation; `rigel validate` checks | crates/rigel-model, crates/rigel-assure (traceability), crates/rigel-cli validate | — |
| V2 MCP hardening | SEC-14 loopback bind (`--allow-remote` to override); audit log records the MCP client name from the handshake plus a per-session id, agent-supplied name only as a label; docs/features.toml tool count | crates/rigel-mcp, crates/rigel-cli/src/cmd_mcp.rs, SECURITY.md | — |
| V3 evidence | `rigel protocol run` / `verify`; evidence writer (HTML, JSON, captures, SHA256SUMS); git commit + clean-tree check (shell out to `git`, no in-app git); deviations; dry-run label | new module in crates/rigel-assure (or rigel-engine run_store), crates/rigel-cli | V1 |
| V4 MCP tools | `add_requirement`, `update_requirement`, `create_test_case` (automated or manual, linked), `traceability`, `run_protocol` (returns summary + evidence path), `validation_guide` prompt with Databricks / AWS / Snowflake / Postgres examples; `rigel mcp install` | crates/rigel-mcp, crates/rigel-cli | V1, V2, V3 |
| V5 desktop | Requirements + traceability view; Protocol run screen with manual step pass/fail, comment, screenshot, tester name; evidence viewer (open folder, verify hashes) | apps/rigel-desktop | V1, V3 |
| V6 examples + docs | examples/validation-databricks, -aws, -snowflake, -postgres (wiremock-backed tests, no network); site guide "Validate a data platform with your AI assistant"; tool-qualification pack | examples/, site/, docs/ | V4 |

Order: V1 ∥ V2 → V3 → V4 ∥ V5 → V6.

## Formats (V1 contract)

```toml
# requirements.toml (project root)
[[requirement]]
id = "REQ-001"
text = "Orders table never holds two rows with the same order_id."
risk = "high"            # low | medium | high
source = "URS v2 §4.1"   # free text, optional
```

```toml
# in any request / step / manual item
[validation]
verifies = ["REQ-001"]
risk = "high"
phase = "OQ"             # IQ | OQ | PQ
expected = "Query returns zero duplicate order_id values."
```

```toml
# collections/.../05-check-dashboard.manual.toml
kind = "manual"
name = "Dashboard shows yesterday's totals"
instructions = """
1. Open the Finance dashboard in prod.
2. Compare the total with the evidence from step 04.
"""
[validation]
verifies = ["REQ-007"]
phase = "PQ"
expected = "Totals match to the cent."
```

Evidence record (evidence.json): protocol name, commit, clean_tree, env, tester, started/ended
(UTC), tool version, steps[{path, kind, verifies, expected, result: pass|fail|skipped,
actual summary, capture files, manual: {tester, at, comment, screenshot}}], deviations[],
traceability[{requirement, tests, status}], and the manifest covers every file.

## Rules

- No new dependencies. No network in tests (wiremock). No secrets in evidence (reuse redact).
- Production stays read-only; protocol runs never enable writes on a prod environment.
- Evidence files are written once; a re-run makes a new folder (timestamp + short commit).

## Done when

The end-to-end flow above passes in a test (scripted MCP client against wiremock-backed
Databricks and Postgres fixtures), the desktop QA case runs a protocol with one manual step,
and `cargo nextest run --workspace` is green.
