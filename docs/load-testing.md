# Load testing

`rigel load` and the desktop **Load test** window drive your collection from many virtual users
(VUs) and report throughput, latency percentiles and errors. It reuses the normal send path, so
auth, variables chained between steps, scripts and assertions work exactly as in a run. Design:
`docs/decisions/0014-load-testing-on-the-send-path.md`.

```sh
rigel load ./shop --folder checkout --vus 50 --duration 2m \
  --threshold 'p95<300ms' --threshold 'error_rate<1%' \
  --out load.json --html load.html
```

The exit code is 0 when every threshold holds, 1 when one fails (use it as a CI gate), and the
usual 2/3/4 for usage, I/O and configuration errors. `--json` prints the report to stdout.

## What gets loaded

`--request NAME|PATH` loads one request. `--folder NAME|PATH` or no flag loads a *journey*: the
requests run in order for each virtual user, with variables set by one step (a token from
`login`) available to the next, per user. Data rows (`--data users.csv|json`) give each user
its own values (`{{user}}`); the `vus` executor pins row `n` to VU `n`, the others cycle rows.

## Shapes of load

| Flags | Model |
|---|---|
| `--vus 50 --duration 2m` | Closed: 50 users loop the journey for 2 minutes. |
| `--stage 30s:50 --stage 2m:50 --stage 10s:0` | Closed, ramping: users climb to 50, hold, ramp down. |
| `--vus 10 --iterations 1000` | Closed: 10 users share exactly 1000 journeys. |
| `--rate 200/s --duration 1m --max-vus 400` | Open: 200 journeys per second whatever the response time. |
| `--rate 50/s --stage 30s:200 --stage 1m:200` | Open, ramping rate. |

With the open model, a journey that cannot start because `max-vus` are all busy is counted as
*dropped*; if you see drops the server (or `max-vus`) is the limit. For a single-request target a
journey is one request, so journeys per second equals requests per second.

`--think 250ms` or `--think 100ms-1s` waits that long (a fixed value or a random value in the
range) between requests of a journey and after each journey. `--seed N` makes faker data and
think times reproducible per VU.

## Thresholds

`--threshold 'p95<300ms'` (repeatable). Metrics: `min`, `avg`, `p50`/`med`, `p90`, `p95`, `p99`,
`max` (latency; `us`, `ms`, `s`), `error_rate` (`1%`), `rps`, `requests`, `failed`. Prefix a
request name to scope one request: `'[Login] p99<800ms'`. `--abort-on-fail` stops the run as
soon as a latency or error threshold fails (`rps` and totals are only judged at the end).

Errors are counted by kind: HTTP status 400 and above, timeout, connect (DNS, refused, reset),
assertion (a failed `pm.test`) and other.

## Safety

- Loopback, private and link-local hosts are allowed. Anything else needs `--yes` (the desktop
  app asks, naming the host and the peak), or `allow_hosts = ["*.staging.example.com"]` in the
  profile. A URL built by a script at run time is checked too.
- The workspace policy (`--policy`, `.rigel/policy.toml`) applies to every send.
- Hard caps refuse typos: `cap_vus` (default 1000), `cap_rate` (default 5000/s); raise them in
  the profile on purpose.
- `Ctrl-C` (desktop: Stop) ends gracefully: no new journeys, in-flight requests finish or time
  out (`grace`, default 10s).
- Only load test systems you own or are allowed to test.

## Saved profiles

`load/<name>.load.toml` in the collection, shared in git:

```toml
name = "Checkout"
executor = "vus"            # vus | iterations | arrival-rate
think = "100ms-500ms"
data_file = "data/users.csv"
timeout_ms = 10000

[target]
path = "checkout"           # request or folder; empty = whole collection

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

Run it with `rigel load ./shop --profile checkout`. Flags override the profile.

## The report

`--out report.json` (schema version 1, additive changes only):

```text
{ schema, name, collection, environment?, started_at, duration_ms, seed, cancelled,
  aborted_by?, passed, hosts[], profile{...},
  stats { elapsed_ms, vus, requests, failed, iterations, dropped_iterations, rps_now, rps_avg,
          error_pct, bytes_in, errors{http,timeout,connect,assertion,other},
          latency{count,min_ms,mean_ms,p50_ms,p90_ms,p95_ms,p99_ms,max_ms},
          series[ {t,requests,failed,vus,p50_ms,p95_ms,p99_ms,max_ms,error_pct,bytes_in} ],
          per_request[ {name,path,method,requests,failed,errors,bytes_in,latency} ],
          thresholds[ {expr,request?,metric,op,limit,value,unit,passed} ] } }
```

`--html report.html` is one self-contained file (inline CSS and SVG charts, no scripts, no
network) with summary tiles, thresholds, throughput, latency and error charts and the
per-request table.

## Desktop

Open it from the command palette (Load test), View, the shortcut (Cmd/Ctrl-Alt-L), or the
right-click menu of a request or folder (Load test...). The left side is the profile form
(target, environment, executor, users or rate, duration or stages, think time, data file, seed,
thresholds, save profile); the right side streams tiles, charts, thresholds and the per-request
table, with Start/Stop, JSON/HTML export and the list of past runs (`.rigel/load-runs/`).

## Limits

Orchestration runs on one thread (network I/O is parallel), which is plenty for thousands of
requests per second against real APIs but caps raw throughput for trivial requests. Bytes sent
are not measured yet. See the project audit for the full list.
