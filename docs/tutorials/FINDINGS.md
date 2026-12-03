# Findings from writing the tutorials (2026-12-03)

Things that were wrong, missing or confusing in the product while every tutorial step was run
for real. Fixed items are marked; the rest are open, with a fix hint.

| # | Status | Finding | Where | Fix hint |
|---|---|---|---|---|
| 1 | fixed | `format` worked only on `now()`; printf-style `'%05d'\|format(n)` failed | `crates/rigel-engine/src/template.rs` | — |
| 2 | fixed | No `tojson` / `urlencode` filter; quoted strings could not go into a JSON body safely | `template.rs` | — |
| 3 | fixed | Only 7 dynamic variables; app-core had its own hard-coded list | `vars/dynamic.rs`, `rigel-app-core/src/state/variables.rs:15` | — |
| 4 | open | Dict literals inside plain `{{ }}` stay literal (`{{ {"a":1}\|tojson }}`): the scanner rejects names containing `}` | `crates/rigel-engine/src/vars.rs:80` | Find the closing `}}` by brace matching. Workaround in docs: `dict(a=1)` |
| 5 | open | Template errors are silent in the CLI: `{{ 1 + }}` is sent literally; a block body with an error falls back to plain substitution | `template.rs:361` (`eval_expression` returns `None`) | One warning per request from the `preview` data |
| 6 | open | Desktop marks valid expressions (`{{customer\|tojson}}`, `{{ page\|default(1) }}`) as unresolved, and flags templated JSON bodies "Invalid JSON", though they send correctly | `apps/rigel-desktop/src/request_bar.rs:~319`; unused `VarContext::classify_spans`/`complete` in `rigel-app-core/src/state/variables.rs:296,333` | Use `classify_spans` for chips; skip JSON checks on template spans |
| 7 | open | No `{{` / `{{$` autocomplete in desktop editors | — | Wire `VarContext::complete` |
| 8 | open | `pm.variables.replaceIn()` ignores `$dynamic` variables and expressions | `crates/rigel-script/src/prelude.js:105` | Route through `rigel_engine::interpolate` |
| 9 | open | `pm.faker` in scripts has its own smaller word lists (no cities, jobs, addresses) | `crates/rigel-script/src/extras.js:228` | Expose the engine generator to scripts |
| 10 | open | An unset secret is sent as an empty string with no warning (`X-Api-Key: `) | `crates/rigel-cli/src/main.rs:482` | Warn once per run per referenced secret without a value |
| 11 | open | Top-level `await` in a pre-request script is a SyntaxError, but `docs/testing-guide.md` uses one | script runtime / docs | Wrap scripts in an async function, or fix the doc |
| 12 | open | `run --against-baseline` exits 1 on difference but still ends "✓ all passed" | run summary in `crates/rigel-cli/src/main.rs` | End with "✗ differs from baseline" |
| 13 | open | An expected write refusal shows as a red `✗ db exec … refused` timeline line under green tests | step timeline | Show refusals caught by the script as `·` |
| 14 | open | Short secrets over-mask: `PG_PASSWORD=rigel` turns `rigel-test` into `***-test` | masking | Mask whole tokens only for short secrets |
| 15 | open | Kafka `listen` in a pre-request + `waitFor(…, {timeout:15000})` timed out after 4.99 s on a fresh topic | messaging script API | Check the timeout cap; wait for partition assignment in `listen` |
| 16 | open | `Prefer: example=empty` doesn't match; the name is `200 empty` | `crates/rigel-mock` | Also accept the bare key when unique |
| 17 | open | `mock record` on an untrusted collection says "pass --trust", but it has no `--trust` flag | `crates/rigel-cli/src/cmd_trust.rs:51` | Add the flag or change the message |
| 18 | open | Recorded examples keep the volatile `date` header | `crates/rigel-mock/src/record.rs:266` | Drop the volatile headers run diffs already skip |
| 19 | open | `rigel mock --from api.yaml` warns about missing `servers`, irrelevant for a mock | mock source loading | Silence for `mock` |
| 20 | open | Any directory inside a collection becomes a folder (imports placed inside, "sources 0" in the sidebar, empty folders in `export`) | import, sidebar, exporters | Warn when importing inside a collection; skip folders with no requests |
| 21 | open | `export --format curl --env local` leaves `{{$randomProductName}}` unresolved and keeps the body's trailing newline | curl exporter | Resolve dynamic vars or warn; trim the newline |
| 22 | open | `export` takes `--env`; `run`, `load`, `mock record` take `-e`, which `export` rejects | CLI args | Add `-e` alias |
| 23 | open | `rigel trust .` prints `trusted .` | `cmd_trust.rs` | Print the absolute path |
| 24 | open | Interceptor is desktop-only; no headless proxy capture for CI (ADR 0014) | — | `rigel capture --proxy` logging exchanges |
| 25 | open | `rigel load` doubles its label ("load test: load test …") and the first progress line is all zeros | `crates/rigel-cli/src/cmd_load.rs:359` | Fix label; skip the empty first tick |
| 26 | open | `--demo` with `RIGEL_DEMO_ROOT` opens with "No environment", so `{{base}}` is unresolved | demo mode | `RIGEL_DEMO_ENV`, or pick the first environment |
