# 6. Mock servers

A mock lets the frontend team, a CI job or a test run work before the real API exists, or
without it. Rigel mocks from an OpenAPI spec, a Postman collection, a HAR file or a Rigel
collection, can validate requests against the spec, can misbehave on purpose, and can record a
real API once to replay it offline.

Example: [`examples/tutorials/06-mock-servers`](../../examples/tutorials/06-mock-servers)

## From an OpenAPI spec

```sh
cd examples/tutorials/06-mock-servers
rigel mock --from api.yaml --validate --port 4010
```

```text
OpenAPI: api.yaml
warning: no `servers` defined; baseUrl defaults to http://localhost
validating requests against api.yaml
METHOD  PATH      EXAMPLE   STATUS
GET     /pets     200 two   200
GET     /pets     200 empty 200
POST    /pets     201       201
GET     /pets/:id 200       200
GET     /pets/:id 404       404
mocking 5 example(s) on http://127.0.0.1:4010
```

How a response is chosen:

- The spec's `example` or named `examples`. When several match, a 2xx wins, then the first one.
- No example? A body is generated from the response schema (`GET /pets/{id}` here).
- `Prefer: code=404` picks a documented status; `Prefer: example=200 empty` picks a named
  example (the name is `<status> <example key>`, as in the table above). The bare key
  (`Prefer: example=empty`) works too when only one example has it.

```sh
curl -s -H 'Prefer: code=404' http://127.0.0.1:4010/pets/1
```

```text
{
  "error": "not found"
}
```

With `--validate`, a request that breaks the spec gets `400 application/problem+json`:

```sh
curl -s -X POST -H 'Content-Type: application/json' -d '{"name":"Nemo","kind":"fish"}' http://127.0.0.1:4010/pets
```

```text
{"type":"about:blank","title":"Request does not match the API spec","status":400,"detail":"POST /pets: request body $.kind: \"fish\" is not one of the allowed `enum` values","operation":"POST /pets","errors":[{"in":"body","name":"$.kind","message":"\"fish\" is not one of the allowed `enum` values"}]}
```

The tutorial collection checks all of this; run it in a second terminal:

```sh
rigel run . -e local --trust
```

```text
→ 01 List pets (spec example)
  GET http://127.0.0.1:4010/pets?limit=10 [200 OK, 120 B, 11 ms]
  ✓ status is 200
  ✓ the spec's first example

→ 02 Pick a named example with Prefer
  GET http://127.0.0.1:4010/pets?limit=10 [200 OK, 2 B, 0 ms]
  ✓ the 'empty' example
...
→ 05 Validation rejects a bad request
  POST http://127.0.0.1:4010/pets [400 Bad Request, 301 B, 1 ms]
  ✓ status is 400
  ✓ problem+json explains why
```

**Desktop.** **Mock: open servers** (Cmd+Alt+S) > **Mock from file…** > pick `api.yaml`. The
server starts at once; when the source is a spec, a **Validate** switch turns on request
validation. The window lists every request the mock answered, its route and any fault:

![The Mock servers window (built-in demo data)](img/06-mock-servers.png)

## From Postman or HAR

`--from` detects the format:

```sh
rigel mock --from sources/pets.postman_collection.json --port 4011
rigel mock --from sources/pets.har --port 4012
```

```text
Postman: sources/pets.postman_collection.json
METHOD  PATH      EXAMPLE   STATUS
GET     /pets     two       200
GET     /pets/:id found     200
GET     /pets/:id not found 404
mocking 3 example(s) on http://127.0.0.1:4011
```

```text
HAR: sources/pets.har
METHOD  PATH  EXAMPLE STATUS
GET     /pets 200     200
mocking 1 example(s) on http://127.0.0.1:4012
```

Postman saved responses become examples; pick one by name with the `x-rigel-example` header:

```sh
curl -s -H 'x-rigel-example: not found' http://127.0.0.1:4011/pets/5
```

```text
{"error": "not found"}
```

From a HAR file (a browser's "Save all as HAR"), credential headers such as `Set-Cookie` are
dropped. `:id`, `{id}` and `{{var}}` path segments match any value. A Postman request without a
saved response answers a generated `200`.

## Make it misbehave

```sh
rigel mock --from api.yaml --fault 'GET /pets=status:503@1' --log --port 4014
```

The first matching request gets 503, the next one is normal:

```text
GET /pets?limit=1 -> 503 (GET /pets / 200 two)  [status 503]
GET /pets?limit=1 -> 200 (GET /pets / 200 two)
```

Fault kinds: `latency:MS`, `status:CODE`, `drop`, `slow:MS`, `garbage`. Inside a run,
`rigel run <collection> --mock <dir>` starts a mock for the run and gives scripts `rigel.mock`
(`verify`, `calls`, `fault`), see [testing-guide.md](../testing-guide.md#12-mock-saved-examples-as-a-server).

## Record a real API, replay offline

`rigel mock record` sends each request of a collection once and saves the response as an example
on the request file. Here the running mock plays the "real" API:

```sh
rigel mock record . -e local --dry-run
```

```text
recorded  01 List pets (spec example) -> 200
recorded  02 Pick a named example with Prefer -> 200
recorded  03 Body generated from the schema -> 200
recorded  04 Force a documented error status -> 404
recorded  05 Validation rejects a bad request -> 400
would save 5 example(s) in 5 request file(s); serve them with `rigel mock .`
```

Without `--dry-run` (on a trusted collection, `rigel trust .`) it writes `[[examples]]` into the
request files; `--folder` limits the pass. Then `rigel mock .` serves the recordings:

```sh
rigel mock record . -e local --folder "01 List pets (spec example)"
rigel mock . --port 4013
```

```text
recorded  01 List pets (spec example) -> 200
saved 1 example(s) in 1 request file(s); serve them with `rigel mock .`
```

```text
METHOD  PATH  EXAMPLE      STATUS
GET     /pets Recorded 200 200
mocking 1 example(s) on http://127.0.0.1:4013
```

Recordings never contain credentials: `Authorization`, `Cookie` and `Set-Cookie` are dropped,
secret values are masked, anything the secret scanner flags becomes `[REDACTED]`. **Desktop:**
Mock servers window > pick the environment > **Record**.

Next: [Working with git](07-git.md).
