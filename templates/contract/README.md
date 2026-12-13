# Contract / OpenAPI

Check that the API does what its spec says, on every request, without writing a schema test
for each one.

```sh
rigel run . --contract api.yaml
```

Each exchange with a documented operation gets an extra test, `contract: GET /orders`,
that fails with one line per violation:

- an undocumented status code, a missing required response header, a wrong content type;
- a response body that breaks the schema, with its JSON path (`response body $[0].total`);
- a request that breaks it: a missing or invalid query/header parameter or body.

| Request | Shows |
|---|---|
| `01 List paid orders` | contract check plus a business rule the spec cannot express |
| `02 Create an order` | the request body is checked too |
| `03 Get one order` | `rigel.response.to.matchSchema(...)` inside a test |
| `04 Unknown order` | errors are part of the contract |

## Run it offline

```sh
rigel mock --from api.yaml --port 4010 --validate     # terminal 1
rigel run . --contract api.yaml                        # terminal 2
```

`--validate` makes the mock answer `400 application/problem+json` to requests that break the
spec, so the client side is checked as well.

Lint the spec itself with `rigel lint api.yaml`.

## Point it at your app

Replace `api.yaml` with your spec, set `base_url` in `environments/my-app.toml`, then:

```sh
rigel run . -e my-app --contract api.yaml
```

`rigel spec gen-tests api.yaml -o generated` writes positive and negative tests for every
operation if you want more.
