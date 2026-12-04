# GraphQL

| Request | Shows |
|---|---|
| `01 Query with variables` | a query, its variables, "no errors" and field checks |
| `02 Mutation reusing a value` | a mutation whose variables use a value saved by `01` |
| `03 Errors come back in the body` | GraphQL errors arrive with status 200: check `errors` |

The requests use the GraphQL body type: the query and its variables are kept apart, and the
desktop app completes fields once it knows your schema.

## Run it offline

```sh
rigel mock --from api.yaml --port 4010     # terminal 1
rigel run .                                # terminal 2
```

`api.yaml` describes `/graphql` as plain HTTP with three canned answers. Requests `02` and
`03` pick theirs with a `Prefer: example=...` header; a real GraphQL server ignores it.

## Point it at your app

Set `base_url` in `environments/my-app.toml`, delete the `Prefer` headers, change the
queries to your schema, then:

```sh
rigel run . -e my-app
```

For subscriptions (graphql-ws), see the Realtime template.
