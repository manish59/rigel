# Rigel CLI: machine-friendly output

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Success |
| 1 | The run finished but requests or tests failed |
| 2 | Usage error (bad flags or arguments) |
| 3 | Network or file I/O failure |
| 4 | Configuration error (invalid collection, environment or import input) |

These apply with or without `--json`.

## `--json`

`--json` can appear anywhere on the command line. The command prints exactly
one JSON document on stdout; human-oriented output and progress go to stderr
or are suppressed.

```json
{
  "schema": 1,
  "command": "run",
  "ok": true,
  "exit_code": 0,
  "data": { },
  "warnings": [],
  "error": null
}
```

| Field | Description |
|---|---|
| `schema` | Envelope version. Only breaking changes bump it. |
| `command` | Subcommand name (`run`, `import`, `export`, `new`, ...). |
| `ok` | `true` when `exit_code` is 0. |
| `exit_code` | The process exit code. |
| `data` | Command payload (below); `null` on error. |
| `warnings` | Non-fatal problems, as strings. |
| `error` | `null`, or `{ "kind": "usage" \| "io" \| "config", "message": "..." }`. |

### Payloads

- `run`: the run summary (same shape as the `json` reporter: `collection`,
  `environment`, `results[]`, `stats`, `duration_ms`). `ok` is false and the exit
  code is 1 when any request or test failed.
- `import`: `{ "out": "<dir>", "requests": <n> }`; import warnings are in `warnings`.
- `export`: `{ "output": "<path>" | null, "bytes": <n>, "content": "<text>" | null }`.
  `content` is set only when no `--output` file was given.
- `new`: `{ "path": "<dir>" }`.

### Limitations

`ws` and `sse` keep their own `--json`, which streams one JSON object per
line. The remaining subcommands (`codegen`, `grpc`, `kafka`, `mcp`, `clone`,
`pull`, `status`, `push`, `repos`) accept `--json` and report failures as an
error envelope with the exit codes above, but their successful output is still
their own format.

## Workspace trust

A collection you did not create is untrusted until you say otherwise. `rigel run` on an
untrusted directory runs **restricted**: no scripts (so no tests), request-level proxy/TLS
overrides and `verify_tls = false` are ignored, and file body parts are refused. One notice
line says so. With `--json`, the document has `"trust": "restricted"` and `"incomplete": true`
when scripts were skipped; the exit code is unchanged.

- `rigel trust <dir>`: trust a directory (and everything under it).
- `rigel trust --list`: list trusted directories, with git remote and date.
- `rigel trust --revoke <dir>`: stop trusting it.
- `rigel run --trust` or `RIGEL_TRUST=1`: trust for this invocation only (CI).
- `rigel new` trusts the collection it creates.

The store is `trusted.toml` in the app config directory (override with `RIGEL_TRUST_FILE`).

## Reporters

`rigel run -r html` writes a single self-contained HTML report (inline CSS, no
external assets, dark and light via `prefers-color-scheme`) to
`--report-html <path>` (default `rigel-report.html`). It lists a summary,
failures with test messages, the slowest requests, and every request grouped by
iteration, with a failures-only filter.

## Export

`rigel export <collection> --format openapi [-o file]` writes OpenAPI 3.1 JSON.
Requests are merged by method and path template (`:id` and `{{id}}` become
`{id}`); query, header and path parameters are declared; JSON request bodies
get an inferred schema; auth becomes a security scheme (bearer, basic, API
key, OAuth 2.0), never a credential; servers come from a leading
`{{baseUrl}}`-style variable's value.
