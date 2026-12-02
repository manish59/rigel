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

## Parallel runs and sharding

`rigel run --parallel N` runs requests concurrently, but only inside folders that
opt in with `parallel = true` in `folder.toml` (or in every folder with
`--parallel-scope collection`). Rules:

- Folder and collection hooks run once, around the whole folder.
- Each request starts from the variables as they were when the folder began and
  writes to its own copy. After the folder, the changes are merged in request
  order, so **when two requests set the same variable the later one wins**.
- Results are reported in request order, whatever the completion order.
- Inside a parallel folder `setNextRequest` is ignored, `--bail` takes effect
  after the folder, and `--delay-request` does not apply. Seeded random data
  (`--seed`) is only reproducible in sequential folders.
- `rigel run a b c --parallel 3` runs collections concurrently; report files get
  the directory name appended (`rigel-report-a.xml`) and `--json` prints
  `{"collections": [...]}`.
- `--shard I/N` (1-based) keeps the requests whose path hashes (FNV-1a 64) into
  shard I of N. The split is stable across machines and releases, and every
  request lands in exactly one shard.

## `rigel send`

```sh
rigel send GET https://api.test/users/1 -H 'X-A: b' --env dev \
  --auth 'bearer:{{token}}' --expect status=200 --expect 'json $.id exists' --json
rigel send POST https://api.test/users -d @body.json
rigel send users/get.req.toml --env dev   # a request of the collection above it
```

Uses the engine (variables, auth, cookies, redirects, scripts). Assertions:
`status=200|2xx|!=500`, `time<500`, `json $.path exists|!exists|= v|!= v|contains v|matches re|> n`,
`header name contains v`, `body contains v`. Exit codes: 0 ok, 1 failed
assertion or test, 2 usage, 3 network. On a terminal the body is pretty-printed;
piped, the status line goes to stderr and stdout is the raw body. `--json` prints
the envelope with `data.{status,time_ms,size,headers,body,json,tests,expectations}`.

## Code-first tests: `rigel test <path>`

`rigel test tests/` runs every `*.test.js` below the path (default `tests/`)
in the same sandbox as scripts. `rigel test auth` stays a subcommand (use
`./auth` for a directory of that name). Globals: `test`/`it` (`.skip`, `.only`,
`.todo`, `.each`), `describe` (`.skip`, `.only`), `beforeAll`, `afterAll`,
`beforeEach`, `afterEach`, Jest-style `expect(...)` with `.not` (toBe, toEqual,
toStrictEqual, toBeTruthy, toBeNull, toContain, toHaveLength, toHaveProperty,
toMatch, toMatchObject, toThrow, toBeGreaterThan, toBeCloseTo, toHaveStatus, ...,
built on the bundled Chai), and `rigel`:

```js
import { test, expect } from "rigel"; // optional: the names are also global
test("get user", async () => {
  const r = await rigel.send("users/get", { vars: { id: 1 } }); // request of the collection
  expect(r.status).toBe(200);
  expect(r.json.name).toBe("ada");
  const raw = await rigel.request({ method: "POST", url: base + "/echo", json: { a: 1 } });
});
```

`rigel.send(path, {vars, headers, query, json, body, bearer})` and
`rigel.request({method, url, ...})` go through `send_one`; variables that
request scripts set persist for the rest of the file (`rigel.getVar/setVar`).
The collection is the nearest `rigel.toml` above the path (`--collection`).
Options: `--env`, `--grep REGEX`, `-r junit|json|markdown|html`, `--parallel N`
(files), `--shard I/N` (files), `--timeout-script MS` (per file, default 60000).
Each file is one result (method `TEST`) whose tests are the file's tests, so
reporters and exit codes match `rigel run`. TypeScript is not supported yet.
