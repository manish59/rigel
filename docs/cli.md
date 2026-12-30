# Rigel CLI: machine-friendly output

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Success |
| 1 | The run finished but requests or tests failed, or `rigel run` skipped scripts because the workspace is not trusted (no tests ran) |
| 2 | Usage error (bad flags or arguments) |
| 3 | Network or file I/O failure |
| 4 | Configuration error (invalid collection, environment or import input) |
| 10 | `rigel update check` only: a newer release is available |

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
- `record`: `{ "out": "<dir>", "proxy": "http://127.0.0.1:<port>", "exchanges": <n>, "files": [...], "env_file": "<path>" | null, "env_vars": {...}, "secret_vars": [...] }`.

### Limitations

`ws` and `sse` keep their own `--json`, which streams one JSON object per
line. The remaining subcommands (`codegen`, `grpc`, `kafka`, `mcp`, `clone`,
`pull`, `status`, `push`, `repos`) accept `--json` and report failures as an
error envelope with the exit codes above, but their successful output is still
their own format.

## Updates: `rigel update`

```sh
rigel update check [--channel stable|beta]   # exit 0 up to date, 10 update available
rigel update apply [--channel stable|beta]   # download, verify, replace this binary
```

Both verify the Ed25519-signed release manifest, then (for `apply`) the download's size and
SHA-256, before anything is replaced (ADR 0018). Homebrew, winget, `.deb`/`.rpm` and
`cargo install` copies are never replaced; `check` prints the package manager's command and
`apply` exits 4 with it. A managed policy (`/etc/rigel/policy.toml` and friends, see
[install-verify.md](install-verify.md#for-administrators-managed-updates)) can pin the
version, force the channel or turn updates off (exit 4). `--json` payload: `current`,
`latest`, `channel`, `update_available`, `required`, `pub_date`, `notes`, `install`,
`command`, `note`, `managed`, `installed`; `ok` is true with `exit_code` 10 when an update
is available.

## Timeouts and Ctrl-C in `rigel run`

A request that sets no timeout of its own gets `--timeout-request` (default 300000 ms, five
minutes), so a server that accepts a connection and never answers cannot hang a CI job.
`--timeout-request 0` turns the default off (a `--limits` cap still applies).

The first Ctrl-C stops the run after the current request; teardown and `after_all` hooks still
run and the reports are written, and the run exits 1 ("the run was cancelled"). A second Ctrl-C
exits at once with code 130.

## Projects: `rigel new` and `rigel import`

Every collection lives in a project (ADR 0030, 0033). A new project starts with
`environments/local.toml`: named `local`, green, not production, selected, holding `base_url`.

- `rigel new project [DIR] [--name N] [--base-url URL]`: make `DIR` a project. `base_url`
  defaults to `http://localhost:3000`; a folder that already has environments keeps them and
  gets no `local`.
- `rigel new <dir> [--template ID] [--base-url URL]`: outside a project `<dir>` becomes one,
  with the collection in `<dir>/collections/<name>/`. `--base-url` applies to `--template
  empty`; a template's own `local` (its mock address) is kept otherwise.
- `rigel import <file> <dir>`: `<dir>` a project root: the import lands in
  `<dir>/collections/<name>/` (a fresh folder; the project's environments are kept, the
  import's variables go into each). Any other `<dir>` is the collection folder; outside a
  project it becomes the project too. Its `local` takes `base_url` from a base-URL-like
  collection variable (`base_url`, `baseUrl`, `apiUrl`, `host`, …) when the import has one.
  The printed (and `--json` `out`) path is the collection folder.

## Workspace trust

A collection you did not create is untrusted until you say otherwise. `rigel run` on an
untrusted directory runs **restricted**: no scripts (so no tests), request-level proxy/TLS
overrides and `verify_tls = false` are ignored, and file body parts are refused. One notice
line says so. With `--json`, the document has `"trust": "restricted"` and `"incomplete": true`
when scripts were skipped. A run that skipped scripts exits 1: it checked nothing, so CI must
not report it as a pass. In CI, pass `--trust` or set `RIGEL_TRUST=1` (the GitHub Action has a
`trust` input).

Database, Kafka, message, WebSocket, SSE, Socket.IO, GraphQL-over-WebSocket and gRPC items are
refused in a restricted run, and `rigel db query` / `rigel db schema` refuse an untrusted
collection unless you pass `--trust` (or set `RIGEL_TRUST=1`). A Kafka profile that sets `tls.insecure_skip_verify` (or a
TLS-weakening `[properties]` key) is used by `rigel kafka` only with `--insecure`. In the desktop,
a saved WebSocket or gRPC item from an untrusted workspace that skips certificate checks does not
connect until you pick that option yourself.

- `rigel trust <dir>`: trust a directory (and everything under it).
- `rigel trust --list`: list trusted directories, with git remote and date.
- `rigel trust --revoke <dir>`: stop trusting it.
- `rigel run --trust` or `RIGEL_TRUST=1`: trust for this invocation only (CI).
- `rigel new` trusts what it creates: a new project in an empty or new folder. Adding a
  collection to an existing project trusts nothing (the project keeps its own trust; run
  `rigel trust` on it after review), and neither does a new project in a folder that
  already held other files (they become the project's environments and connections; review
  them, then `rigel trust` the folder).

The store is `trusted.toml` in the app config directory (override with `RIGEL_TRUST_FILE`).

## Reporters

`rigel run -r html` writes a single self-contained HTML report (inline CSS, no
external assets, dark and light via `prefers-color-scheme`) to
`--report-html <path>` (default `rigel-report.html`). It lists a summary,
failures with test messages, the slowest requests, and every request grouped by
iteration, with a failures-only filter.

Every report names the project and environment that ran as `<project> / <env>` (ADR 0030;
`no environment` when none): the HTML and Markdown header, the JUnit `testsuites` name
(`rigel: <collection> (<project> / <env>)`), the JSON fields `project` and `scope`, the CLI
header line and the line under the totals. The HTML report and the JSON report (and `--json`)
also carry "What this tests": the plain-English summary of the collection (`plain_summary`,
the same lines as `rigel summary`).

## Saved runs and run history

`runs/<name>.run.toml` stores a repeatable run (selection in order, environment, iterations, data
file, delay, bail, retries, timeout, parallel, variable overrides, matrix, reporters). Commit it.

```sh
rigel run --config runs/smoke.run.toml          # explicit flags win; implies --save-results
rigel run . --save-results                      # store this run under .rigel/runs/ (local, gitignored)
rigel runs list [--config NAME] [--limit N]     # newest first
rigel runs show <id|latest>                     # totals, failures, slowest; exit 1 if the run failed
rigel runs compare <older> <newer>              # newly failing, fixed, timing deltas; exit 1 on regressions
rigel runs prune [--keep N] [--days N]          # also saves the retention setting
```

Each record holds `summary.json`, `junit.xml`, `report.html`, `snapshot.json` and `meta.json`.
`--json` works on every `runs` command, and `rigel run --json` adds a `record` id. The desktop
app's Runs window (Cmd-Alt-U) reads the same records.

### Stored responses, run diff and baselines

A stored run also keeps what the API returned: per request the status, response headers and body,
in `responses.ndjson.zst` (zstd). Bodies are capped at 1 MiB per request and 50 MiB per run;
binary bodies keep only a SHA-256 and size. Secrets are masked before anything is written: values
of secret variables (raw, JSON-escaped and percent-encoded), credential headers (`Authorization`,
`Cookie`, `X-Api-Key`, ...), `Set-Cookie` values, and whatever the secret scanner detects.

```sh
rigel run . --save-results --save-responses failures   # off | failures | all (default all)
rigel runs diff <older> <newer>                 # field-by-field diff; exit 1 when they differ
rigel runs diff baseline latest                 # the newer run against its pinned baseline
rigel runs diff <a> <b> --all                   # also list unchanged requests
rigel runs baseline <run>                       # pin a known-good run for its configuration
rigel runs baseline                             # list pins
rigel runs baseline --clear [--config NAME]     # remove a pin
rigel run --config runs/smoke.run.toml --against-baseline   # CI: exit 1 on unexpected differences
```

The diff compares JSON bodies semantically: added, removed and changed paths with old and new
values. Arrays match by index, or by `id` when every element on both sides is an object with a
unique `id` (`$.items[id=42].name`). Headers that change on every response are skipped (`Date`,
`Age`, `X-Request-Id`, `X-Correlation-Id`, `traceparent`, `tracestate`, `Content-Length`; for
`Set-Cookie` only the cookie names count). Status changes and response times are reported too;
time alone never counts as a difference.

Ignore rules live in `runs/diff.toml` (commit it):

```toml
ignore = ["$.createdAt", "$..requestId", "$.items[*].updatedAt"]   # JSONPath subset
ignore_headers = ["ETag"]

[requests."users/get-user"]   # extra rules for one request (path, `.req.toml` optional)
ignore = ["$.lastLogin"]
```

One baseline per run configuration (`(adhoc)` for runs without one) is kept in
`.rigel/runs/baseline.json`; retention never deletes a pinned run. Every stored run whose
configuration has a baseline is diffed against it when it finishes (`baseline-check.json` in the
record), and `rigel run` prints `baseline <id>: n request(s) differ`. With `--against-baseline`
(implies `--save-results`), the run exits 1 when any request differs beyond the ignore rules, and
exits 4 before sending anything when no baseline is pinned. `rigel run --json` adds a `baseline`
object (`run`, `differing`, `changes`, `requests`).

## Load testing: `rigel load`

Virtual users, ramping stages, constant or ramping arrival rate, thresholds, JSON and HTML reports,
exit code 1 when a threshold fails. The summary line, the HTML report and the JSON
(`project`, `environment`) name the run's `<project> / <env>`. See
[load-testing.md](load-testing.md).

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
the envelope with `data.{status,time_ms,size,headers,body,json,tests,expectations}`. A request
of a collection also shows `<project> / <env>` on the status line and in `data.scope`.

## Direct connection commands and the policy

`rigel mqtt`, `amqp`, `nats`, `kafka`, `redis`, `sqs`, `sns`, `pubsub`, `servicebus`, `db`,
`grpc`, `ws` (plain, Socket.IO and GraphQL subscriptions) and `sse` follow the governance
policy ([policy.md](policy.md)) the way `rigel run` does for a connection: `--policy FILE`
(anywhere on the line, except after `rigel redis cmd`, whose remaining words are the Redis
command: put it before `cmd`), `RIGEL_POLICY`, and the project's own `.rigel/policy.toml`
when trusted (`--trust-policy-files`, `RIGEL_TRUST_POLICY_FILES=1`).
Before connecting, each host the client will dial (the broker, every `--server` / broker,
Redis sentinels, the Schema Registry, the cloud endpoint, default ones included) is
checked against the host rules, and against `no_private_networks` / `deny_cidrs` after
resolving it. For `rigel db` these are the hosts of the saved connection as the driver reads
them (`host`/`port`, every host of its connection string, an `[ssh]` bastion); through an SSH
tunnel only the bastion is resolved for the address rules, the database being reached by it.
For `grpc`, `ws` and `sse` it is the URL's host and port, judged with the URL's own scheme
(`https`/`http` for gRPC, as the address is dialed: `https` unless `--plaintext`;
`ws`/`wss`; the Socket.IO and SSE `http`/`https` URL), so `require_tls` and scheme-pinned
host patterns apply as to a request.
A refusal reads ``connection `orders` to k1.example:9092 refused by policy: ...``
and exits 4; nothing is dialed. The name is the saved connection or request
(`db` connection, `kafka --profile`, `mqtt|amqp|nats|ws --file`), else the command (`mqtt`,
`sqs`, `grpc`, `ws`, `socketio`, `sse`, ...). There is no environment or collection, so a rule
scoped by `envs` or `collections` applies only when its globs match everything. The trusted
policy file is looked for in the collection (`db`), `--dir` (`kafka`), the saved request's
collection (`--file`), else the current directory. With no policy nothing changes.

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
`rigel` is the same object as `pm` (the whole script API: `rigel.test`,
`rigel.environment`, ...); in a test file `rigel.request` is callable, and its
properties still read the (empty) current request. `pm.rigel.send` /
`rigel.rigel.send` keep working.
The collection is the nearest `rigel.toml` above the path (`--collection`).
Options: `--env`, `--grep REGEX`, `-r junit|json|markdown|html`, `--parallel N`
(files), `--shard I/N` (files), `--timeout-script MS` (per file, default 60000).
Each file is one result (method `TEST`) whose tests are the file's tests, so
reporters and exit codes match `rigel run`. TypeScript is not supported yet.

## Recording traffic: `rigel record`

```sh
rigel record --out collections/api/checkout [--port 8888] [--host '127.0.0.1'] [--max 10] [--env local] [--force]
```

Starts a local loopback HTTP forward proxy (`127.0.0.1:<port>`, default `8888`, or `0` for an
ephemeral port), prints `export http_proxy=http://127.0.0.1:<port> HTTP_PROXY=http://127.0.0.1:<port>`
(plus `curl -x`), and records completed plain HTTP exchanges until Ctrl-C or `--max <N>`
exchanges finish. `--host <glob>` (repeatable, e.g. `api.local`, `*.example.test`, `[::1]`)
filters recorded hosts. HTTPS `CONNECT` tunnels are skipped with a warning because Rigel does
not install a MITM CA; point your app at a local HTTP endpoint to record full request and
response bodies.

An existing non-empty `--out` directory is refused unless `--force` is passed (with `--force`,
previous `folder.toml` and `*.req.toml` files in `--out` are cleaned before writing so stale
steps are never left behind).

On stop, `rigel record` writes `folder.toml` plus numbered `*.req.toml` files
(`01-post-orders.req.toml`, `02-get-orders.req.toml`, …):

- Strips volatile transport headers (`Host`, `Content-Length`, `Date`, `Connection`,
  `Keep-Alive`, `Accept-Encoding`, `User-Agent`, `Proxy-Connection`, `Transfer-Encoding`).
- Extracts the dominant `scheme://host[:port]` origin into `{{base_url}}` (preserving
  `user:{{url_password}}@...` when URL userinfo is present).
- Omits binary, multipart, compressed, and proxy-truncated request bodies with a warning
  rather than writing corrupted or unredacted bytes.
- Runs **best-effort secret redaction before chaining**: sensitive headers (`Authorization`,
  `Cookie`, `X-Api-Key`, `Proxy-Authorization`, `Ocp-Apim-Subscription-Key`, …),
  credential-shaped query/form/JSON keys (strings and numbers), PEM private keys, and secrets
  detected by `rigel-secretscan` become `{{var}}` placeholders, and required `{{secret_vars}}`
  are printed. Redaction is best-effort (not a confidentiality boundary): review the generated
  `.req.toml` files before committing, especially when raw non-JSON bodies are present.
- Chains common JSON response IDs/tokens (`id`, `order_id`, `user_id`, `token`,
  `access_token`, `session_id`, and `data.<key>`) across steps using whole path segments and
  exact values (`rigel.environment.set(...)` + `{{var}}`).
- Adds starter `rigel.test` status and JSON assertions to each step.
- Pass `--env <name>` (when `--out` is inside a Rigel project) to merge missing `base_url` and
  empty `secret = true` stubs into `environments/<name>.toml` without overwriting existing
  values. Without `--env`, declare `base_url` and the listed `{{secret_vars}}` in your
  environment so `rigel validate` passes cleanly.

## Checking the tests themselves

### `rigel validate [path]`

Checks a project, collection folder or file without running anything: every problem as
`file:line`, a code and a fix hint (TOML errors, unknown keys, connections that do not exist,
`{{var}}` inside SQL, params vs placeholders, script `lang`, variables no environment
defines, literal secrets). Exit 1 on errors; `--strict` also fails on warnings.
`--summary` prints what the path tests (as `rigel summary`) before the problems; with
`--json` the payload is `{"report", "summary"}`.

### `rigel protocol run | sign-step | verify`

Validation protocols and their evidence folder: see [validation.md](validation.md).
`run` exits 0 when no step deviated (pending manual steps print `INCOMPLETE`), 1 on any
deviation, 2 on a setup error; `verify` exits 1 when a file differs from `SHA256SUMS`.

### `rigel summary <path>`

What a folder or item tests, in plain English, read from the test itself (no AI, no run):

```text
Create order (3 steps)
1. Create order: POST {{base_url}}/orders
   ✓ HTTP status is 201
   → saves order_id from response field `id`
2. Order row: reads orders on app where id = {{order_id}}
   ✓ the number of rows is 1
   ✓ column `status` of the first row is "NEW"
3. Notify: GET {{base_url}}/notify
   ⚠ no check: this step asserts nothing
```

Recognised: Python `assert` and JS `rigel.expect` / `rigel.response.to.have.status` comparisons
(`==`, `!=`, `in`, ranges, `is None`), `rigel.test` names, database steps (connection, table,
filter, expected rows and columns), message waits (source, match, timeout) and Redis keys.
A step without any check is flagged `⚠ no check`. Code that is not recognised shows its
test name and `custom logic, review the code` instead of a guess.

### `rigel prove <path>`

Checks that the tests of a folder can fail. It runs them once as written (they must pass),
then once per deliberate fault and reports every test that still passes:

1. **Altered response**: for each step with tests, the response its test scripts see is
   replaced (status 599, every JSON value changed, query results emptied). The request is
   still sent; only what the tests read changes.
2. **Changed expected value**: each recognised literal in a check (`== 201`, `== "NEW"`,
   `True`) is flipped in a copy of the test.
3. **Skipped step**: a step that saves a value a later step uses is left out.

Steps with no tests at all are reported directly. A test that passes through every fault
"cannot fail" and is listed with the reason, for example
`this test cannot fail: “Health” still passes when the response is replaced`.

| Flag | Meaning |
|---|---|
| `-e, --env <name>` | Environment (default: the collection's default) |
| `--max-faults <n>` | Faults to try (default 40); the rest are counted as not tried |
| `--trust` | Trust the project for this run (scripts must run) |

Refused in a production environment (`env.is_production`) and for untrusted projects.
Every fault is a full run of the folder, so prove a folder rather than a large collection.
Exit 0 when every fault was caught, 1 otherwise.

### `rigel coverage [path]`

Which endpoints, tables, topics and Redis keys the project's tests check, only call, or
never touch. Endpoints come from an OpenAPI/Swagger file in the project
(`openapi.*`, `swagger.*`, `*.openapi.*`, two levels deep; or `--spec <file>`); without one,
from the requests themselves. A request counts as **checked** when its step has a test
script; message waits count as checked.

## Lint

`rigel lint <spec>` validates and lints an OpenAPI 3.0/3.1 or Swagger 2.0 file
(JSON or YAML). Every finding has a rule id, a severity (`error`, `warning`,
`info`, `hint`) and a `file:line:column` position. `rigel lint --list-rules`
prints the rules.

| Flag | Meaning |
|---|---|
| `--format human\|json\|sarif` | `human` (default), the `--json` envelope, or SARIF 2.1.0 for GitHub code scanning |
| `--fail-on error\|warning\|info\|hint\|never` | Lowest severity that exits 1 (default `error`) |
| `-c, --config <file>` | Rule configuration (default: `.rigel-lint.toml` next to the spec or in a parent directory) |

Exit codes: 0 when nothing reaches `--fail-on`, 1 when something does (a file
that does not parse is reported as a `parse-error` finding), 3 for an unreadable
file, 4 for an invalid configuration.

`.rigel-lint.toml` enables, disables and re-grades rules; unknown rule ids are
errors so typos never silently disable a check:

```toml
[rules]
operation-description = "off"        # off | error | warn | info | hint
operation-summary = "error"

[rules.path-case]                    # rules that are off by default
severity = "warn"                    # setting a severity enables the rule
style = "kebab"                      # kebab | camel | snake | pascal
```

`$ref`s are followed locally and to files inside the spec's directory (symlinks
that leave it are refused); URLs are never fetched.

## Docs

`rigel docs <spec|collection> -o site/` writes a static documentation site: one
self-contained `index.html` (inline CSS and JS, light/dark, client-side search,
no external assets) plus `openapi.json`. A collection directory is exported to
OpenAPI first. Operations show parameters, request and response schemas,
examples, and curl, JavaScript and Python snippets generated by `rigel-codegen`.
All text from the spec is HTML-escaped.

## Spec diff: `rigel spec diff <old> <new>`

Compares two OpenAPI/Swagger files and classifies every change for existing clients.
Requests must keep accepting what clients send; responses must keep promising what
clients read. Breaking: removed operations, responses, parameters or response properties;
new required parameters, request properties or bodies; type, format or pattern changes;
tighter request bounds (or looser response bounds); removed request enum values or new
response enum values; new authentication. Non-breaking: additions and relaxations. Notices:
deprecations. `{id}` and `{petId}` count as the same path. Exit code 1 when anything is
breaking (`--no-fail` keeps the report but exits 0), so it works as a CI gate.

```sh
rigel spec diff api-v1.yaml api-v2.yaml                 # one line per change
rigel spec diff old.yaml new.yaml --format markdown -o changes.md
rigel --json spec diff old.yaml new.yaml                # envelope with summary + changes
```

## Contract checks: `--contract <spec>`

`rigel run --contract openapi.yaml` and `rigel send --contract openapi.yaml` check every
exchange against the spec. Each exchange with a documented operation adds a test named
`contract: GET /pets/{id}` that fails with one line per violation: undocumented status,
missing required response header, wrong content type, or a body that does not match the
schema (with its JSON path, e.g. `response body $.tags[1]`). The request side is checked
too: missing required query/header parameters, parameter values that break their schema, a
missing or invalid body. Routes the spec does not describe are skipped.
`rigel.response.to.matchSchema(schema)` is an alias of `to.have.jsonSchema`.

## Test generation: `rigel spec gen-tests <spec>`

Writes ordinary `*.req.toml` requests with test scripts, one folder per operation, into
`-o <folder>` (a collection is created there when it is not one; `{{base_url}}` is set to
the spec's first server). Kinds (`--kinds a,b`): `positive` (documented 2xx plus
`jsonSchema` of the response), `missing-required`, `invalid-type`, `boundary`, `enum` (each
expects a 4xx) and `auth-missing` (expects 401/403). `--tag` limits operations, `--dry-run`
lists the files. The negative cases break the request contract on purpose, so run them
without `--contract`.

## Kubernetes: `rigel k8s`

A profile is a kubeconfig kept outside your project, either as an encrypted copy or, with
`--link`, as a path. Profiles start read-only, with exec off.

```sh
rigel k8s profile add dev --file ~/dev-kubeconfig.yaml
rigel k8s contexts
rigel k8s use -n shop                       # remember a namespace for the profile
rigel k8s pods                              # also: namespaces, deployments, services, events
rigel k8s describe web-1
rigel k8s logs web-1 --tail 100 --follow
rigel k8s logs -l app=web --grep ERROR -C 2 # every matching pod
rigel k8s profile set dev --allow-exec true
rigel k8s exec web-1 -- ls /                # exits with the command's exit code
rigel k8s shell web-1                       # type ~. after Enter to disconnect
rigel k8s port-forward web-1 8080:80        # 127.0.0.1 only
rigel k8s profile set dev --allow-write true
rigel k8s rollout restart web               # also: scale web --replicas 2, delete pod web-1
```

- `--profile <name>` picks a profile; without it, `RIGEL_K8S_PROFILE`, else your only one.
- `--kubeconfig <file>` uses a file without a profile and is always read-only.
- `--kube-context` and `-n` apply to one command. (`--context` is grep context in `logs`.)
- Exec, shell and port-forward need `--allow-exec`; restart, scale and delete need
  `--allow-write` and ask before acting (`--yes` skips the question).
- A kubeconfig that runs a program to sign in (EKS, GKE, AKS) shows the command and asks first,
  and again if it changes (`rigel k8s profile trust <name>`).
- MCP agents have no Kubernetes access.
