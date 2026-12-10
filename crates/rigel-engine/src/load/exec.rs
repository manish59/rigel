//! Executors: closed (virtual users, iterations) and open (arrival rate).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use rigel_model::load::{Executor, LoadProfile, parse_duration, parse_think};
use rigel_model::{Collection, Folder, Item, RequestItem};
use rigel_script::VarMap;
use tokio::task::JoinSet;

use super::metrics::{Delta, LiveStats, Merger, Recorder};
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

fn scopes_of(spec_opts: &RunOptions) -> rigel_script::VariableScopes {
    crate::single::initial_scopes(
        spec_opts.environment.as_ref(),
        &spec_opts.environment_overrides,
        &spec_opts.run_values,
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
    let scopes = scopes_of(options);
    let mut hosts = target_hosts(collection, profile, &scopes);
    if !profile.setup.is_empty() {
        let setup = setup_profile(profile);
        let n = collection
            .flatten()
            .iter()
            .filter(|(anc, it)| super::matches_target(&setup.target.path, anc, it))
            .count();
        if n == 0 {
            return Err(format!(
                "no request or folder matches the setup step {:?}",
                profile.setup
            ));
        }
        for h in target_hosts(collection, &setup, &scopes) {
            if !hosts.contains(&h) {
                hosts.push(h);
            }
        }
    }
    Ok(Preflight {
        needs_confirmation: needs_confirmation(profile, &hosts),
        hosts,
        peak: profile.peak(),
        requests,
    })
}

/// `profile` aimed at its setup step (for host checks).
fn setup_profile(profile: &LoadProfile) -> LoadProfile {
    let mut p = profile.clone();
    p.target.path = profile.setup.clone();
    p
}

/// Variables the target (and its folders and the collection) use that would
/// be empty in a load run: not in the environment, the overrides, the run
/// values or the data rows, and not set by a script or extract rule of the
/// target or of the setup step. For example `{{token}}` that only a login
/// elsewhere sets. Sorted.
pub fn unresolved_variables(
    collection: &Collection,
    options: &RunOptions,
    profile: &LoadProfile,
    data: &[VarMap],
) -> Vec<String> {
    let keep = |anc: &[&Folder], it: &RequestItem| {
        super::matches_target(&profile.target.path, anc, it)
            || (!profile.setup.is_empty() && super::matches_target(&profile.setup, anc, it))
    };
    let Some(root) = prune(&collection.root, &mut Vec::new(), &keep) else {
        return Vec::new();
    };
    let sub = Collection {
        meta: collection.meta.clone(),
        root,
        environments: Vec::new(),
    };
    let scopes = scopes_of(options);
    let given = |k: &str| {
        scopes.resolve(k).is_some_and(|v| !v.is_empty())
            || data
                .iter()
                .any(|row| row.get(k).is_some_and(|v| !v.is_empty()))
    };
    rigel_model::env::used_variables(&sub)
        .into_iter()
        .filter(|k| !given(k))
        .collect()
}

/// `f` with only the requests `keep` accepts (and the folders holding them).
fn prune<'a>(
    f: &'a Folder,
    chain: &mut Vec<&'a Folder>,
    keep: &dyn Fn(&[&Folder], &RequestItem) -> bool,
) -> Option<Folder> {
    chain.push(f);
    let mut items = Vec::new();
    for it in &f.items {
        match it {
            Item::Folder(sub) => {
                if let Some(p) = prune(sub, chain, keep) {
                    items.push(Item::Folder(p));
                }
            }
            Item::Request(r) => {
                if keep(chain, r) {
                    items.push(Item::Request(r.clone()));
                }
            }
        }
    }
    chain.pop();
    (!items.is_empty()).then(|| Folder {
        name: f.name.clone(),
        seq: f.seq,
        path: f.path.clone(),
        auth: f.auth.clone(),
        scripts: f.scripts.clone(),
        items,
    })
}

/// One worker's context: the shared plan plus its own runner and recorder.
struct Ctx {
    sh: Arc<Shared>,
    runner: Runner,
    rec: Arc<Recorder>,
    active: AtomicU32,
    /// Run values each virtual user's setup step left, by user id.
    setup_vals: Mutex<HashMap<u64, Arc<VarMap>>>,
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
    /// The run values of user `vu` after the profile's setup step, which runs
    /// once per user (`None` without a setup step).
    async fn setup(&self, vu: u64, row: usize) -> Option<Arc<VarMap>> {
        let sh = &self.sh;
        let only = sh.setup.as_ref()?;
        if let Some(v) = self
            .setup_vals
            .lock()
            .ok()
            .and_then(|m| m.get(&vu).cloned())
        {
            return Some(v);
        }
        let mut o = sh.template.clone();
        o.only = Some(only.clone());
        o.delay = None;
        if !sh.data.is_empty() {
            o.data = vec![sh.data[row % sh.data.len()].clone()];
        }
        o.seed = Some(sh.seed.wrapping_add(vu.wrapping_mul(1_000_003)) & MAX_SEED);
        let rec = self.rec.clone();
        let failed = Arc::new(AtomicBool::new(false));
        let f2 = failed.clone();
        let summary = crate::netlog::scope(
            sh.netlog.clone(),
            self.runner.run(&sh.collection, &o, move |r| {
                if !r.skipped && r.failed() {
                    f2.store(true, Ordering::Relaxed);
                }
                rec.record_setup(r)
            }),
        )
        .await;
        self.rec.setup_done(failed.load(Ordering::Relaxed));
        let vals = Arc::new(summary.variables.local);
        if let Ok(mut m) = self.setup_vals.lock() {
            m.insert(vu, vals.clone());
        }
        Some(vals)
    }

    /// One journey: a runner iteration over the target with this user's data
    /// and the run values its setup step left (`vals`).
    async fn journey(&self, vu: u64, n: u64, row: usize, rng: &mut Rng, vals: Option<&VarMap>) {
        let sh = &self.sh;
        let mut o = sh.template.clone();
        if let Some(v) = vals {
            o.run_values = v.clone();
        }
        if !sh.data.is_empty() {
            o.data = vec![sh.data[row % sh.data.len()].clone()];
        }
        o.seed = Some(
            sh.seed
                .wrapping_add(vu.wrapping_mul(1_000_003))
                .wrapping_add(n)
                & MAX_SEED,
        );
        // A cheap per-journey run id (no entropy syscall), reproducible with the seed.
        o.run_id = Some(format!(
            "{:08x}",
            (sh.seed
                ^ vu.wrapping_mul(0x9E37_79B9_7F4A_7C15)
                ^ n.wrapping_mul(0xBF58_476D_1CE4_E5B9))
            .wrapping_mul(0x94D0_49BB_1331_11EB)
                >> 32
        ));
        o.delay = sh.think.map(|(lo, hi)| rng.between(lo, hi));
        let rec = self.rec.clone();
        crate::netlog::scope(
            sh.netlog.clone(),
            self.runner.run(&sh.collection, &o, move |r| rec.record(r)),
        )
        .await;
        self.rec.iteration_done();
    }

    async fn think_after(&self, rng: &mut Rng) {
        if let Some((lo, hi)) = self.sh.think {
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

/// State shared by every worker. Everything mutable is an atomic touched once
/// per journey (or once per loop tick), never per request.
struct Shared {
    collection: Arc<Collection>,
    runner: Runner,
    template: RunOptions,
    profile: LoadProfile,
    /// The setup step's path or name, run once per virtual user.
    setup: Option<String>,
    data: Vec<VarMap>,
    think: Option<(Duration, Duration)>,
    seed: u64,
    planned: Option<Duration>,
    grace: Duration,
    start: Instant,
    workers: usize,
    /// One HTTP client (and pool) per worker; `false` shares the caller's.
    client_per_worker: bool,
    /// No new journeys; set by the end of the plan, a stop or a failed abort rule.
    stop_new: AtomicBool,
    /// Tell the runner to stop after its current request.
    cancel_run: Arc<AtomicBool>,
    /// The caller's stop button.
    user_cancel: Arc<AtomicBool>,
    /// Journeys handed out so far (iterations executor), across all workers.
    tickets: AtomicU64,
    /// Journeys in flight (arrival-rate executor), across all workers.
    in_flight: AtomicU32,
    /// A worker that could not start.
    fatal: Mutex<Option<String>>,
    /// Network-log scope of every journey: sampled (failures + the first few).
    netlog: crate::netlog::NetScope,
}

impl Shared {
    fn stopping(&self) -> bool {
        self.stop_new.load(Ordering::Relaxed)
    }

    fn stop_all(&self) {
        self.stop_new.store(true, Ordering::Relaxed);
        self.cancel_run.store(true, Ordering::Relaxed);
    }
}

/// Stops the workers if the run future is dropped before it finishes.
struct StopOnDrop(Arc<Shared>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.stop_all();
    }
}

/// A worker's hand-over to the coordinator.
struct Msg {
    worker: usize,
    delta: Delta,
    done: bool,
}

/// Run the load test to completion (or until cancelled or aborted).
///
/// The virtual users are sharded over worker threads (one per core by
/// default, see [`LoadProfile::effective_workers`]). Each worker owns a
/// current-thread runtime, so the runner's `!Send` futures never leave their
/// thread, and its own metrics recorder. This coordinator merges the workers'
/// recorders about four times a second, calls `progress` with a snapshot that
/// includes threshold verdicts, applies the abort rules and builds the final
/// report. An `Err` means the test was refused or invalid and nothing was sent.
pub async fn run(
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
    // Full examples (response, script output) of the first failures of each error.
    if options.failure_sampling.is_none() {
        options.failure_sampling = Some(Arc::new(super::sample::FailureSampling::default()));
    }
    let cancel_run = Arc::new(AtomicBool::new(false));
    options.cancel = Some(cancel_run.clone());
    // One fixtures view for every journey: no directory probe per journey.
    options.fixtures = Some(Arc::new(crate::fixtures::Fixtures::new(
        &options.base_dir,
        options.fixture_data.clone(),
    )));

    let seed = profile
        .seed
        .unwrap_or_else(|| u64::from(uuid::Uuid::new_v4().as_u128() as u32))
        .min(MAX_SEED);
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let workers = profile.effective_workers(cores);
    let started_epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let start = Instant::now();
    let shared = Arc::new(Shared {
        collection: collection.clone(),
        runner,
        template: options,
        setup: (!profile.setup.is_empty()).then(|| profile.setup.clone()),
        profile: profile.clone(),
        data,
        think,
        seed,
        planned,
        grace,
        start,
        workers,
        client_per_worker: std::env::var_os("RIGEL_LOAD_SHARED_CLIENT").is_none(),
        stop_new: AtomicBool::new(false),
        cancel_run,
        user_cancel: cancel.clone(),
        tickets: AtomicU64::new(0),
        in_flight: AtomicU32::new(0),
        fatal: Mutex::new(None),
        netlog: crate::netlog::NetScope {
            source: crate::netlog::Source::Load,
            sampler: Some(Arc::new(crate::netlog::Sampler::new(
                crate::netlog::LOAD_SAMPLE_FIRST,
            ))),
            ..crate::netlog::current().unwrap_or_default()
        },
    });
    let _guard = StopOnDrop(shared.clone());

    let (tx, rx) = mpsc::channel::<Msg>();
    let mut handles = Vec::with_capacity(workers);
    for idx in 0..workers {
        let (sh, tx) = (shared.clone(), tx.clone());
        let spawned = std::thread::Builder::new()
            .name(format!("rigel-load-{idx}"))
            .spawn(move || worker_main(sh, idx, tx));
        match spawned {
            Ok(h) => handles.push(h),
            Err(e) => {
                shared.stop_all();
                return Err(format!("could not start load worker {idx}: {e}"));
            }
        }
    }
    drop(tx);

    let mut merger = Merger::new(start, workers);
    let mut done = vec![false; workers];
    let mut aborted: Option<String> = None;
    let mut cancelled = false;
    let mut last_progress = Instant::now() - Duration::from_secs(1);
    let mut last_check = Instant::now();
    loop {
        while let Ok(m) = rx.try_recv() {
            merger.absorb(m.worker, m.delta);
            if m.done {
                done[m.worker] = true;
            }
        }
        if cancel.load(Ordering::Relaxed) && !cancelled {
            cancelled = true;
            shared.stop_all();
        }
        let all_done = done
            .iter()
            .zip(&handles)
            .all(|(d, h)| *d || h.is_finished());
        if all_done {
            // Messages sent just before a worker exited are already queued.
            while let Ok(m) = rx.try_recv() {
                merger.absorb(m.worker, m.delta);
            }
            break;
        }
        if last_progress.elapsed() >= Duration::from_millis(250) {
            last_progress = Instant::now();
            let mut snap = merger.snapshot();
            snap.thresholds = check_all(&thresholds, &snap);
            progress(&snap);
            if aborted.is_none() && last_check.elapsed() >= Duration::from_secs(1) {
                last_check = Instant::now();
                if snap.requests >= 20
                    && let Some((t, _)) = thresholds
                        .iter()
                        .zip(&snap.thresholds)
                        .find(|(t, r)| t.abort && t.usable_live() && !r.passed)
                {
                    aborted = Some(t.expr.clone());
                    shared.stop_all();
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    for h in handles {
        let _ = h.join();
    }
    if let Some(e) = shared
        .fatal
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        return Err(e);
    }

    let mut stats = merger.finish();
    let duration_ms = start.elapsed().as_millis() as u64;
    stats.elapsed_ms = duration_ms;
    stats.thresholds = check_all(&thresholds, &stats);
    progress(&stats);
    let passed = stats.thresholds.iter().all(|r| r.passed) && aborted.is_none();
    Ok(LoadReport {
        schema: REPORT_SCHEMA,
        name: profile.name.clone(),
        collection: collection.meta.name.clone(),
        environment: shared.template.environment.as_ref().map(|e| e.name.clone()),
        // `<project> / <env>` in every report and panel header (ADR 0030).
        project: (!shared.template.base_dir.as_os_str().is_empty())
            .then(|| crate::scope::project_name(&shared.template.base_dir)),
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

/// Body of a worker thread: a current-thread runtime plus a `LocalSet`, so
/// the runner's `!Send` futures stay on this thread.
fn worker_main(sh: Arc<Shared>, idx: usize, tx: mpsc::Sender<Msg>) {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            *sh.fatal.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(format!("load worker {idx} could not start a runtime: {e}"));
            sh.stop_all();
            let _ = tx.send(Msg {
                worker: idx,
                delta: Recorder::starting_at(sh.start).drain(true),
                done: true,
            });
            return;
        }
    };
    let local = tokio::task::LocalSet::new();
    rt.block_on(local.run_until(worker_loop(sh, idx, tx)));
}

/// One worker's share of the plan. Closed models own the virtual users whose
/// global id is `idx (mod workers)`, so an id keeps its seed, data row and
/// chained variables whatever the worker count. The open model takes
/// `1/workers` of the arrival rate (fractional credit, so the shares add up
/// exactly) while sharing the `max_vus` in-flight cap.
async fn worker_loop(sh: Arc<Shared>, idx: usize, tx: mpsc::Sender<Msg>) {
    let w = sh.workers;
    let profile = &sh.profile;
    let runner = if sh.client_per_worker {
        sh.runner.forked()
    } else {
        sh.runner.clone()
    };
    let rec = Arc::new(Recorder::starting_at(sh.start));
    let ctx = Arc::new(Ctx {
        sh: sh.clone(),
        runner,
        rec: rec.clone(),
        active: AtomicU32::new(0),
        setup_vals: Mutex::new(HashMap::new()),
    });
    let send = |last: bool| {
        let _ = tx.send(Msg {
            worker: idx,
            delta: rec.drain(last),
            done: last,
        });
    };

    let mut tasks: JoinSet<()> = JoinSet::new();
    let desired = Arc::new(AtomicU32::new(0));
    let cap = profile.cap_vus.max(profile.max_vus).max(profile.vus) as usize;
    let alive: Vec<Arc<AtomicBool>> = (0..cap.div_ceil(w))
        .map(|_| Arc::new(AtomicBool::new(false)))
        .collect();
    let mut credit = 0.0f64;
    let mut local_started = 0u64;
    let mut last_tick = Instant::now();
    let mut last_send = Instant::now();
    let total_iterations = u64::from(profile.iterations);
    let iterations_mode = profile.executor == Executor::Iterations;

    loop {
        let elapsed = sh.start.elapsed();
        let t = elapsed.as_secs_f64();
        if sh.user_cancel.load(Ordering::Relaxed) {
            sh.stop_all();
        }
        if sh.planned.is_some_and(|p| elapsed >= p) || sh.stopping() {
            sh.stop_new.store(true, Ordering::Relaxed);
            desired.store(0, Ordering::Relaxed);
            break;
        }

        match profile.executor {
            Executor::Vus | Executor::Iterations => {
                let want = if iterations_mode {
                    profile.vus
                } else {
                    level_at(profile, t).ceil() as u32
                };
                desired.store(want, Ordering::Relaxed);
                for (j, flag) in alive.iter().enumerate() {
                    let id = idx + j * w;
                    if id >= want as usize {
                        break;
                    }
                    if flag.load(Ordering::Relaxed) {
                        continue;
                    }
                    if iterations_mode && sh.tickets.load(Ordering::Relaxed) >= total_iterations {
                        continue;
                    }
                    flag.store(true, Ordering::Relaxed);
                    let (ctx, desired, flag) = (ctx.clone(), desired.clone(), flag.clone());
                    tasks.spawn_local(async move {
                        let id = id as u64;
                        ctx.active.fetch_add(1, Ordering::Relaxed);
                        let mut rng = Rng::new(ctx.sh.seed ^ (id + 1));
                        let mut n = 0u64;
                        let vals = if ctx.sh.stopping() {
                            None
                        } else {
                            ctx.setup(id, id as usize).await
                        };
                        loop {
                            if ctx.sh.stopping() || id >= u64::from(desired.load(Ordering::Relaxed))
                            {
                                break;
                            }
                            let row = if iterations_mode {
                                let k = ctx.sh.tickets.fetch_add(1, Ordering::Relaxed);
                                if k >= total_iterations {
                                    break;
                                }
                                k as usize
                            } else {
                                id as usize
                            };
                            ctx.journey(id, n, row, &mut rng, vals.as_deref()).await;
                            n += 1;
                            ctx.think_after(&mut rng).await;
                        }
                        ctx.active.fetch_sub(1, Ordering::Relaxed);
                        flag.store(false, Ordering::Relaxed);
                    });
                }
                rec.set_vus(ctx.active.load(Ordering::Relaxed));
                if iterations_mode
                    && sh.tickets.load(Ordering::Relaxed) >= total_iterations
                    && ctx.active.load(Ordering::Relaxed) == 0
                {
                    break;
                }
            }
            Executor::ArrivalRate => {
                let dt = last_tick.elapsed().as_secs_f64();
                last_tick = Instant::now();
                credit += level_at(profile, t) / w as f64 * dt;
                while credit >= 1.0 {
                    credit -= 1.0;
                    if sh.in_flight.fetch_add(1, Ordering::Relaxed) >= profile.max_vus {
                        sh.in_flight.fetch_sub(1, Ordering::Relaxed);
                        rec.dropped(1);
                        continue;
                    }
                    // Unique across workers: idx + 1, idx + 1 + w, ...
                    let n = local_started * w as u64 + idx as u64 + 1;
                    local_started += 1;
                    let ctx = ctx.clone();
                    tasks.spawn_local(async move {
                        let mut rng = Rng::new(ctx.sh.seed ^ n);
                        // No lasting users in the open model: the setup runs once per
                        // worker and its journeys share the values.
                        let vals = ctx.setup(u64::MAX - idx as u64, idx).await;
                        ctx.journey(n, 0, n as usize, &mut rng, vals.as_deref())
                            .await;
                        ctx.sh.in_flight.fetch_sub(1, Ordering::Relaxed);
                    });
                }
                if idx == 0 {
                    rec.set_vus(sh.in_flight.load(Ordering::Relaxed));
                }
            }
        }

        // Reap finished tasks so the set stays small.
        while tasks.try_join_next().is_some() {}
        if last_send.elapsed() >= Duration::from_millis(250) {
            last_send = Instant::now();
            send(false);
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // Graceful stop: in-flight journeys finish (or time out) within the grace
    // period; after that the runner is told to stop after its current
    // request, and as a last resort the tasks are dropped.
    let drain = Instant::now();
    let mut told = sh.cancel_run.load(Ordering::Relaxed);
    loop {
        while tasks.try_join_next().is_some() {}
        if tasks.is_empty() {
            break;
        }
        if !told && drain.elapsed() >= sh.grace {
            sh.cancel_run.store(true, Ordering::Relaxed);
            told = true;
        }
        if drain.elapsed() >= sh.grace + Duration::from_secs(5) {
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
            break;
        }
        if !told && sh.user_cancel.load(Ordering::Relaxed) {
            sh.stop_all();
            told = true;
        }
        told |= sh.cancel_run.load(Ordering::Relaxed);
        if last_send.elapsed() >= Duration::from_millis(250) {
            last_send = Instant::now();
            send(false);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    rec.set_vus(0);
    send(true);
}

#[allow(dead_code)]
fn _assert_send_sync() {
    // The sharded model relies on these crossing threads.
    fn s<T: Send + Sync>() {}
    s::<Runner>();
    s::<RunOptions>();
    s::<Collection>();
    s::<LoadProfile>();
    s::<Vec<VarMap>>();
}
