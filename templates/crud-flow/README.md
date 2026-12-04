# Chained CRUD flow

Five requests that run in order and hand data to each other:

| Request | Shows |
|---|---|
| `01 Create an item` | POST, then save the new id with `pm.collectionVariables.set` |
| `02 Read it back` | `{{item_id}}` in the URL; compare with what was sent |
| `03 Update it` | PUT and check the new values |
| `04 Delete it` | DELETE (200 or 204) |
| `05 Confirm it is gone` | 404 after the delete |

The collection's teardown script (in `rigel.toml`) deletes the item when the flow stops
early, so a failed run leaves no test data behind.

## Run it offline

```sh
rigel mock --from api.yaml --port 4010     # terminal 1
rigel run .                                # terminal 2
```

The mock is stateless: it always answers with the examples in `api.yaml`. Request `05` sends
`Prefer: code=404` to get the documented 404; your app ignores that header.

## Point it at your app

Set `base_url` in `environments/my-app.toml` (a test system: this flow writes data), then:

```sh
rigel run . -e my-app
```
