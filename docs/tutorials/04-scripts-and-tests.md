# 4. Scripts and tests

Turn requests into tests: assert on responses, pass a login token to the next request, run the
same checks over a data file, get CI reports, and catch regressions nobody wrote an assertion
for.

Example: [`examples/tutorials/04-scripts-and-tests`](../../examples/tutorials/04-scripts-and-tests)

```sh
cd examples/tutorials/04-scripts-and-tests
rigel mock --from api.yaml --port 4010                         # terminal 1
RIGEL_SECRET_PASSWORD=lovelace rigel run . -e local --trust    # terminal 2
```

## `rigel.test` and `rigel.expect`

Scripts are JavaScript (or Python) with the `rigel.*` API. `pm` is the same object under its
Postman name, so existing Postman tests (`pm.test`, `pm.expect`, ...) mostly run as they are
([differences from Postman](../file-format.md#differences-from-postman)).
A request has a pre-request script (`[scripts.pre_request]`) and a test script
(`[scripts.tests]`):

```js
rigel.test("status is 200", () => rigel.response.to.have.status(200));
rigel.test("same user as the login", () =>
  rigel.expect(String(rigel.response.json().id)).to.equal(rigel.environment.get("user_id")));
rigel.test("response time under 1 s", () => rigel.expect(rigel.response.responseTime).to.be.below(1000));
rigel.test("JSON content type", () => rigel.response.to.have.header("Content-Type"));
rigel.test("matches the schema", () => rigel.response.to.have.jsonSchema({
  type: "object",
  required: ["id", "name", "plan"],
  properties: { id: { type: "integer" }, name: { type: "string" }, plan: { enum: ["free", "pro"] } },
}));
```

`rigel.request` is the request as it was sent (variables and templates resolved), so a test can
check that too: `rigel.request.headers.get("Authorization")`.

**Desktop.** Open a request, **Scripts** tab, pick *Tests*. Send with Cmd+Enter; the
**Tests** tab of the response shows each result.

## Chaining: log in, keep the token, use it

`01-login` saves the token; `02-me` sends it:

```js
// 01-login.req.toml, tests
const body = rigel.response.json();
rigel.environment.set("token", body.token);
rigel.environment.set("user_id", String(body.user.id));
```

```toml
# 02-me.req.toml
[auth]
type = "bearer"
token = "{{token}}"

# No-code alternative to a script: copy a response field into a variable.
[[extract]]
name = "plan"
from = "json"
path = "$.plan"
```

Requests run in `seq` order. Values set by scripts live for the run (in the desktop app: while
the collection stays open); they are never written back to
`environments/local.toml` or any other file, so tokens never end up in git. `rigel.execution.setNextRequest("name")`
jumps to another request when order alone is not enough. In the desktop app the response viewer
has **Set as variable** on a JSON value, which writes the same `[[extract]]` rule.

## Data-driven runs

`data/notes.csv`:

```csv
note_id,title
1,Buy milk
2,Write docs
3,Call Grace
```

Every request runs once per row; columns are variables (`{{note_id}}`) and
`rigel.iterationData.get("note_id")`:

```sh
RIGEL_SECRET_PASSWORD=lovelace rigel run . -e local --trust -d data/notes.csv
```

```text
→ 03 One note per data row (iteration 3)
  GET http://127.0.0.1:4010/notes/3 [200 OK, 67 B, 1 ms]
  ✓ note 3: status 200
  ✓ note 3: asked for the right id
  ✓ the plan extracted by the previous request is set

                executed  failed
  iterations           3       0
  requests             9       0
  tests               33       0

  total run duration: 700 ms
  seed: 3202595196 · run id: a1b0498c
  ✓ all passed
```

`-d data/notes.json` takes a JSON array of objects. `-n 10` forces an iteration count.

**Desktop.** **Runner: run collection…** (Cmd+Alt+R), choose the data file and press Run.

## Reports for CI

```sh
rigel run . -e local --trust -d data/notes.json -r cli -r junit -r html \
  --report-junit report.xml --report-html report.html
```

```xml
<testsuites name="rigel: Tutorial 04: Scripts and tests" tests="22" skipped="0" failures="0" errors="0" time="0.391">
    <testsuite name="01 Log in and keep the token" tests="2" skipped="0" errors="0" failures="0" time="0.011">
        <testcase name="status is 200" classname="01 Log in and keep the token"/>
```

Also `-r json` and `-r markdown` (for PR comments). Exit codes: 0 all passed, 1 failures, 2
usage error, 3 network or I/O, 4 configuration. `--bail` stops at the first failure.

## Run history, diffs and baselines

Assertions check what you thought of. A baseline catches the rest: a stored run keeps every
response, and the next run is compared field by field.

`runs/smoke.run.toml` saves how to run (commit it):

```toml
name = "smoke"
description = "Every request once against the local mock. Stored in .rigel/runs/ for history and diffs."
environment = "local"
```

```sh
export RIGEL_SECRET_PASSWORD=lovelace
rigel run --config runs/smoke.run.toml --trust      # stores the run in .rigel/runs/ (not committed)
rigel runs list
rigel runs baseline latest
```

```text
20261203-223736-smoke  pass  smoke          local         3 req   0 failed    348 ms  2026-12-03 22:37:36
Pinned 20261203-223736-smoke as the baseline of smoke.
```

Now the API changes: `GET /me` returns `"name": "Ada Lovelace"` instead of `"Ada"`. No test
checks the name, so the run is green, but the baseline notices and the exit code is 1:

```sh
rigel run --config runs/smoke.run.toml --trust --against-baseline; echo "exit $?"
```

```text
saved run 20261203-224225-smoke (rigel runs show 20261203-224225-smoke)
baseline 20261203-223736-smoke: 1 request(s) differ (rigel runs diff 20261203-223736-smoke 20261203-224225-smoke)
  02-me.req.toml: 1 change(s)
...
  ✓ all passed
exit 1
```

```sh
rigel runs diff baseline latest
```

```text
20261203-223736-smoke  ->  20261203-224221-smoke
1 of 3 request(s) differ (1 change(s))

02-me.req.toml  GET  1 change(s)  (3 ms -> 1 ms)
  ~ $.name: "Ada" -> "Ada Lovelace"
```

If the change is expected, pin the new run (`rigel runs baseline latest`) or ignore the field
in `runs/diff.toml`:

```toml
[requests."02-me"]
ignore = ["$.name"]
```

```text
20261203-223736-smoke  ->  20261203-224225-smoke
0 of 3 request(s) differ (0 change(s))
```

Volatile headers (`Date`, request ids, `Set-Cookie` values) are skipped already. More:
`rigel runs show latest`, `rigel runs compare <a> <b>`, `rigel runs prune --keep 20`.

**Desktop.** **Runs: saved runs and history** (Cmd+Alt+U) lists the same stored runs.

Next: [End-to-end with real services](05-end-to-end-services.md).

## Debugging what was sent: Network log and attempts

The **Network log** (View → Network Log, ⌘⇧L, or "Network log" in ⌘K) lists every exchange the
app put on the wire, from Send, the collection runner, `rigel.sendRequest` and load tests (the
first 50 load-test requests plus every failure). It shows each request exactly as sent: the
method, URL, every header and body, the response, the timing phases and the redirects.

- Search the list, show only errors, filter by status class (2xx, 3xx, 4xx, 5xx) or by host.
- The detail has Request, Response and Timing tabs. Bodies are pretty-printed, and images are
  rendered.
- Secrets are masked until you reveal them. **Copy as cURL** and **Export HAR** (one exchange or
  the whole list, HAR 1.2) are always masked.
- **Report a problem** opens the report dialog with the masked exchange attached.
- The log lives in the app's data directory (never in the collection or in git). It keeps the
  last 1,000 exchanges and 200 MB. Bodies over 1 MB are stored cut short;
  **Save full body…** is offered while the full body is still in memory. Turn recording off or
  clear the log from the window's toolbar.

![The Network log with a pretty-printed JSON response](../screenshots/preview-netlog/netlog-detail-json.png)

### Attempts of one request

Every send of a request is kept as an attempt (up to 100 per request). The response area shows
**Attempt 12 of 12**. Expand it to list each attempt's time, status, duration and size. A
**request changed** marker shows when the request sent differs from the attempt before it. Click
an attempt to open it in the Network log. There you can **Restore this request** (it loads into
the editor as an unsaved change), **Compare with…** another attempt, copy it as cURL or report
it.

![The attempts of one request](../screenshots/preview-netlog/attempts.png)

On the command line, `rigel run --har run.har` writes every exchange of a run as a masked
HAR 1.2 file.
