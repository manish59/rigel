# Load / performance

The same requests and tests you run functionally, run by many virtual users at once.

| File | What it is |
|---|---|
| `01-list-products.req.toml`, `02-product.req.toml` | the journey each virtual user repeats |
| `load/smoke.load.toml` | ramp to 5 users for 15 s; p95 under 500 ms, errors under 1% |

## Run it offline

```sh
rigel mock --from api.yaml --port 4010                 # terminal 1
rigel run .                                            # terminal 2: functional check first
rigel load . --profile smoke --html load-report.html   # then the load
```

The run fails (exit code 1) when a threshold fails; `abort = true` stops it early. Flags
override the profile: `--vus 20 --duration 1m --threshold 'p99<1s'`.

In the desktop app, open the Load tool, pick the `smoke` profile and press Start.

## Point it at your app

Set `base_url` in `environments/my-app.toml` (a staging system, never production unless you
mean it), then:

```sh
rigel load . -e my-app --profile smoke
```

Rigel asks before loading a non-local host (`-y` confirms). Only load systems you own or are
allowed to test. More: `docs/load-testing.md`.
