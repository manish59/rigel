//! Load-test metrics: one recorder shared by every virtual user.
//!
//! Only sizes and timings are stored (never bodies). Latency goes into
//! fixed-size histograms, overall, per request and per one-second bucket, so
//! memory does not grow with the request count. The one-second buckets feed the
//! charts; the current second's histogram is folded into a point when the
//! clock moves on.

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
}

#[derive(Default)]
struct Agg {
    hist: Histogram,
    requests: u64,
    errors: ErrorCounts,
    bytes_in: u64,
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
}

struct Inner {
    overall: Agg,
    per: IndexMap<String, (String, String, Agg)>,
    series: Vec<SeriesPoint>,
    cur: Agg,
    cur_sec: u32,
    iterations: u64,
    dropped: u64,
}

/// Collects results from every virtual user.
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
        Self {
            start: Instant::now(),
            inner: Mutex::new(Inner {
                overall: Agg::default(),
                per: IndexMap::new(),
                series: Vec::new(),
                cur: Agg::default(),
                cur_sec: 0,
                iterations: 0,
                dropped: 0,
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
        g.overall.add(latency, kind, r.size);
        g.cur.add(latency, kind, r.size);
        let entry = g
            .per
            .entry(r.path.clone())
            .or_insert_with(|| (r.name.clone(), r.method.clone(), Agg::default()));
        entry.2.add(latency, kind, r.size);
    }

    /// Fold finished seconds into the series (also call from a timer so idle
    /// seconds appear).
    pub fn tick(&self) {
        if let Ok(mut g) = self.inner.lock() {
            self.roll(&mut g);
        }
    }

    fn roll(&self, g: &mut Inner) {
        let now = self.start.elapsed().as_secs() as u32;
        while g.cur_sec < now {
            let vus = self.vus.load(Ordering::Relaxed);
            let a = std::mem::take(&mut g.cur);
            g.series.push(point(g.cur_sec, vus, &a));
            g.cur_sec += 1;
        }
    }

    /// Seconds-resolution series so far (complete seconds only).
    pub fn series(&self) -> Vec<SeriesPoint> {
        self.inner
            .lock()
            .map(|g| g.series.clone())
            .unwrap_or_default()
    }

    /// Snapshot everything (without thresholds; the executor adds those).
    pub fn snapshot(&self) -> LiveStats {
        let elapsed = self.start.elapsed();
        let Ok(mut g) = self.inner.lock() else {
            return LiveStats::default();
        };
        self.roll(&mut g);
        let secs = elapsed.as_secs_f64().max(0.001);
        let requests = g.overall.requests;
        let failed = g.overall.errors.total();
        LiveStats {
            elapsed_ms: elapsed.as_millis() as u64,
            vus: self.vus.load(Ordering::Relaxed),
            requests,
            failed,
            iterations: g.iterations,
            dropped_iterations: g.dropped,
            rps_now: g
                .series
                .last()
                .map_or(requests as f64 / secs, |p| p.requests as f64),
            rps_avg: requests as f64 / secs,
            error_pct: pct(failed, requests),
            bytes_in: g.overall.bytes_in,
            errors: g.overall.errors,
            latency: LatencySummary::of(&g.overall.hist),
            series: g.series.clone(),
            per_request: g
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
        }
    }

    /// Final snapshot: flushes the partial last second into the series.
    pub fn finish(&self) -> LiveStats {
        let elapsed = self.start.elapsed();
        if let Ok(mut g) = self.inner.lock() {
            self.roll(&mut g);
            if g.cur.requests > 0 {
                let vus = self.vus.load(Ordering::Relaxed);
                let a = std::mem::take(&mut g.cur);
                let sec = g.cur_sec;
                let mut p = point(sec, vus, &a);
                // A partial second: scale to a per-second figure.
                let frac = (elapsed.as_secs_f64() - f64::from(sec)).clamp(0.05, 1.0);
                p.requests = (p.requests as f64 / frac).round() as u64;
                g.series.push(p);
            }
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
