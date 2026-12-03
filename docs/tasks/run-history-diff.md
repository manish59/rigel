# Run history: saved responses, run-to-run diff, baselines

Status: phase 1 (engine storage, diff, baselines, CLI) done 2026-12-03; phase 2 (desktop Compare view, baseline UI, stored response in run detail) starts after the desktop polish lane (Runs window R1-R4) merges.

## Goal

Every saved run keeps what the API returned, so two runs can be compared field by field and a
known-good run can be pinned as the baseline. A run then answers "what changed since the last
good run?" without anyone writing assertions. Extends ADR 0013 (saved runs and run history).

## Scope

1. **Store responses** (`rigel-engine::run_store`): per request, the status, response headers
   and body. Bodies are compressed (zstd, already in the tree via reqwest) and capped per request
   (default 1 MiB) and per run (default 50 MiB). Secrets are masked with the same masks as
   `snapshot.json`, plus `rigel-secretscan`. Binary bodies keep a hash and size only. Settings:
   off, failures only, all (default). The CLI follows `--save-results`.
2. **Run-to-run diff**: a semantic JSON diff per request (added, removed and changed paths
   with old and new values; arrays by index, or by key when an `id` field is present), a header
   diff that ignores volatile headers (Date, Age, X-Request-Id, traceparent, Set-Cookie values),
   and status and timing deltas. Ignore rules per collection (`runs/diff.toml`: JSONPaths and
   headers to ignore, e.g. `$.createdAt`).
3. **Baseline**: "Pin as baseline" on a run (one per run configuration, stored in
   `.rigel/runs/baseline.json`). After each run, the result shows "n requests differ from
   baseline" and the diff opens from there. CLI: `rigel runs diff <a> <b>`,
   `rigel runs baseline <run>`, and `rigel run --against-baseline`, which exits non-zero on
   unexpected differences (for CI).
4. **Desktop**: in the Runs window, "Compare" opens a two-run diff view (request list with
   change counts, then a side-by-side field diff like the version control sheet's, reusing its
   widgets). The run detail shows the stored response with the existing response viewer.

## Later (not this lane)

Per-request trends (p50/p95 over runs, flaky detection, `gui.flaky-history`), and saving
Kafka, DB, gRPC and WebSocket item results to History the way HTTP requests are.

## Rules

No new dependencies. Tests: storage caps, masking (no secret reaches disk), diff ignore rules,
array matching by id, baseline round trip, CLI exit codes, desktop UI tests. Update
`docs/features.toml` (add rows `run.response-history`, `run.diff`, `run.baseline`), ADR 0013
(amend, or add 0018), and the testing guide.
