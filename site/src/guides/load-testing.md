# Load testing

`rigel load` and the desktop **Load test** window run your requests from many virtual users and
report throughput, latency percentiles and errors. It uses the normal send path, so auth,
variables chained between steps, scripts and assertions work exactly as in a run.

## In the app

Open **Load tests** on the rail (Cmd+Alt+L on macOS, Ctrl+Alt+L elsewhere), or right-click a
request or folder and choose **Load test…**. The left side is the form: target, environment,
executor, users or rate, duration or stages, think time, data file, seed and thresholds. The right
side streams tiles, charts, thresholds and a per-request table. Use **Start** and **Stop**, and
export JSON or HTML.

![The Load test window showing live tiles, latency charts, thresholds and a per-request table](../images/load-test-results.png)

## On the command line

```sh
rigel load ./shop --folder checkout --vus 50 --duration 2m \
  --threshold 'p95<300ms' --threshold 'error_rate<1%' \
  --out load.json --html load.html
```

The exit code is **0** when every threshold holds and **1** when one fails, so it works as a CI
gate.

## What gets loaded

`--request NAME|PATH` loads one request. `--folder NAME|PATH` (or no flag) loads a **journey**:
the requests run in order for each virtual user, and a value one step sets (such as a login token)
is available to the next step, per user. Data rows (`--data users.csv`) give each user its own
values.

## Shapes of load

| Flags | Model |
|---|---|
| `--vus 50 --duration 2m` | 50 users loop the journey for 2 minutes |
| `--stage 30s:50 --stage 2m:50 --stage 10s:0` | Ramp up to 50, hold, ramp down |
| `--vus 10 --iterations 1000` | 10 users share exactly 1000 journeys |
| `--rate 200/s --duration 1m --max-vus 400` | 200 journeys per second whatever the response time |

`--think 250ms` or `--think 100ms-1s` waits between requests. `--seed N` makes fake data and think
times reproducible.

## Thresholds

`--threshold 'p95<300ms'` (repeat it). Metrics: `min`, `avg`, `p50`, `p90`, `p95`, `p99`, `max`,
`error_rate`, `rps`, `requests`, `failed`. Prefix a request name to scope one request:
`'[Login] p99<800ms'`. `--abort-on-fail` stops the run as soon as a latency or error threshold
fails.

## Saved profiles

`load/checkout.load.toml` in the collection, shared in git:

```toml
name = "Checkout"
executor = "vus"
think = "100ms-500ms"
data_file = "data/users.csv"

[target]
path = "checkout"

[[stages]]
duration = "30s"
target = 50

[[stages]]
duration = "2m"
target = 50

[[thresholds]]
expr = "p95<300ms"
abort = true

[[thresholds]]
expr = "error_rate<1%"
```

```sh
rigel load ./shop --profile checkout
```

## Safety

- Loopback, private and link-local hosts are allowed. Anything else needs `--yes` (the app asks,
  naming the host), or `allow_hosts` in the profile.
- Hard caps refuse typos: `cap_vus` (default 1000) and `cap_rate` (default 5000/s).
- Ctrl-C (the app: Stop) ends gracefully.
- Only load test systems you own or are allowed to test.

The ShopKit example has two ready profiles, `browse` and `checkout`
([ShopKit](../connecting/shopkit.md)).
