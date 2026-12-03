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

- The orchestration future is not `Send` (the runner's futures are not), so virtual users run
  as local tasks on one thread while the HTTP I/O runs on the runtime's workers. This is plenty
  for thousands of requests per second against realistic APIs, but a single core caps raw
  throughput for trivial requests; sharding across threads is future work.
- Latency is the whole request time seen by the client (DNS and connect on a cold connection,
  then the reused pool), not a synthetic number.
- Bytes sent are not tracked yet (only bytes received).
- Protocol items other than HTTP can be in the journey and are timed, but the safety host
  check covers HTTP requests only.
