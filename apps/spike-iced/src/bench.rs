//! Automated `--bench` mode: a frame-driven state machine that prints one JSON line.
//!
//! Frame time is the interval between consecutive `RedrawRequested` events of the
//! window (iced's `window::frames()`), i.e. start-of-frame to start-of-next-frame
//! as the shell schedules them (vsync-paced, so the floor is the display refresh).

use std::sync::Arc;
use std::time::Instant;

use iced::Task;
use rigel_engine::PreparedBody;
use rigel_engine::http::PreparedRequest;
use rigel_model::RequestSettings;

use crate::{App, Msg, Resp, Response, doc};

const TABS: usize = 200;
const SCROLL_FRAMES: u32 = 600;
const REQUESTS: usize = 20;

#[derive(PartialEq, Clone, Copy)]
enum Phase {
    Startup,
    Tabs(u32),
    Generating,
    Loading,
    Shown(u32),
    Scroll(u32),
    Requests,
    Idle,
    Done,
}

/// Benchmark state and collected metrics.
pub struct Bench {
    start: Instant,
    phase: Phase,
    last: Option<Instant>,
    dts: Vec<f64>,
    t0: Instant,
    completed: usize,
    cpu0: f64,
    startup_ms: f64,
    rss_tabs: f64,
    load_ms: f64,
    rss_50: f64,
    p50: f64,
    p99: f64,
    max: f64,
    p99_req: f64,
}

impl Bench {
    pub fn new(start: Instant) -> Self {
        Self {
            start,
            phase: Phase::Startup,
            last: None,
            dts: Vec::new(),
            t0: start,
            completed: 0,
            cpu0: 0.0,
            startup_ms: 0.0,
            rss_tabs: 0.0,
            load_ms: 0.0,
            rss_50: 0.0,
            p50: 0.0,
            p99: 0.0,
            max: 0.0,
            p99_req: 0.0,
        }
    }

    pub fn is_idle(&self) -> bool {
        matches!(self.phase, Phase::Idle | Phase::Done)
    }
}

fn rss_mb() -> f64 {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let pid = Pid::from_u32(std::process::id());
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().with_memory(),
    );
    sys.process(pid)
        .map_or(0.0, |p| p.memory() as f64 / (1024.0 * 1024.0))
}

fn cpu_secs() -> f64 {
    // SAFETY: getrusage only writes into the zeroed struct we pass.
    let ru = unsafe {
        let mut ru: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut ru);
        ru
    };
    let tv = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    tv(ru.ru_utime) + tv(ru.ru_stime)
}

fn pct(v: &[f64], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    s[(((s.len() - 1) as f64) * p).round() as usize]
}

fn r2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// Scroll position for scroll-benchmark frame `f` (top, middle, bottom, steady, fling, jumps).
fn scroll_plan(f: u32, total: usize) -> usize {
    let max = total.saturating_sub(40);
    let seg = f / 100;
    let k = (f % 100) as usize;
    match seg {
        0 => k * 2,
        1 => max / 2 + k * 3,
        2 => max.saturating_sub(k * 5),
        3 => (f as usize * 2_654_435_761) % (max + 1),
        4 => (k * 40) % (max + 1),
        _ => {
            if k.is_multiple_of(10) {
                (f as usize * 7_919_000) % (max + 1)
            } else {
                max / 3 + k
            }
        }
    }
}

/// Handle one window frame.
pub fn on_frame(app: &mut App, at: Instant) -> Task<Msg> {
    let port = app.port;
    let Some(b) = app.bench.as_mut() else {
        return Task::none();
    };
    let dt = b.last.map(|l| at.duration_since(l).as_secs_f64() * 1000.0);
    b.last = Some(at);
    match b.phase {
        Phase::Startup => {
            b.startup_ms = b.start.elapsed().as_secs_f64() * 1000.0;
            b.phase = Phase::Tabs(0);
            let reqs: Vec<_> = app
                .requests
                .iter()
                .map(|(p, r)| (p.clone(), r.clone()))
                .collect();
            for i in 0..TABS {
                let (p, r) = &reqs[i % reqs.len()];
                let mut r = r.clone();
                r.name = format!("{} #{}", r.name, i + 1);
                app.push_tab(format!("{p}#{i}"), r);
            }
        }
        Phase::Tabs(n) => {
            if n >= 5 {
                b.rss_tabs = rss_mb();
                b.phase = Phase::Generating;
                return Task::perform(
                    async {
                        let v =
                            tokio::task::spawn_blocking(|| doc::generate_json(50 * 1024 * 1024))
                                .await
                                .unwrap_or_default();
                        Arc::new(v)
                    },
                    Msg::BenchGenerated,
                );
            }
            b.phase = Phase::Tabs(n + 1);
        }
        Phase::Generating | Phase::Loading => {}
        Phase::Shown(n) => {
            if n >= 1 {
                b.load_ms = b.t0.elapsed().as_secs_f64() * 1000.0;
                b.rss_50 = rss_mb();
                b.dts.clear();
                b.last = None;
                b.phase = Phase::Scroll(0);
            } else {
                b.phase = Phase::Shown(n + 1);
            }
        }
        Phase::Scroll(f) => {
            if let Some(dt) = dt {
                b.dts.push(dt);
            }
            let total = app
                .active_tab()
                .and_then(|t| match &t.resp {
                    Resp::Done(r) => Some(r.doc.line_count()),
                    _ => None,
                })
                .unwrap_or(0);
            if let Some(t) = app.active_tab_mut() {
                t.scroll = scroll_plan(f, total);
            }
            let b = app.bench.as_mut().expect("bench");
            if f + 1 >= SCROLL_FRAMES {
                b.p50 = pct(&b.dts, 0.5);
                b.p99 = pct(&b.dts, 0.99);
                b.max = pct(&b.dts, 1.0);
                b.dts.clear();
                b.completed = 0;
                b.phase = Phase::Requests;
                return fire_requests(app, port);
            }
            b.phase = Phase::Scroll(f + 1);
        }
        Phase::Requests => {
            if let Some(dt) = dt {
                b.dts.push(dt);
            }
            let finished = b.completed >= REQUESTS && b.dts.len() >= 60;
            if finished {
                b.p99_req = pct(&b.dts, 0.99);
                b.phase = Phase::Idle;
                b.cpu0 = cpu_secs();
                b.t0 = Instant::now();
            } else {
                app.scroll_by(3);
            }
        }
        Phase::Idle | Phase::Done => {}
    }
    Task::none()
}

fn fire_requests(app: &App, port: u16) -> Task<Msg> {
    let tasks = (0..REQUESTS).map(|_| {
        let client = app.http.clone();
        let req = PreparedRequest {
            method: "GET".into(),
            url: format!("http://127.0.0.1:{port}/slow"),
            headers: vec![],
            body: PreparedBody::None,
        };
        Task::perform(
            async move {
                let _ = client.send(&req, &RequestSettings::default()).await;
            },
            |_| Msg::BenchRequestDone,
        )
    });
    Task::batch(tasks)
}

/// A benchmark request finished.
pub fn on_request_done(app: &mut App) {
    if let Some(b) = app.bench.as_mut() {
        b.completed += 1;
    }
}

/// The 50 MB document has been generated; load it like a response.
pub fn on_generated(app: &mut App, bytes: Arc<Vec<u8>>) -> Task<Msg> {
    let Some(b) = app.bench.as_mut() else {
        return Task::none();
    };
    b.phase = Phase::Loading;
    b.t0 = Instant::now();
    Task::perform(
        async move {
            tokio::task::spawn_blocking(move || {
                let size = bytes.len();
                Arc::new(Response {
                    status: 200,
                    status_text: "OK".into(),
                    size,
                    time_ms: 0,
                    headers: vec![],
                    doc: doc::prepare_body(&bytes),
                })
            })
            .await
            .ok()
        },
        |r| match r {
            Some(r) => Msg::BenchLoaded(r),
            None => Msg::BenchRequestDone,
        },
    )
}

/// The 50 MB response is ready: show it in the active tab.
pub fn on_loaded(app: &mut App, resp: Arc<Response>) {
    if let Some(t) = app.active_tab_mut() {
        t.resp = Resp::Done(resp);
        t.scroll = 0;
    }
    if let Some(b) = app.bench.as_mut() {
        b.phase = Phase::Shown(0);
    }
}

/// Idle sampling tick: after 3 s, print the JSON line and exit.
pub fn on_idle_tick(app: &mut App) -> Task<Msg> {
    let Some(b) = app.bench.as_mut() else {
        return Task::none();
    };
    let wall = b.t0.elapsed().as_secs_f64();
    if b.phase != Phase::Idle || wall < 3.0 {
        return Task::none();
    }
    b.phase = Phase::Done;
    let idle_cpu = (cpu_secs() - b.cpu0) / wall * 100.0;
    let bin_mb = std::env::current_exe()
        .and_then(std::fs::metadata)
        .map_or(0.0, |m| m.len() as f64 / (1024.0 * 1024.0));
    println!(
        "{{\"framework\":\"iced\",\"startup_ms\":{},\"rss_mb_200_tabs\":{},\"load_50mb_ms\":{},\"rss_mb_50mb\":{},\"frame_p50_ms\":{},\"frame_p99_ms\":{},\"frame_max_ms\":{},\"frame_p99_ms_during_requests\":{},\"idle_cpu_pct\":{},\"binary_mb\":{}}}",
        r2(b.startup_ms),
        r2(b.rss_tabs),
        r2(b.load_ms),
        r2(b.rss_50),
        r2(b.p50),
        r2(b.p99),
        r2(b.max),
        r2(b.p99_req),
        r2(idle_cpu),
        r2(bin_mb)
    );
    iced::exit()
}
