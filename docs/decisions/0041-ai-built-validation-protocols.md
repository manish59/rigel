# 0041: AI-built validation protocols over MCP (GxP / SOX)

- Status: accepted
- Date: 2026-12-10
- Supersedes, in part: 0016 (MCP work moves back into 1.0 for this feature only)

## Context

The owner wants one remaining feature before 1.0: hand Rigel to a team, their own AI assistant
(Claude Code, GitHub Copilot, Gemini CLI) reads their codebase and infrastructure, and through
Rigel's MCP server writes the test cases that validate and verify a regulated system — mostly
data platforms (Databricks, AWS, Snowflake, plain Postgres/MySQL) under GxP or SOX. People then
run those tests, automated and by hand, and keep the result as evidence.

Rigel's MCP server already lets an agent read a project, write requests and cross-service tests,
validate, run, prove and measure coverage, with trust, policy, approval and secret redaction
(docs/ai.md). What is missing is what turns a test run into validation evidence:
requirements and traceability, human approval of the protocol, manual steps, and a
tamper-evident evidence package.

## Decision

1. **The AI drafts, a person approves.** Requirements and test cases written through MCP are
   drafts. A protocol is approved by a reviewed **git pull request**; the approved commit is the
   locked protocol. No in-app accounts or e-signatures.
2. **Requirements and traceability live in the project as text.** `requirements.toml` at the
   project root lists requirements (id, text, risk, source). Test items carry `verifies`,
   `risk`, `phase` (IQ / OQ / PQ) and a plain-English `expected`. `rigel validate` reports
   requirements with no test and tests that cite unknown requirements.
3. **Manual steps are first-class.** A `manual` item holds instructions and the expected result;
   the desktop app records the tester's pass/fail, comment, screenshot, name and time.
4. **Evidence package per protocol run**: `report.html` (self-contained, prints to PDF),
   `evidence.json`, captured request/response files (secrets redacted) and a `SHA256SUMS`
   manifest over all of them. It records the commit, whether the tree was clean, the
   environment, the tester and timestamps. A run on uncommitted changes is labelled
   **dry run — not evidence**. Failed checks are listed as deviations. No new dependencies.
5. **Data platforms through their HTTP APIs**: Databricks SQL Statement Execution API, AWS
   (Athena, Redshift Data API, Glue/S3 with SigV4), Snowflake SQL API, and Rigel's existing
   Postgres/MySQL connections. No new database drivers.
6. **Read-only by default.** Validation runs against production stay read-only (connection
   policy); the built-in prompt tells the agent to write SELECT-only checks.
7. **MCP hardening first**: the HTTP transport binds to loopback unless forced (SEC-14), and
   the audit log stops trusting the agent's self-reported name as identity.
8. **Honest scope.** Rigel produces evidence suited to Part 11 / SOX review; compliance of the
   customer's process (access control, SOPs) stays theirs. Rigel ships a tool-qualification
   pack, built with Rigel, so customers can show it is fit for intended use.

## Consequences

- `ai.mcp` and the new `ai.validation` rows move to release 1.0 in docs/features.toml; the
  rest of ADR 0016 stands (in-app assistant and agents settings stay 2.0).
- New on-disk keys in item files and a new `requirements.toml`; per ADR "no backward compat
  before 1.0" they change in place.
- Work plan: docs/tasks/validation-mcp.md.
