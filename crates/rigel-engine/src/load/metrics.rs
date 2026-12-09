//! Load-test metrics: one [`Recorder`] per worker thread, merged by a [`Merger`].
//!
//! Only sizes and timings are stored (never bodies). Latency goes into
//! fixed-size histograms, overall, per request and per one-second bucket, so
//! memory does not grow with the request count. The one-second buckets feed the
//! charts; the current second's histogram is folded into a point when the
//! clock moves on.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use super::hist::Histogram;
use super::threshold::ThresholdResult;
use crate::runner::RequestResult;
use rigel_script::TestStatus;

/// Latency figures in milliseconds.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LatencySummary {
    /// Samples behind the figures.
    pub count: u64,
    /// Fastest sample.
    pub min_ms: f64,
    /// Mean.
    pub mean_ms: f64,
    /// Median.
    pub p50_ms: f64,
    /// 90th percentile.
    pub p90_ms: f64,
    /// 95th percentile.
    pub p95_ms: f64,
    /// 99th percentile.
    pub p99_ms: f64,
    /// Slowest sample.
    pub max_ms: f64,
}

fn ms(us: u64) -> f64 {
    us as f64 / 1000.0
}

impl LatencySummary {
    fn of(h: &Histogram) -> Self {
        Self {
            count: h.count(),
            min_ms: ms(h.min()),
            mean_ms: h.mean() / 1000.0,
            p50_ms: ms(h.percentile(50.0)),
            p90_ms: ms(h.percentile(90.0)),
            p95_ms: ms(h.percentile(95.0)),
            p99_ms: ms(h.percentile(99.0)),
            max_ms: ms(h.max()),
        }
    }
}

/// Failed requests by kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ErrorCounts {
    /// Response status 400 or above.
    pub http: u64,
    /// The request timed out.
    pub timeout: u64,
    /// DNS, connect or connection reset failures.
    pub connect: u64,
    /// A test script assertion failed.
    pub assertion: u64,
    /// Any other error (invalid request, script error, policy refusal).
    pub other: u64,
}

impl ErrorCounts {
    /// Sum of every kind.
    pub fn total(&self) -> u64 {
        self.http + self.timeout + self.connect + self.assertion + self.other
    }

    fn add(&mut self, kind: ErrKind) {
        match kind {
            ErrKind::Http => self.http += 1,
            ErrKind::Timeout => self.timeout += 1,
            ErrKind::Connect => self.connect += 1,
            ErrKind::Assertion => self.assertion += 1,
            ErrKind::Other => self.other += 1,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum ErrKind {
    Http,
    Timeout,
    Connect,
    Assertion,
    Other,
}

fn classify(r: &RequestResult) -> Option<ErrKind> {
    if let Some(e) = &r.error {
        let e = e.to_ascii_lowercase();
        return Some(if e.contains("timed out") || e.contains("timeout") {
            ErrKind::Timeout
        } else if [
            "connect",
            "dns",
            "refused",
            "resolve",
            "reset",
            "broken pipe",
        ]
        .iter()
        .any(|k| e.contains(k))
        {
            ErrKind::Connect
        } else {
            ErrKind::Other
        });
    }
    if r.status.is_some_and(|s| s >= 400) {
        return Some(ErrKind::Http);
    }
    if r.tests.iter().any(|t| t.status == TestStatus::Failed) {
        return Some(ErrKind::Assertion);
    }
    None
}

/// Most distinct error kinds a recorder or the merger keeps; more are counted
/// under [`OTHER_ERRORS`].
const MAX_ERROR_KINDS: usize = 32;

/// Key of the errors past [`MAX_ERROR_KINDS`].
pub const OTHER_ERRORS: &str = "Other errors";

/// How many of the most frequent errors a snapshot lists.
pub const TOP_ERRORS: usize = 5;

/// One request and its response, as an example of an error.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ErrorExample {
    /// Request name.
    pub name: String,
    /// Request path in the collection.
    pub path: String,
    /// HTTP method (or protocol kind).
    pub method: String,
    /// The URL that was sent, without its query string (it may hold keys).
    pub url: String,
    /// Response status, when there was a response.
    pub status: Option<u16>,
    /// Response status text.
    pub status_text: String,
    /// Response size in bytes.
    pub size: u64,
    /// The transport or script error, if any.
    pub error: Option<String>,
    /// Failed tests: `name: message`.
    pub failed_tests: Vec<String>,
}

/// One kind of error with its count and one example.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TopError {
    /// What failed: `401 Unauthorized`, an error message or `Test failed: name`;
    /// `Setup: ` in front for the setup step.
    pub key: String,
    /// How often it happened.
    pub count: u64,
    /// The first request it happened to.
    pub example: ErrorExample,
}

/// What failed in `r`, as a short grouping key (`None` when it passed).
fn error_key(r: &RequestResult) -> Option<String> {
    if let Some(e) = &r.error {
        let line = e.lines().next().unwrap_or_default();
        return Some(match line.char_indices().nth(160) {
            Some((i, _)) => format!("{}…", &line[..i]),
            None => line.to_owned(),
        });
    }
    if let Some(s) = r.status.filter(|s| *s >= 400) {
        return Some(format!("{s} {}", r.status_text).trim_end().to_owned());
    }
    r.tests
        .iter()
        .find(|t| t.status == TestStatus::Failed)
        .map(|t| format!("Test failed: {}", t.name))
}

fn example_of(r: &RequestResult) -> ErrorExample {
    let url = r.url.split(['?', '#']).next().unwrap_or_default();
    ErrorExample {
        name: r.name.clone(),
        path: r.path.clone(),
        method: r.method.clone(),
        url: url.to_owned(),
        status: r.status,
        status_text: r.status_text.clone(),
        size: r.size,
        error: r.error.clone(),
        failed_tests: r
            .tests
            .iter()
            .filter(|t| t.status == TestStatus::Failed)
            .map(|t| match &t.error {
                Some(m) => format!("{}: {m}", t.name),
                None => t.name.clone(),
            })
            .collect(),
    }
}

/// Error kinds with counts, bounded to [`MAX_ERROR_KINDS`] entries.
#[derive(Debug, Clone, Default)]
pub(crate) struct ErrorTally(IndexMap<String, (u64, ErrorExample)>);

impl ErrorTally {
    fn add(&mut self, key: String, n: u64, example: impl FnOnce() -> ErrorExample) {
        if let Some(e) = self.0.get_mut(&key) {
            e.0 += n;
            return;
        }
        let key = if self.0.len() >= MAX_ERROR_KINDS {
            if let Some(e) = self.0.get_mut(OTHER_ERRORS) {
                e.0 += n;
                return;
            }
            OTHER_ERRORS.to_owned()
        } else {
            key
        };
        self.0.insert(key, (n, example()));
    }

    fn record(&mut self, r: &RequestResult, prefix: &str) {
        if let Some(k) = error_key(r) {
            let key = if prefix.is_empty() {
                k
            } else {
                format!("{prefix}{k}")
            };
            self.add(key, 1, || example_of(r));
        }
    }

    fn merge(&mut self, o: ErrorTally) {
        for (k, (n, ex)) in o.0 {
            self.add(k, n, || ex);
        }
    }

    /// The `n` most frequent, most frequent first.
    fn top(&self, n: usize) -> Vec<TopError> {
        let mut v: Vec<TopError> = self
            .0
            .iter()
            .map(|(k, (c, ex))| TopError {
                key: k.clone(),
                count: *c,
                example: ex.clone(),
            })
            .collect();
        v.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.key.cmp(&b.key)));
        v.truncate(n);
        v
    }
}

/// One request of the journey, summed over the run.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RequestStats {
    /// Request name.
    pub name: String,
    /// Request path in the collection.
    pub path: String,
    /// HTTP method (or protocol kind).
    pub method: String,
    /// Requests sent.
    pub requests: u64,
    /// Requests that failed.
    pub failed: u64,
    /// Failures by kind.
    pub errors: ErrorCounts,
    /// Response bytes received.
    pub bytes_in: u64,
    /// Latency of requests that got a response.
    pub latency: LatencySummary,
}

/// One second of the run, for the charts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SeriesPoint {
    /// Seconds since the run started (start of the bucket).
    pub t: u32,
    /// Requests finished in this second (equals requests per second).
    pub requests: u64,
    /// Failed requests in this second.
    pub failed: u64,
    /// Virtual users active at the end of the second.
    pub vus: u32,
    /// Median latency in ms.
    pub p50_ms: f64,
    /// 95th percentile latency in ms.
    pub p95_ms: f64,
    /// 99th percentile latency in ms.
    pub p99_ms: f64,
    /// Slowest latency in ms.
    pub max_ms: f64,
    /// Failed share of requests, percent.
    pub error_pct: f64,
    /// Response bytes received.
    pub bytes_in: u64,
}

/// A point-in-time view of the run (the live progress line, the desktop view
/// and the base of the final report).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LiveStats {
    /// Milliseconds since the run started.
    pub elapsed_ms: u64,
    /// Virtual users active now.
    pub vus: u32,
    /// Requests finished.
    pub requests: u64,
    /// Requests that failed.
    pub failed: u64,
    /// Journeys finished.
    pub iterations: u64,
    /// Journeys the open model could not start (all `max_vus` busy).
    pub dropped_iterations: u64,
    /// Requests per second over the last full second.
    pub rps_now: f64,
    /// Requests per second over the whole run.
    pub rps_avg: f64,
    /// Failed share of requests, percent.
    pub error_pct: f64,
    /// Response bytes received.
    pub bytes_in: u64,
    /// Failures by kind.
    pub errors: ErrorCounts,
    /// Overall latency.
    pub latency: LatencySummary,
    /// One-second points so far.
    pub series: Vec<SeriesPoint>,
    /// Per-request breakdown in journey order.
    pub per_request: Vec<RequestStats>,
    /// Threshold results as of now (empty when none are set).
    pub thresholds: Vec<ThresholdResult>,
    /// The most frequent errors (`401 Unauthorized` × 9,812), each with one example.
    pub top_errors: Vec<TopError>,
    /// Setup steps run (one per virtual user).
    pub setup_runs: u64,
    /// Setup steps with a failed request.
    pub setup_failed: u64,
}

#[derive(Default)]
pub(crate) struct Agg {
    hist: Histogram,
    requests: u64,
    errors: ErrorCounts,
    bytes_in: u64,
    /// Virtual users active when the second ended (per-second buckets only).
    vus: u32,
}

impl Agg {
    fn add(&mut self, latency_us: Option<u64>, kind: Option<ErrKind>, bytes: u64) {
        self.requests += 1;
        self.bytes_in += bytes;
        if let Some(us) = latency_us {
            self.hist.record(us);
        }
        if let Some(k) = kind {
            self.errors.add(k);
        }
    }

    fn merge(&mut self, o: &Agg) {
        self.hist.merge(&o.hist);
        self.requests += o.requests;
        self.bytes_in += o.bytes_in;
        self.vus += o.vus;
        self.errors.http += o.errors.http;
        self.errors.timeout += o.errors.timeout;
        self.errors.connect += o.errors.connect;
        self.errors.assertion += o.errors.assertion;
        self.errors.other += o.errors.other;
    }
}

type PerRequest = IndexMap<String, (String, String, Agg)>;

struct Inner {
    overall: Agg,
    per: PerRequest,
    /// Finished seconds not yet handed to the coordinator.
    done: Vec<(u32, Agg)>,
    cur: Agg,
    cur_sec: u32,
    iterations: u64,
    dropped: u64,
    errors: ErrorTally,
    setup_runs: u64,
    setup_failed: u64,
}

/// What a worker's recorder collected since the last [`Recorder::drain`].
/// Cheap to move across threads; the coordinator folds it into a [`Merger`].
pub struct Delta {
    overall: Agg,
    per: PerRequest,
    seconds: Vec<(u32, Agg)>,
    iterations: u64,
    dropped: u64,
    vus: u32,
    /// Every second below this has been delivered by this worker.
    watermark: u32,
    errors: ErrorTally,
    setup_runs: u64,
    setup_failed: u64,
}

/// One worker's collector. Only that worker's thread records into it, so its
/// lock is never contended; the worker hands over [`Delta`]s on a timer.
pub struct Recorder {
    start: Instant,
    inner: Mutex<Inner>,
    vus: AtomicU32,
}

impl Default for Recorder {
    fn default() -> Self {
        Self::new()
    }
}

impl Recorder {
    /// A recorder whose clock starts now.
    pub fn new() -> Self {
        Self::starting_at(Instant::now())
    }

    /// A recorder sharing the run's clock (all workers use the same start).
    pub fn starting_at(start: Instant) -> Self {
        Self {
            start,
            inner: Mutex::new(Inner {
                overall: Agg::default(),
                per: IndexMap::new(),
                done: Vec::new(),
                cur: Agg::default(),
                cur_sec: 0,
                iterations: 0,
                dropped: 0,
                errors: ErrorTally::default(),
                setup_runs: 0,
                setup_failed: 0,
            }),
            vus: AtomicU32::new(0),
        }
    }

    /// Tell the recorder how many virtual users are active.
    pub fn set_vus(&self, n: u32) {
        self.vus.store(n, Ordering::Relaxed);
    }

    /// Count a finished journey.
    pub fn iteration_done(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.iterations += 1;
        }
    }

    /// Count journeys the open model had to drop.
    pub fn dropped(&self, n: u64) {
        if let Ok(mut g) = self.inner.lock() {
            g.dropped += n;
        }
    }

    /// Record one finished request (skipped ones are ignored).
    pub fn record(&self, r: &RequestResult) {
        if r.skipped {
            return;
        }
        let latency = match (r.status, r.time_us, r.time_ms) {
            (None, _, _) => None,
            (Some(_), 0, ms) => Some(ms * 1000),
            (Some(_), us, _) => Some(us),
        };
        let kind = classify(r);
        let Ok(mut g) = self.inner.lock() else { return };
        self.roll(&mut g);
        if kind.is_some() {
            g.errors.record(r, "");
        }
        g.overall.add(latency, kind, r.size);
        g.cur.add(latency, kind, r.size);
        // Look up before inserting so the common path allocates nothing.
        if let Some(e) = g.per.get_mut(r.path.as_str()) {
            e.2.add(latency, kind, r.size);
        } else {
            let mut agg = Agg::default();
            agg.add(latency, kind, r.size);
            g.per
                .insert(r.path.clone(), (r.name.clone(), r.method.clone(), agg));
        }
    }

    /// Record one request of a setup step: not in the load figures, but its
    /// failures are listed among the top errors (as `Setup: …`).
    pub fn record_setup(&self, r: &RequestResult) {
        if r.skipped || classify(r).is_none() {
            return;
        }
        if let Ok(mut g) = self.inner.lock() {
            g.errors.record(r, "Setup: ");
        }
    }

    /// Count a finished setup step (`failed`: one of its requests failed).
    pub fn setup_done(&self, failed: bool) {
        if let Ok(mut g) = self.inner.lock() {
            g.setup_runs += 1;
            g.setup_failed += u64::from(failed);
        }
    }

    fn roll(&self, g: &mut Inner) {
        let now = self.start.elapsed().as_secs() as u32;
        let vus = self.vus.load(Ordering::Relaxed);
        while g.cur_sec < now {
            let mut a = std::mem::take(&mut g.cur);
            a.vus = vus;
            if a.requests > 0 || vus > 0 {
                g.done.push((g.cur_sec, a));
            }
            g.cur_sec += 1;
        }
    }

    /// Hand over everything collected since the last call and start afresh.
    /// With `last` the partial current second is handed over too.
    pub fn drain(&self, last: bool) -> Delta {
        let vus = self.vus.load(Ordering::Relaxed);
        let Ok(mut g) = self.inner.lock() else {
            return Delta::empty(vus, if last { u32::MAX } else { 0 });
        };
        self.roll(&mut g);
        if last && g.cur.requests > 0 {
            let mut a = std::mem::take(&mut g.cur);
            a.vus = vus;
            let sec = g.cur_sec;
            g.done.push((sec, a));
        }
        Delta {
            overall: std::mem::take(&mut g.overall),
            per: std::mem::take(&mut g.per),
            seconds: std::mem::take(&mut g.done),
            iterations: std::mem::take(&mut g.iterations),
            dropped: std::mem::take(&mut g.dropped),
            vus,
            watermark: if last { u32::MAX } else { g.cur_sec },
            errors: std::mem::take(&mut g.errors),
            setup_runs: std::mem::take(&mut g.setup_runs),
            setup_failed: std::mem::take(&mut g.setup_failed),
        }
    }
}

impl Delta {
    fn empty(vus: u32, watermark: u32) -> Self {
        Self {
            overall: Agg::default(),
            per: IndexMap::new(),
            seconds: Vec::new(),
            iterations: 0,
            dropped: 0,
            vus,
            watermark,
            errors: ErrorTally::default(),
            setup_runs: 0,
            setup_failed: 0,
        }
    }
}

/// The coordinator's view of the whole run: folds every worker's [`Delta`]
/// into one set of histograms, counters and one-second points.
pub struct Merger {
    start: Instant,
    overall: Agg,
    per: PerRequest,
    series: Vec<SeriesPoint>,
    pending: BTreeMap<u32, Agg>,
    next_sec: u32,
    marks: Vec<u32>,
    vus: Vec<u32>,
    iterations: u64,
    dropped: u64,
    errors: ErrorTally,
    setup_runs: u64,
    setup_failed: u64,
}

impl Merger {
    /// A merger for `workers` workers sharing the run clock `start`.
    pub fn new(start: Instant, workers: usize) -> Self {
        Self {
            start,
            overall: Agg::default(),
            per: IndexMap::new(),
            series: Vec::new(),
            pending: BTreeMap::new(),
            next_sec: 0,
            marks: vec![0; workers.max(1)],
            vus: vec![0; workers.max(1)],
            iterations: 0,
            dropped: 0,
            errors: ErrorTally::default(),
            setup_runs: 0,
            setup_failed: 0,
        }
    }

    /// Fold in what worker `worker` collected.
    pub fn absorb(&mut self, worker: usize, d: Delta) {
        self.overall.merge(&d.overall);
        for (path, (name, method, agg)) in d.per {
            match self.per.get_mut(&path) {
                Some(e) => e.2.merge(&agg),
                None => {
                    self.per.insert(path, (name, method, agg));
                }
            }
        }
        for (t, a) in d.seconds {
            self.pending.entry(t).or_default().merge(&a);
        }
        self.iterations += d.iterations;
        self.dropped += d.dropped;
        self.errors.merge(d.errors);
        self.setup_runs += d.setup_runs;
        self.setup_failed += d.setup_failed;
        if let (Some(m), Some(v)) = (self.marks.get_mut(worker), self.vus.get_mut(worker)) {
            *m = (*m).max(d.watermark);
            *v = d.vus;
        }
        self.settle();
    }

    fn total_vus(&self) -> u32 {
        self.vus.iter().sum()
    }

    /// Turn seconds every worker has finished into series points.
    fn settle(&mut self) {
        let clock = self.start.elapsed().as_secs() as u32;
        let upto = self.marks.iter().copied().min().unwrap_or(0).min(clock);
        while self.next_sec < upto {
            let a = self.pending.remove(&self.next_sec).unwrap_or_default();
            self.series.push(point(self.next_sec, a.vus, &a));
            self.next_sec += 1;
        }
    }

    /// Snapshot everything (without thresholds; the executor adds those).
    pub fn snapshot(&self) -> LiveStats {
        let elapsed = self.start.elapsed();
        let secs = elapsed.as_secs_f64().max(0.001);
        let requests = self.overall.requests;
        let failed = self.overall.errors.total();
        LiveStats {
            elapsed_ms: elapsed.as_millis() as u64,
            vus: self.total_vus(),
            requests,
            failed,
            iterations: self.iterations,
            dropped_iterations: self.dropped,
            rps_now: self
                .series
                .last()
                .map_or(requests as f64 / secs, |p| p.requests as f64),
            rps_avg: requests as f64 / secs,
            error_pct: pct(failed, requests),
            bytes_in: self.overall.bytes_in,
            errors: self.overall.errors,
            latency: LatencySummary::of(&self.overall.hist),
            series: self.series.clone(),
            per_request: self
                .per
                .iter()
                .map(|(path, (name, method, a))| RequestStats {
                    name: name.clone(),
                    path: path.clone(),
                    method: method.clone(),
                    requests: a.requests,
                    failed: a.errors.total(),
                    errors: a.errors,
                    bytes_in: a.bytes_in,
                    latency: LatencySummary::of(&a.hist),
                })
                .collect(),
            thresholds: Vec::new(),
            top_errors: self.errors.top(TOP_ERRORS),
            setup_runs: self.setup_runs,
            setup_failed: self.setup_failed,
        }
    }

    /// Final snapshot, after every worker handed over its last delta: flushes
    /// the partial last second into the series.
    pub fn finish(&mut self) -> LiveStats {
        let elapsed = self.start.elapsed();
        let last = elapsed.as_secs() as u32;
        let pending = std::mem::take(&mut self.pending);
        for (sec, a) in pending {
            while self.next_sec < sec {
                self.series.push(point(self.next_sec, 0, &Agg::default()));
                self.next_sec += 1;
            }
            let mut p = point(sec, a.vus, &a);
            if sec >= last {
                // A partial second: scale to a per-second figure.
                let frac = (elapsed.as_secs_f64() - f64::from(sec)).clamp(0.05, 1.0);
                p.requests = (p.requests as f64 / frac).round() as u64;
            }
            self.series.push(p);
            self.next_sec = sec + 1;
        }
        self.snapshot()
    }
}

fn pct(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        0.0
    } else {
        part as f64 * 100.0 / whole as f64
    }
}

fn point(t: u32, vus: u32, a: &Agg) -> SeriesPoint {
    SeriesPoint {
        t,
        requests: a.requests,
        failed: a.errors.total(),
        vus,
        p50_ms: ms(a.hist.percentile(50.0)),
        p95_ms: ms(a.hist.percentile(95.0)),
        p99_ms: ms(a.hist.percentile(99.0)),
        max_ms: ms(a.hist.max()),
        error_pct: pct(a.errors.total(), a.requests),
        bytes_in: a.bytes_in,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn result(path: &str, us: u64, status: u16) -> RequestResult {
        RequestResult {
            iteration: 0,
            path: path.into(),
            name: path.into(),
            folders: vec![],
            method: "GET".into(),
            url: String::new(),
            status: Some(status),
            status_text: String::new(),
            time_ms: us / 1000,
            time_us: us,
            size: 10,
            tests: vec![],
            console: vec![],
            error: None,
            skipped: false,
            visualizer: None,
            attempts: 1,
            flaky: false,
            quarantined: false,
            steps: vec![],
        }
    }

    /// Latencies are spread over four recorders, merged, and compared with one
    /// histogram fed the same data: counts, errors and percentiles match.
    #[test]
    fn merged_workers_equal_a_single_recorder() {
        let start = Instant::now();
        let samples: Vec<u64> = (0..5000u64)
            .map(|i| 200 + (i * 7919) % 90_000 + (i % 13) * 1000)
            .collect();
        let mut single = Histogram::new();
        let mut merger = Merger::new(start, 4);
        let recs: Vec<Recorder> = (0..4).map(|_| Recorder::starting_at(start)).collect();
        for (i, us) in samples.iter().enumerate() {
            single.record(*us);
            let status = if i % 50 == 0 { 500 } else { 200 };
            recs[i % 4].record(&result("/a", *us, status));
            recs[i % 4].iteration_done();
            // Deltas arrive in chunks, in any worker order.
            if i % 1000 == 999 {
                for (w, r) in recs.iter().enumerate().rev() {
                    merger.absorb(w, r.drain(false));
                }
            }
        }
        for (w, r) in recs.iter().enumerate() {
            merger.absorb(w, r.drain(true));
        }
        let stats = merger.finish();
        assert_eq!(stats.requests, 5000);
        assert_eq!(stats.iterations, 5000);
        assert_eq!(stats.errors.http, 100);
        assert_eq!(stats.latency.count, 5000);
        for (p, got) in [
            (50.0, stats.latency.p50_ms),
            (95.0, stats.latency.p95_ms),
            (99.0, stats.latency.p99_ms),
        ] {
            assert_eq!(got, single.percentile(p) as f64 / 1000.0, "p{p}");
        }
        assert_eq!(stats.latency.max_ms, single.max() as f64 / 1000.0);
        assert_eq!(stats.per_request.len(), 1);
        assert_eq!(stats.per_request[0].requests, 5000);
        assert_eq!(stats.series.iter().map(|p| p.failed).sum::<u64>(), 100);
    }

    /// A second is only published once every worker has passed it.
    #[test]
    fn seconds_wait_for_the_slowest_worker() {
        let start = Instant::now() - Duration::from_millis(3500);
        let mut m = Merger::new(start, 2);
        let a = Recorder::starting_at(start);
        let b = Recorder::starting_at(start);
        a.record(&result("/a", 1000, 200));
        m.absorb(0, a.drain(false));
        // Worker 1 has not reported yet: nothing is final.
        assert!(m.snapshot().series.is_empty());
        b.record(&result("/a", 2000, 200));
        m.absorb(1, b.drain(false));
        assert_eq!(m.snapshot().series.len(), 3);
        m.absorb(0, a.drain(true));
        m.absorb(1, b.drain(true));
        let fin = m.finish();
        assert_eq!(fin.requests, 2);
        assert_eq!(fin.series.len(), 4);
    }
}
