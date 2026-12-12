# Mock servers

A mock lets the frontend team, a CI job or a test run work before the real API exists, or
without it. Rigel mocks from an OpenAPI spec, a Postman collection, a HAR file or a Rigel
collection. It can check requests against the spec, misbehave on purpose, and record a real API
once to replay it offline.

## In the app

Open **Mocks** on the rail (Cmd+Alt+S), then **Mock from file…** and pick your OpenAPI spec. The
server starts at once. For a spec, a **Validate** switch checks every request against it. The
window lists every request the mock answered, the route it matched and any fault:

![The Mock servers window: the address, a table of requests with their route and status, and Record and Mock from file buttons](../images/mock-servers.png)

## From an OpenAPI spec (CLI)

```sh
rigel mock --from api.yaml --validate --port 4010
```

```text
OpenAPI: api.yaml
validating requests against api.yaml
METHOD  PATH      EXAMPLE   STATUS
GET     /pets     200 two   200
POST    /pets     201       201
GET     /pets/:id 200       200
GET     /pets/:id 404       404
mocking 4 example(s) on http://127.0.0.1:4010
```

How a response is chosen:

- The spec's `example` or named `examples`. When several match, a 2xx wins, then the first.
- No example? A body is generated from the response schema.
- `Prefer: code=404` picks a documented status. `Prefer: example=200 empty` picks a named example
  (named `<status> <example key>`).

```sh
curl -s -H 'Prefer: code=404' http://127.0.0.1:4010/pets/1
```

With `--validate`, a request that breaks the spec gets `400 application/problem+json` that
explains why.

## From Postman or HAR

`--from` detects the format:

```sh
rigel mock --from pets.postman_collection.json --port 4011
rigel mock --from pets.har --port 4012
```

Postman saved responses become examples. Pick one with the `x-rigel-example` header. Credential
headers such as `Set-Cookie` are dropped from HAR files.

## Make it misbehave

```sh
rigel mock --from api.yaml --fault 'GET /pets=status:503@1' --log --port 4014
```

The first matching request gets a 503, the next one is normal. Fault kinds: `latency:MS`,
`status:CODE`, `drop`, `slow:MS` and `garbage`. Use them to test how your app handles a failing
dependency.

Inside a run, `rigel run <collection> --mock <dir>` starts a mock for the run and gives scripts
`rigel.mock` (`verify`, `calls`, `fault`).

## Record a real API, replay it offline

`rigel mock record` sends each request of a collection once and saves the response as an example
on the request file:

```sh
rigel mock record . -e local --dry-run      # see what would be saved
rigel mock record . -e local                # save (a trusted project)
rigel mock .                                # serve the recordings
```

Recordings never contain credentials: `Authorization`, `Cookie` and `Set-Cookie` are dropped,
secret values are masked, and anything the secret scanner flags becomes `[REDACTED]`. In the app,
use the Mocks window's **Record** button.

## Use a mock in a project

Put a mock in your Test services settings (`[mock]` in `services/services.toml`) so it starts
with mail and SMS capture. See [Fake services](test-services.md).
