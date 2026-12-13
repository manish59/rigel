# Mock server

Build and test a client before the API exists: Rigel serves a mock straight from an OpenAPI
spec.

```sh
rigel mock --from api.yaml --port 4010 --validate     # terminal 1
rigel run .                                            # terminal 2
```

| Request | Shows |
|---|---|
| `01 The spec's example` | the first example of the success response |
| `02 Pick a named example` | `Prefer: example=200 empty` picks another one |
| `03 A body generated from the schema` | no example: a body that fits the schema |
| `04 Force a documented error` | `Prefer: code=404` |
| `05 The mock rejects a bad request` | `--validate`: `400 application/problem+json` |

## More

- `rigel mock --from` also takes a Postman collection, a HAR file or a Rigel collection
  directory (its saved examples).
- `rigel mock record` saves real responses as examples while you use the real API.
- `rigel run . --mock <collection>` starts a mock for the length of a run and enables
  `rigel.mock.verify` / `rigel.mock.calls` to assert what your app called.
- Point the same tests at the real API once it exists: set `base_url` with
  `--env-var base_url=https://...` (tests 02, 04 and 05 are about the mock itself).
