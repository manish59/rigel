# CLI reference

The `rigel` command does what the app does, for terminals, CI and scripts. Run `rigel --help` and
`rigel <command> --help` for every flag. This page lists the main commands.

## Commands

| Command | Does |
|---|---|
| `rigel new project [DIR]` | Make a folder a project (`--name`, `--base-url`) |
| `rigel new <dir> [--template ID]` | New project with a collection; `--list-templates` lists templates |
| `rigel import <file> <dir>` | Import Postman, OpenAPI, HAR, Insomnia, Bruno, cURL |
| `rigel export <dir> --format postman\|har\|postman-env\|openapi\|curl` | Export |
| `rigel run <dir>` | Run a project, folder or collection |
| `rigel send METHOD URL` | One request, like curl with assertions |
| `rigel test <path>` | Run code-first `*.test.js` files |
| `rigel env list\|use\|copy\|check` | Work with environments |
| `rigel secrets set\|delete\|get\|check\|reset` | Work with secrets |
| `rigel db`, `rigel redis`, `rigel kafka`, `rigel amqp`, `rigel mqtt`, `rigel nats`, `rigel sqs` | Query and inspect services (see `--help`) |
| `rigel grpc`, `rigel ws`, `rigel sse` | Protocol clients |
| `rigel scan secrets <dir>` | Find credentials committed by mistake |
| `rigel capture serve` | Run the mailbox, SMS and webhook capture servers |
| `rigel services init\|up\|down\|status` | Fake services as one set |
| `rigel mock --from <spec>` | Serve a mock; `rigel mock record` records a real API |
| `rigel load <dir>` | Load test |
| `rigel validate [path]` | Check files without running them |
| `rigel summary <path>` | What a folder tests, in plain English |
| `rigel prove <path>` | Check that the tests can fail |
| `rigel coverage [path]` | Which endpoints, tables and topics the tests touch |
| `rigel runs list\|show\|compare\|diff\|baseline\|prune` | Stored runs |
| `rigel trust <dir>` | Trust a project (scripts may run) |
| `rigel lint <spec>`, `rigel spec diff`, `rigel spec gen-tests`, `rigel docs` | OpenAPI tools |
| `rigel codegen <request> -t python-requests` | Code snippet for a request |
| `rigel mcp <dir>` | MCP server for AI agents |
| `rigel update check\|apply` | Update Rigel |

## `rigel run`

```sh
rigel run <dir> [-e env] [--env-var K=V] [-d data.csv] [-n 3] [--folder Users] [--bail]
                [-r cli -r junit --report-junit out.xml] [-r json]
```

| Flag | Meaning |
|---|---|
| `-e, --env <name>` | Environment (default: the selected one) |
| `--env-var K=V` | Override one value |
| `-d <file>` | CSV or JSON data file: one iteration per row |
| `-n <N>` | Number of iterations |
| `--folder <name>` | Run one folder |
| `--bail` | Stop at the first failure |
| `-r <reporter>` | `cli`, `junit`, `json`, `markdown`, `html` |
| `--capture` | Start the mail, SMS and webhook capture servers for the run |
| `--trust` | Trust the project for this run (CI) |
| `--http3` | Use HTTP/3 |
| `--correlate` | Add `traceparent` and `x-rigel-run-id` to every request |
| `--contract <spec>` | Check every response against an OpenAPI spec |
| `--timeout-request <ms>` | Per-request limit (default 300000; `0` turns it off) |
| `--parallel N`, `--shard I/N` | Parallel folders; split requests across CI jobs |
| `--save-results` | Store the run under `.rigel/runs/` |
| `--config <file>` | A saved run (`runs/smoke.run.toml`) |

The first Ctrl-C stops the run after the current request (teardown still runs, reports are
written). A second Ctrl-C exits at once.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Success |
| 1 | The run finished but requests or tests failed, or scripts were skipped because the project is not trusted |
| 2 | Usage error (bad flags or arguments) |
| 3 | Network or file I/O failure |
| 4 | Configuration error (invalid project, environment or import input) |
| 10 | `rigel update check` only: a newer release is available |

## Machine-readable output: `--json`

`--json` (anywhere on the command line) prints exactly one JSON document on stdout:

```json
{
  "schema": 1,
  "command": "run",
  "ok": true,
  "exit_code": 0,
  "data": {},
  "warnings": [],
  "error": null
}
```

On failure `error` is `{ "kind": "usage" | "io" | "config", "message": "..." }`.

## Workspace trust

A project you did not create is **untrusted** until you say so. A run on an untrusted project is
**restricted**: no scripts (so no tests), proxy and TLS overrides are ignored, and database, Kafka,
message, WebSocket and gRPC items are refused. Such a run exits 1.

```sh
rigel trust .               # trust it for good
rigel trust --list
rigel trust --revoke .
rigel run . --trust         # one run only (CI); or RIGEL_TRUST=1
```

## Check your tests

```sh
rigel validate .            # every problem as file:line with a hint; exit 1 on errors
rigel summary collections/orders/checkout
rigel prove collections/orders/checkout   # try to break the tests on purpose
rigel coverage .
```

The full CLI reference, with every option, is in the repository:
[docs/cli.md](https://github.com/manish59/rigel/blob/main/docs/cli.md).
