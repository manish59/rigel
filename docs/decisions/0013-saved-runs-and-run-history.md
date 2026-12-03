# 0013: Saved run configurations and local run history

**Status:** accepted

## Context

A run is only useful in end-to-end testing if it can be repeated exactly and its result
kept. The runner panel and `rigel run` had flags but no way to name a run, share it in git or
look back at earlier results.

## Decision

- **Configurations are files, shared in git.** `runs/<name>.run.toml` (`rigel_model::RunConfig`):
  ordered selection, environment, iterations, data file, delay, bail, retries, timeout,
  parallel, variable overrides, a choice-variable matrix and reporters. The root `runs/`
  directory is not loaded as a folder of requests.
- **Results are local.** Every desktop run, and every CLI run with `--save-results` or
  `--config`, writes `.rigel/runs/<timestamp>-<config>/` (`rigel_engine::run_store`):
  `summary.json` (the full `RunSummary`), `junit.xml`, `report.html`, `snapshot.json` (config,
  environment with secrets masked, overrides) and `meta.json`. `.rigel/.gitignore` is `*`.
  `meta.json` is written last and is all the history list reads, so a long history stays cheap;
  results stream to `results.ndjson` while a run is in progress.
- **Secrets are masked** in every stored file; per-result data is capped (passing requests keep
  a small console, failing ones up to 256 KB).
- **Retention** is per collection (`.rigel/runs/retention.json`, default keep the last 50, or
  N days) and applied after each run; `rigel runs prune` and the Runs window change it.
- **Re-runs reproduce** from the stored snapshot and seed, not from the current file.
- The HTML and JUnit reporters moved from `rigel-cli` to `rigel-engine` so the desktop app and
  the CLI write the same records.

## Consequences

`RunSummary` and its parts now implement `Deserialize`. The summary does not carry response
bodies (the engine's `RequestResult` has none): a failing request keeps its URL, status, timing,
error, failed assertions, console and steps. Responses are stored beside it since the amendment
below.

## Amendment (2026-12-03): stored responses, run diff, baselines

- **Responses are part of a record.** The runner hands each request's final response to an
  optional `RunOptions::responses` sink (`RunWriter::response_sink`), which streams one JSON line
  per execution into `responses.ndjson.zst` (zstd level 3). `RequestResult` stays body-free, so
  the summary, reports and the existing history readers are unchanged. Bodies are capped at
  1 MiB per request and 50 MiB per run (later bodies keep hash and size); binary bodies keep a
  SHA-256 and size. The mode is off, failures or all (default all), per collection in
  `.rigel/runs/responses.json`, overridden by `rigel run --save-responses`.
- **Masking happens before a byte is written:** the run's secret values as known at that moment
  (raw, JSON-escaped, percent-encoded), credential headers, `Set-Cookie` values and
  `rigel-secretscan` detections. Secrets reported only when the run ends are masked by rewriting
  the file before `meta.json` marks the record complete; if that fails the file is deleted.
- **The diff is semantic and local** (`run_store::diff`): JSON paths with old and new values,
  arrays by `id` when every element has a unique one, volatile headers skipped, status and
  timing deltas. Ignore rules are a committed file, `runs/diff.toml` (`rigel_model::diff_rules`),
  using a small JSONPath subset; no JSONPath dependency was added.
- **Baselines are local pins**, one per run configuration, in `.rigel/runs/baseline.json`. A
  pinned run is exempt from retention. Each finished record with responses is diffed against its
  baseline and the counts land in `baseline-check.json` (not in `meta.json`, so the history list
  format is unchanged). `rigel run --against-baseline` exits 1 on differences and 4 when no
  baseline is pinned.
- `zstd` became a direct dependency of `rigel-engine` (it was already in the tree through
  reqwest), and `rigel-engine` now depends on `rigel-secretscan`.
