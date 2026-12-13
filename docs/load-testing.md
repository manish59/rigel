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
assertion (a failed `rigel.test`) and other.

## Safety

- Loopback, private and link-local hosts are allowed. Anything else needs `--yes` (the desktop
  app asks, naming the host and the peak), or `allow_hosts = ["*.staging.example.com"]` in the
  profile. Entries match `host`, `host:port` or `*.suffix`; `*.example.com` does not match
  `example.com` itself, so list both. Write `allow_hosts` above the first `[table]` header:
  after `[[stages]]` or `[[thresholds]]` it belongs to that table, and the profile is
  rejected with an "unknown field" error naming the key and line. A URL built by a script
  at run time is checked too.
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

## Worker threads

Load is generated by several worker threads (`--workers N`, `workers = N` in a profile; default
one per CPU core, never more than 64 or than the peak load needs). Each worker has its own
runtime, script engine, HTTP connection pool and metrics; they share the plan. Virtual users are
numbered globally and dealt out round-robin, so user `n` has the same seed, data row and
chained variables whatever the worker count; `--iterations` stays exact; the arrival rate is
split evenly; `--max-vus` is one global cap. Results are merged four times a second, so
thresholds, `--abort-on-fail` and the live view see the whole run. `--workers 1` runs everything
on one thread. See ADR 0014 (addendum) for the design.

## Performance

`scripts/bench-load.sh` runs `rigel load` (release build) against a small local Rust server
(`crates/rigel-cli/examples/bench_server.rs`, keep-alive, tiny JSON reply), so the numbers
measure the load generator and nothing leaves the machine.

Machine: Apple M1 Max (10 cores: 8 performance, 2 efficiency), macOS 26.5, release build
without Python, 64 virtual users, 6 s per cell, one run per cell, 2026-12-03. The machine was
shared and busy (load average 15 to 55 during the runs, bench server on 2 more threads), so
read the *relative* column; absolute numbers will be higher on an idle box. "cores" is CPU
seconds per wall second used by the whole `rigel` process.

| Shape | Before (one thread) | workers=1 | workers=2 | workers=4 | workers=8 | workers=10 |
|---|---|---|---|---|---|---|
| GET, trivial: req/s | 38,051 | 50,606 | 75,147 | **128,003** | 128,979 | 124,258 |
| p50 / p99 ms | 1.67 / 1.94 | 1.22 / 1.81 | 0.83 / 1.27 | 0.47 / 0.99 | 0.45 / 1.01 | 0.45 / 1.83 |
| cores used | 2.2 | 1.0 | 2.0 | 3.9 | 5.9 | 5.8 |
| speedup vs workers=1 | | 1.00x | 1.48x | 2.53x | 2.55x | 2.46x |
| POST JSON with `{{vars}}`: req/s | 33,874 | 44,329 | 65,328 | 114,043 | **123,390** | 118,379 |
| p50 / p99 ms | 1.87 / 2.29 | 1.38 / 2.06 | 0.95 / 1.46 | 0.53 / 1.05 | 0.46 / 1.10 | 0.45 / 2.13 |
| cores used | 2.1 | 1.0 | 2.0 | 3.9 | 6.0 | 5.9 |
| speedup vs workers=1 | | 1.00x | 1.47x | 2.57x | 2.78x | 2.67x |
| GET + pre-request JS: req/s | 11,783 | 11,741 | 12,109 | 12,480 | 12,200 | 11,787 |
| p50 / p99 ms | 2.27 / 5.60 | 1.57 / 5.60 | 2.37 / 7.29 | 2.58 / 8.45 | 2.14 / 18.43 | 2.38 / 16.38 |
| cores used | 7.4 | 7.2 | 7.5 | 7.9 | 7.8 | 7.6 |

What the numbers say:

- Plain requests scale with workers until the box runs out of cores: about 3.4x the old
  throughput at 4 workers (38k to 128k req/s), and a single worker is already faster than
  before (1.3x) because per-journey overhead was trimmed (below). Past 4 to 8 workers the load
  generator, the server and the other tenants of the machine share the same cores.
- Scripts are CPU-bound in QuickJS, not in orchestration: they already ran on the runtime's
  blocking threads, used about 7 cores before and after, and cost about 0.6 ms of CPU each
  (the sandbox loads its JavaScript prelude for every script run; a fresh context per run is
  what keeps scripts isolated). More workers cannot help until that cost drops; this is the
  next bottleneck for script-heavy load.
- One HTTP client per worker beats one shared client by about 2.2x (workers=4, trivial GET:
  127,913 vs 58,529 req/s; POST: 116,664 vs 53,782), so each worker has its own connection
  pools. `RIGEL_LOAD_SHARED_CLIENT=1` selects the shared client for comparison.
- Per-journey trims that apply to every worker count: the run id no longer calls the OS for
  entropy and the `fixtures/` directory is probed once per test instead of once per journey
  (together about a fifth of the CPU of a trivial request in the profile).

Reproduce: `scripts/bench-load.sh` (`WORKERS="1 2 4 8" DURATION=10s SHAPES="trivial post"`;
`BIN=/path/to/old/rigel` benchmarks another binary, e.g. a baseline build).

## Limits

Bytes sent are not measured yet. A script's JavaScript prelude is loaded for every script run
(about 0.1 ms of CPU each), so scripted requests cost more than plain ones; they scale with the
worker count, but a request with several scripts is bound by that cost, not by the network. See
the project audit for the full list.
