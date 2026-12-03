# 0014: Load testing runs on the normal send path

**Status:** accepted

## Context

Rigel is one tool for end-to-end testing. A performance test that needs a second HTTP stack,
a second scripting model or a second place to describe requests (k6, JMeter, Gatling) would
split the user's tests in two. The product rules say: integrate, one engine for visual and
code-first tests, safe by default.

## Decision

- **A load test is the collection runner, many times at once** (`rigel_engine::load`). A
  virtual user's "journey" is one runner iteration over the target (a request, a folder or the
  whole collection). So auth, variables chained between steps, pre-request and test scripts,
  assertions, the shared client and connection pool, and the workspace policy guard are the
  ones a normal run uses. Variables are per journey: the runner starts every iteration from
  fresh scopes plus the user's data row.
- **Profiles are files.** `load/<name>.load.toml` (`rigel_model::LoadProfile`), every field
  defaulted. Past results are local, `.rigel/load-runs/*.json` (the same document as
  `rigel load --out`).
- **Executors.** `vus` (closed model: N users loop the journey for a duration, optionally
  ramped through stages), `iterations` (N users share a fixed number of journeys), and
  `arrival-rate` (open model: journeys start at a constant or ramping rate regardless of
  response time, up to `max_vus` in flight; starts that find every slot busy are counted as
  `dropped_iterations`, so a saturated server shows up instead of silently lowering the rate).
- **Metrics without dependencies.** A log-linear histogram (128 sub-buckets per power of two,
  under 0.8% relative error, fixed ~36 KB, mergeable) records microseconds. One is kept overall,
  one per request and one for the current second; the second's histogram is folded into a
  chart point (rps, users, p50/p95/p99/max, error %) when the clock moves on, so memory does
  not grow with the request count. Bodies are never stored, only sizes. Latency comes from the
  client's own timer (`Timing::total_us`, new), not from script time.
- **Errors are classified**: HTTP status 400 and above, timeout, connect, assertion, other.
- **Thresholds** are strings (`p95<300ms`, `error_rate<1%`, `rps>100`, `[Login] p99<1s`),
  checked live and at the end; `abort` stops the run when one fails. The CLI exits 1 on any
  failure, which makes a load run a CI gate.
- **Graceful stop.** At the end (or on cancel or abort) no new journey starts, in-flight ones
  finish within `grace`, then the runner is told to stop after its current request, and as a
  last resort tasks are dropped five seconds later.
- **Safe by default.** Loopback, private and link-local hosts are free. Any other host needs
  `--yes` (desktop: a confirmation naming the hosts and peak) or an `allow_hosts` entry in the
  profile. The check runs before the test on the hosts the target's URLs resolve to, and again
  on every send through a `SendGuard` (`HostGate`) wrapped around the policy guard, so a URL a
  script builds at run time is covered. Hard caps (`cap_vus` 1000, `cap_rate` 5000/s) refuse
  typos; raising them is explicit in the profile. Nothing logs secrets: results carry no
  request headers or bodies.

## Consequences

- The runner's futures are not `Send`, so a virtual user cannot be moved between threads.
  The first cut ran all of them on one thread; the threading model below replaces that.
- Latency is the whole request time seen by the client (DNS and connect on a cold connection,
  then the reused pool), not a synthetic number.
- Bytes sent are not tracked yet (only bytes received).
- Protocol items other than HTTP can be in the journey and are timed, but the safety host
  check covers HTTP requests only.

## Addendum: worker threads (thread-per-core sharding)

One thread capped trivial requests at the speed of one core (VU scheduling, request
preparation, QuickJS scripts and metrics all ran there). Load now shards over worker threads.

- **W workers** (`workers` in the profile, `--workers N`, default one per core, never more than
  64 or than the peak load needs: no worker without a user). Each worker is an OS thread with a
  current-thread tokio runtime and a `LocalSet`, so the `!Send` runner futures stay on their
  thread. The QuickJS runtime and the template session are thread-local already, so every
  worker has its own script engine instance. `Runner`, `RunOptions`, `Collection` and the
  profile are `Send + Sync` (asserted at compile time), so the plan is shared read-only.
- **Closed models.** Virtual user ids are global (`0..vus`); worker `w` owns ids `w, w+W, ...`.
  An id keeps its seed, its data row and its chained variables whatever `W` is, and a ramp
  (`stages`) needs no per-shard arithmetic: every worker evaluates the same global level and
  starts the ids it owns below it. The iterations executor draws tickets from one shared atomic
  counter, so the total is exact.
- **Open model.** Every worker takes `1/W` of the (ramping) rate as fractional credit, so the
  shares add up exactly; the `max_vus` in-flight cap is one shared atomic (exact, no overshoot).
- **HTTP client.** One client per worker (`HttpClient::fork`: same settings, cookie jar and
  token cache, own connection pools). A shared pool was measured too (`RIGEL_LOAD_SHARED_CLIENT=1`
  is kept as a benchmarking switch); see `docs/load-testing.md` for the numbers. Per-worker
  pools mean no pool lock or cross-runtime wake-up on the hot path and a connection stays on
  the thread that drives it.
- **Metrics.** Each worker owns a `Recorder` (histograms, counters and per-second buckets) that
  only its thread touches, so its lock is never contended. About four times a second the worker
  sends a `Delta` (it takes the data, leaving the recorder empty) over a channel; the
  coordinator folds deltas into a `Merger` (histograms merge by adding buckets, so percentiles
  of the merged data equal those of one histogram fed the same samples). A second becomes a
  chart point only after every worker has passed it. Thresholds, abort-on-fail, progress and
  the report all use the merged data.
- **Stop.** One shared stop flag and one shared runner-cancel flag; the coordinator sets them
  on the caller's stop, on a failed abort rule and when its future is dropped; each worker also
  polls the caller's flag. Grace and the last-resort task drop run per worker.
- The public API (`LoadSpec`, `run`, `LiveStats`, the report schema) is unchanged. `workers`
  is an optional profile field (old profiles load as `0`, auto).
