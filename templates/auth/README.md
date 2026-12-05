# Auth flows

| Request | Shows |
|---|---|
| `01 Bearer token` | a static token as `Authorization: Bearer` |
| `02 API key in a header` | an API key header (or query parameter) |
| `03 OAuth2 client credentials` | Rigel fetches, caches and sends an OAuth2 token |
| `04 Log in and keep the token` | save a token from a response into a variable |
| `05 Reuse the token` | send that variable in the next request |

## Run it offline

```sh
rigel mock --from api.yaml --port 4010     # terminal 1
rigel run .                                # terminal 2
```

The `local` environment (selected by default) holds stand-in values (`example-...`) that only
the mock accepts.

## Point it at your app

Credentials never go in files. The `my-app` environment lists them as secret variables with
no value:

- Desktop: pick `my-app` in the environment menu and fill in the secrets; they are stored in
  the OS keychain.
- CLI / CI: set `RIGEL_SECRET_API_TOKEN`, `RIGEL_SECRET_API_KEY`,
  `RIGEL_SECRET_CLIENT_SECRET` and `RIGEL_SECRET_PASSWORD`, then `rigel run . -e my-app`.

Change `token_url` in `03` to your identity provider, and the paths to your API.
