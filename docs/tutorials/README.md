# Rigel tutorials

Short, hands-on guides. Each one has a runnable collection in
[`examples/tutorials/`](../../examples/tutorials) that talks only to a local mock server, so you
need no account, no internet and no real API. Every command and every output below was copied
from a real run.

| # | Tutorial | You learn | Needs |
|---|---|---|---|
| 1 | [Getting started](01-getting-started.md) | install, first request, collections, environments, secrets | nothing |
| 2 | [Templates in depth](02-templates.md) | `{{var}}` vs Jinja expressions, filters, `if`, `for`, JSON bodies, escaping, errors | nothing |
| 3 | [Fake and dynamic data](03-fake-data.md) | all 104 `{{$random...}}` variables, `faker.*`, seeds, unique data per run | nothing |
| 4 | [Scripts and tests](04-scripts-and-tests.md) | `pm.test`/`expect`, chaining a token, data files, reports, run history and baselines | nothing |
| 5 | [End-to-end with real services](05-end-to-end-services.md) | database checks, Kafka/RabbitMQ, webhooks, S3, logs | Docker |
| 6 | [Mock servers](06-mock-servers.md) | mock from OpenAPI, Postman or HAR; validation; faults; record mode | nothing |
| 7 | [Working with git](07-git.md) | clone, request-level diff, per-field merge conflicts, pull requests | git |
| 8 | [Import, export, proxy and load](08-import-export-load.md) | Postman/cURL/OpenAPI import, export, proxies, the interceptor, load tests | nothing |

## The pattern every tutorial uses

```sh
cd examples/tutorials/01-getting-started
rigel mock --from api.yaml --port 4010      # terminal 1: a fake API from the spec in the folder
rigel run . -e local --trust                # terminal 2: run the collection against it
```

The environment `local` points `{{base}}` at `http://127.0.0.1:4010`. `--trust` lets the
collection's test scripts run (collections you did not create run without scripts until you
trust them; `rigel trust .` makes it permanent).

In the desktop app: **File > Open** the tutorial folder, pick the `local` environment in the
top bar, and press **Cmd+Enter** (Ctrl+Enter on Linux and Windows) to send the open request.

## Kept honest by a test

`cargo test -p rigel-cli --test tutorials` starts each tutorial's mock and runs its collection;
every test must pass. Tutorial 5 needs the Docker stack; with it running,
`RIGEL_TEST_SERVICES=1 cargo test -p rigel-cli --test tutorials` checks it too.

Found something confusing? Please open an issue.
