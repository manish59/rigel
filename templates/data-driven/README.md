# Data-driven

One request, many cases: every row of a data file is one iteration, with its own input and
its own expected result.

| File | What it is |
|---|---|
| `01-signup-per-row.req.toml` | POST `/signups` with `{{email}}` and `{{plan}}` from the row |
| `data/signups.csv` | three rows: two good sign-ups, one bad email (422) |
| `data/signups.json` | the same idea as a JSON array of objects |
| `runs/all-rows.run.toml` | a saved run that uses the CSV |

Inside scripts, `rigel.iterationData.get("email")` reads the current row and
`rigel.info.iteration` is its index.

## Run it offline

```sh
rigel mock --from api.yaml --port 4010     # terminal 1
rigel run . -d data/signups.csv            # terminal 2: one iteration per row
rigel run . -d data/signups.json
rigel run . --config runs/all-rows.run.toml
```

The request sends `Prefer: code={{expected_status}}`, which makes Rigel's mock answer with
the status the row expects. Your app ignores that header.

## Point it at your app

Set `base_url` in `environments/my-app.toml`, replace the rows with your own cases, then:

```sh
rigel run . -e my-app -d data/signups.csv
```
