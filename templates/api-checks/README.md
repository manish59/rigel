# API checks

The everyday checks on one API, one request each:

| Request | Shows |
|---|---|
| `01 Health` | status code, a header, response time, JSON fields |
| `02 List users` | arrays, field types, a rule every item follows |
| `03 One user matches a JSON Schema` | the whole shape in one assertion |
| `04 Unknown user` | a negative check (404, not 500) |

## Run it offline

`api.yaml` describes a small Users API. Rigel's mock serves it:

```sh
rigel mock --from api.yaml --port 4010     # terminal 1
rigel run .                                # terminal 2
```

## Point it at your app

Set `base_url` in `environments/my-app.toml` and run with that environment (in the desktop
app, pick `my-app` in the environment menu):

```sh
rigel run . -e my-app
```

Then change the paths and fields in each request to match your API. Each request's Docs tab
says what to change.
