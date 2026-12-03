//! Executors: closed (virtual users, iterations) and open (arrival rate).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rigel_model::load::{Executor, LoadProfile, parse_duration, parse_think};
use rigel_model::Collection;
use rigel_script::VarMap;
use tokio::task::JoinSet;

use super::metrics::{LiveStats, Recorder};
use super::report::{LoadReport, REPORT_SCHEMA};
use super::safety::{HostGate, needs_confirmation, target_hosts};
use super::threshold::{Threshold, check_all, parse_all};
use crate::runner::{MAX_SEED, RunOptions, Runner};

/// Everything a load run needs.
pub struct LoadSpec {
    /// The collection to drive (shared, read-only).
    pub collection: Arc<Collection>,
    /// The runner (its HTTP client and connection pool are shared by all VUs).
    pub runner: Runner,
    /// Run options template: environment, variables, scripts limits, trust,
    /// policy guard and so on. Pacing fields are overwritten per journey.
    pub options: RunOptions,
    /// The profile to run.
    pub profile: LoadProfile,
    /// Data rows (one per user); empty means none.
    pub data: Vec<VarMap>,
    /// The user confirmed non-local hosts (`--yes`, the desktop dialog).
    pub confirmed: bool,
    /// Set to stop gracefully.
    pub cancel: Arc<AtomicBool>,
}

/// What a run would do, for the confirmation dialog and `--dry-run` style checks.
#[derive(Debug, Clone, PartialEq)]
pub struct Preflight {
    /// Hosts the target's requests resolve to.
    pub hosts: Vec<String>,
    /// The subset that needs explicit confirmation.
    pub needs_confirmation: Vec<String>,
    /// Peak level: VUs, or iterations per second for the open model.
    pub peak: f64,
    /// Requests the target contains.
    pub requests: usize,
}

fn scopes_of(spec_opts: &RunOptions, collection: &Collection) -> rigel_script::VariableScopes {
    crate::single::initial_scopes(
        collection,
        spec_opts.environment.as_ref(),
        &spec_opts.globals,
        &spec_opts.environment_overrides,
        &spec_opts.collection_overrides,
    )
}

/// Validate the profile and list the hosts it would hit.
pub fn preflight(
    collection: &Collection,
    options: &RunOptions,
    profile: &LoadProfile,
) -> Result<Preflight, String> {
    profile.validate()?;
    parse_all(&profile.thresholds)?;
    let requests = collection
        .flatten()
        .iter()
        .filter(|(anc, it)| super::matches_target(&profile.target.path, anc, it))
        .count();
    if requests == 0 {
        return Err(if profile.target.path.is_empty() {
            "the collection has no requests".into()
        } else {
            format!("no request or folder matches {:?}", profile.target.path)
        });
    }
    let scopes = scopes_of(options, collection);
    let hosts = target_hosts(collection, profile, &scopes);
    Ok(Preflight {
        needs_confirmation: needs_confirmation(profile, &hosts),
        hosts,
        peak: profile.peak(),
        requests,
    })
}

struct Ctx {
    collection: Arc<Collection>,
    runner: Runner,
    template: RunOptions,
    rec: Arc<Recorder>,
    data: Vec<VarMap>,
    think: Option<(Duration, Duration)>,
    seed: u64,
    stop_new: AtomicBool,
    cancel_run: Arc<AtomicBool>,
    active: AtomicU32,
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn between(&mut self, lo: Duration, hi: Duration) -> Duration {
        if hi <= lo {
            return lo;
        }
        let span = (hi - lo).as_micros() as u64;
        lo + Duration::from_micros(self.next() % (span + 1))
    }
}

impl Ctx {
    fn stopping(&self) -> bool {
        self.stop_new.load(Ordering::Relaxed)
    }

    /// One journey: a runner iteration over the target with this user's data.
    async fn journey(&self, vu: u64, n: u64, row: usize, rng: &mut Rng) {
        let mut o = self.template.clone();
        if !self.data.is_empty() {
            o.data = vec![self.data[row % self.data.len()].clone()];
        }
        o.seed = Some(
            self.seed
                .wrapping_add(vu.wrapping_mul(1_000_003))
                .wrapping_add(n)
                & MAX_SEED,
        );
        o.delay = self.think.map(|(lo, hi)| rng.between(lo, hi));
        let rec = self.rec.clone();
        self.runner
            .run(&self.collection, &o, move |r| rec.record(r))
            .await;
        self.rec.iteration_done();
    }

    async fn think_after(&self, rng: &mut Rng) {
        if let Some((lo, hi)) = self.think {
            let d = rng.between(lo, hi);
            if !d.is_zero() {
                tokio::time::sleep(d).await;
            }
        }
    }
}

/// Level of the plan at `t` seconds: constant, or interpolated across stages.
fn level_at(p: &LoadProfile, t: f64) -> f64 {
    if p.stages.is_empty() {
        return match p.executor {
            Executor::ArrivalRate => p.rate,
            _ => f64::from(p.vus),
        };
    }
    let mut start = 0.0;
    let mut prev = 0.0;
    for s in &p.stages {
        let d = parse_duration(&s.duration).map_or(0.0, |d| d.as_secs_f64());
        if t < start + d {
            let f = ((t - start) / d.max(1e-9)).clamp(0.0, 1.0);
            return prev + (s.target - prev) * f;
        }
        start += d;
        prev = s.target;
    }
    prev
}

/// Run the load test to completion (or until cancelled or aborted).
///
/// `progress` is called about four times a second with a snapshot that
/// includes threshold verdicts. Returns the final report; an `Err` means the
/// test was refused or invalid and nothing was sent.
pub async fn run(spec: LoadSpec, progress: impl FnMut(&LiveStats)) -> Result<LoadReport, String> {
    // The runner's futures are not `Send`, so virtual users run as local tasks
    // of this one future; the network I/O itself is spawned by the HTTP client
    // onto the runtime's worker threads.
    tokio::task::LocalSet::new()
        .run_until(run_local(spec, progress))
        .await
}

async fn run_local(
    spec: LoadSpec,
    mut progress: impl FnMut(&LiveStats),
) -> Result<LoadReport, String> {
    let LoadSpec {
        collection,
        runner,
        mut options,
        profile,
        data,
        confirmed,
        cancel,
    } = spec;
    let pre = preflight(&collection, &options, &profile)?;
    if !confirmed && !pre.needs_confirmation.is_empty() {
        return Err(format!(
            "refusing to load test non-local host(s): {} (confirm with --yes, or list them in allow_hosts)",
            pre.needs_confirmation.join(", ")
        ));
    }
    let thresholds: Vec<Threshold> = parse_all(&profile.thresholds)?;
    let think = parse_think(&profile.think)?;
    let grace = parse_duration(&profile.grace)?;
    let planned = profile.planned_duration()?;

    // Runtime host gate in front of the workspace policy guard.
    let inner = options.guard.take();
    options.guard = Some(Arc::new(HostGate::new(&profile, confirmed, inner)));
    options.iterations = 1;
    options.data = vec![];
    options.only = (!profile.target.path.is_empty()).then(|| profile.target.path.clone());
    options.bail = false;
    options.interactive = false;
    options.parallel = 0;
    let cancel_run = Arc::new(AtomicBool::new(false));
    options.cancel = Some(cancel_run.clone());

    let seed = profile
        .seed
        .unwrap_or_else(|| u64::from(uuid::Uuid::new_v4().as_u128() as u32))
        .min(MAX_SEED);
    let rec = Arc::new(Recorder::new());
    let ctx = Arc::new(Ctx {
        collection: collection.clone(),
        runner,
        template: options,
        rec: rec.clone(),
        data,
        think,
        seed,
        stop_new: AtomicBool::new(false),
        cancel_run: cancel_run.clone(),
        active: AtomicU32::new(0),
    });

    let started_epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let start = Instant::now();
    let mut tasks: JoinSet<()> = JoinSet::new();
    let mut aborted: Option<String> = None;
    let mut cancelled = false;

    let desired = Arc::new(AtomicU32::new(0));
    let alive: Vec<Arc<AtomicBool>> = (0..profile.cap_vus.max(profile.max_vus).max(profile.vus))
        .map(|_| Arc::new(AtomicBool::new(false)))
        .collect();
    let tickets = Arc::new(AtomicU64::new(0));
    let in_flight = Arc::new(AtomicU32::new(0));
    let mut credit = 0.0f64;
    let mut journeys_started = 0u64;
    let mut last_tick = Instant::now();
    let mut last_progress = Instant::now() - Duration::from_secs(1);
    let mut last_check = Instant::now();
    let total_iterations = u64::from(profile.iterations);

    loop {
        let elapsed = start.elapsed();
        let t = elapsed.as_secs_f64();

        if cancel.load(Ordering::Relaxed) && !cancelled {
            cancelled = true;
            ctx.stop_new.store(true, Ordering::Relaxed);
            ctx.cancel_run.store(true, Ordering::Relaxed);
        }
        let over = planned.is_some_and(|p| elapsed >= p);
        if over || ctx.stopping() {
            ctx.stop_new.store(true, Ordering::Relaxed);
            desired.store(0, Ordering::Relaxed);
            break;
        }

        match profile.executor {
            Executor::Vus | Executor::Iterations => {
                let want = if profile.executor == Executor::Iterations {
                    profile.vus
                } else {
                    level_at(&profile, t).ceil() as u32
                };
                desired.store(want, Ordering::Relaxed);
                let mut running = 0u32;
                for (i, flag) in alive.iter().enumerate().take(want as usize) {
                    if flag.load(Ordering::Relaxed) {
                        running += 1;
                        continue;
                    }
                    let exhausted = profile.executor == Executor::Iterations
                        && tickets.load(Ordering::Relaxed) >= total_iterations;
                    if exhausted {
                        continue;
                    }
                    flag.store(true, Ordering::Relaxed);
                    running += 1;
                    let (ctx, desired, flag, tickets) =
                        (ctx.clone(), desired.clone(), flag.clone(), tickets.clone());
                    let iterations_mode = profile.executor == Executor::Iterations;
                    tasks.spawn_local(async move {
                        let id = i as u64;
                        ctx.active.fetch_add(1, Ordering::Relaxed);
                        let mut rng = Rng::new(ctx.seed ^ (id + 1));
                        let mut n = 0u64;
                        loop {
                            if ctx.stopping() || id >= u64::from(desired.load(Ordering::Relaxed)) {
                                break;
                            }
                            let row = if iterations_mode {
                                let k = tickets.fetch_add(1, Ordering::Relaxed);
                                if k >= total_iterations {
                                    break;
                                }
                                k as usize
                            } else {
                                i
                            };
                            ctx.journey(id, n, row, &mut rng).await;
                            n += 1;
                            ctx.think_after(&mut rng).await;
                        }
                        ctx.active.fetch_sub(1, Ordering::Relaxed);
                        flag.store(false, Ordering::Relaxed);
                    });
                }
                rec.set_vus(ctx.active.load(Ordering::Relaxed).min(want.max(running)));
                if profile.executor == Executor::Iterations
                    && tickets.load(Ordering::Relaxed) >= total_iterations
                    && ctx.active.load(Ordering::Relaxed) == 0
                {
                    break;
                }
            }
            Executor::ArrivalRate => {
                let dt = last_tick.elapsed().as_secs_f64();
                last_tick = Instant::now();
                credit += level_at(&profile, t) * dt;
                while credit >= 1.0 {
                    credit -= 1.0;
                    if in_flight.load(Ordering::Relaxed) >= profile.max_vus {
                        rec.dropped(1);
                        continue;
                    }
                    in_flight.fetch_add(1, Ordering::Relaxed);
                    journeys_started += 1;
                    let n = journeys_started;
                    let (ctx, in_flight) = (ctx.clone(), in_flight.clone());
                    tasks.spawn_local(async move {
                        let mut rng = Rng::new(ctx.seed ^ n);
                        ctx.journey(n, 0, n as usize, &mut rng).await;
                        in_flight.fetch_sub(1, Ordering::Relaxed);
                    });
                }
                rec.set_vus(in_flight.load(Ordering::Relaxed));
            }
        }

        // Reap finished tasks so the set stays small.
        while tasks.try_join_next().is_some() {}

        if last_progress.elapsed() >= Duration::from_millis(250) {
            last_progress = Instant::now();
            let mut snap = rec.snapshot();
            snap.thresholds = check_all(&thresholds, &snap);
            progress(&snap);
            if last_check.elapsed() >= Duration::from_secs(1) {
                last_check = Instant::now();
                if snap.requests >= 20
                    && let Some((t, r)) = thresholds
                        .iter()
                        .zip(&snap.thresholds)
                        .find(|(t, r)| t.abort && t.usable_live() && !r.passed)
                {
                    aborted = Some(t.expr.clone());
                    let _ = r;
                    ctx.stop_new.store(true, Ordering::Relaxed);
                    ctx.cancel_run.store(true, Ordering::Relaxed);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // Graceful stop: in-flight journeys finish (or time out) within the grace
    // period; after that the runner is told to stop after its current
    // request, and as a last resort the tasks are dropped.
    let drain = Instant::now();
    let mut told = ctx.cancel_run.load(Ordering::Relaxed);
    loop {
        while tasks.try_join_next().is_some() {}
        if tasks.is_empty() {
            break;
        }
        if !told && drain.elapsed() >= grace {
            ctx.cancel_run.store(true, Ordering::Relaxed);
            told = true;
        }
        if drain.elapsed() >= grace + Duration::from_secs(5) {
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
            break;
        }
        if cancel.load(Ordering::Relaxed) && !told {
            cancelled = true;
            ctx.cancel_run.store(true, Ordering::Relaxed);
            told = true;
        }
        if last_progress.elapsed() >= Duration::from_millis(250) {
            last_progress = Instant::now();
            let mut snap = rec.snapshot();
            snap.thresholds = check_all(&thresholds, &snap);
            progress(&snap);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    rec.set_vus(0);

    let mut stats = rec.finish();
    let duration_ms = start.elapsed().as_millis() as u64;
    stats.elapsed_ms = duration_ms;
    stats.thresholds = check_all(&thresholds, &stats);
    progress(&stats);
    let passed = stats.thresholds.iter().all(|r| r.passed) && aborted.is_none();
    Ok(LoadReport {
        schema: REPORT_SCHEMA,
        name: profile.name.clone(),
        collection: collection.meta.name.clone(),
        environment: ctx.template.environment.as_ref().map(|e| e.name.clone()),
        started_at: started_epoch,
        duration_ms,
        seed,
        cancelled,
        aborted_by: aborted,
        passed,
        hosts: pre.hosts,
        profile,
        stats,
    })
}
