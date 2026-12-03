# 0016: AI and MCP features move to release 2.0

- Status: accepted
- Date: 2026-12-03

## Context

The catalog in `docs/features.toml` held every feature in one list. The AI-native rows cover:

- the MCP server;
- agent guardrails and observability;
- the in-app assistant;
- the AI agents settings screen.

They were paused on 2026-12-02 so that the desktop app could be finished. On 2026-12-03 the owner decided that they belong to Rigel 2.0.

## Decision

- Rows tagged `release = "2.0"` are out of the 1.0 scope. Those rows are `ai.*` and `gui.agents`.
- `scripts/feature_report.py` reports the 1.0 scorecard without them. It shows the 2.0 count on a separate line.
- The existing MCP code stays in the tree and keeps its tests, and security fixes to it continue. No new AI/MCP feature work starts before 1.0 ships.
- Every other feature, including the team server and enterprise features, stays in 1.0 (ADR 0010).

## Consequences

The 1.0 scorecard and gap lists exclude AI. When 2.0 work begins, its rows are already catalogued.
