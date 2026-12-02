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

`RunSummary` and its parts now implement `Deserialize`. Stored response bodies are not part of
a record (the engine's `RequestResult` does not carry them): a failing request keeps its URL,
status, timing, error, failed assertions, console and steps.
