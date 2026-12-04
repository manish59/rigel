//! `--bench-scale`: scale scenarios inside the real window, driven by
//! `scripts/bench-scale.sh`. Opens the collection given on the command line,
//! then measures opening, sidebar filter, tree scrolling, tab switching and
//! large responses, and prints one JSON line.
//!
//! Latency of an action = from the action to the start of the frame after the
//! one that drew it (so it includes layout and paint). A watchdog thread runs
//! `sample <pid> 1` (macOS) whenever the UI thread is stuck for more than
//! [`STALL_MS`] inside a scenario, so a hang leaves a main-thread stack behind.
//!
//! Env: `RIGEL_BENCH_FILES_URL` (base URL serving the response fixtures, e.g.
//! `http://127.0.0.1:PORT/files`), `RIGEL_BENCH_RESPONSES` (comma-separated
//! file names), `RIGEL_BENCH_STALL_DIR` (where stall samples go),
//! `RIGEL_BENCH_IDLE_SECS` (length of the idle measurement, default 3).

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gpui::*;
use rigel_model::Request as RigelRequest;

use crate::app::{AppView, RENDERS, STARTUP_MS, T0};
use crate::exec::{RespState, runtime};
use crate::json::FindOpts;
use crate::sys;

type Cx = AsyncWindowContext;

/// The UI thread counts as stalled after this long inside one scenario step.
const STALL_MS: u64 = 250;

/// When the current step started (ms since T0, +1); 0 when idle.
static BUSY_SINCE: AtomicU64 = AtomicU64::new(0);
/// Stalls detected (and sampled) so far.
static STALLS: AtomicU64 = AtomicU64::new(0);
/// Longest stall seen, in ms.
static WORST_STALL: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    T0.get()
        .map_or(0, |t| t.elapsed().as_millis() as u64)
        .saturating_add(1)
}

fn busy() {
    BUSY_SINCE.store(now_ms(), Ordering::Relaxed);
}

fn idle() {
    BUSY_SINCE.store(0, Ordering::Relaxed);
}

/// Samples the process once per stall (up to 8 samples per run).
fn watchdog() {
    std::thread::spawn(|| {
        let dir = std::env::var_os("RIGEL_BENCH_STALL_DIR").map(std::path::PathBuf::from);
        let mut sampled_for = 0u64;
        loop {
            std::thread::sleep(Duration::from_millis(25));
            let since = BUSY_SINCE.load(Ordering::Relaxed);
            if since == 0 {
                continue;
            }
            let stuck = now_ms().saturating_sub(since);
            if stuck > STALL_MS {
                WORST_STALL.fetch_max(stuck, Ordering::Relaxed);
                if sampled_for != since {
                    sampled_for = since;
                    let n = STALLS.fetch_add(1, Ordering::Relaxed);
                    eprintln!("stall: UI thread busy for {stuck} ms (step started at {since} ms)");
                    if let Some(dir) = &dir
                        && cfg!(target_os = "macos")
                        && n < 8
                    {
                        let file = dir.join(format!("stall-{n}.txt"));
                        let _ = std::process::Command::new("/usr/bin/sample")
                            .arg(std::process::id().to_string())
                            .arg("1")
                            .arg("-mayDie")
                            .arg("-file")
                            .arg(&file)
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .status();
                    }
                }
            }
        }
    });
}

async fn frame(cx: &mut Cx) -> Option<Instant> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    busy();
    cx.update(|window, _| {
        window.on_next_frame(move |_, _| {
            let _ = tx.send(Instant::now());
        });
    })
    .ok()?;
    let t = rx.await.ok();
    idle();
    t
}

async fn sleep(d: Duration) {
    let _ = runtime()
        .spawn(async move { tokio::time::sleep(d).await })
        .await;
}

/// Run `f` on the UI thread, then wait until its result is on screen.
/// Returns (time inside `f`, latency to the frame after the one drawing it).
async fn act<R>(
    view: &WeakEntity<AppView>,
    cx: &mut Cx,
    f: impl FnOnce(&mut AppView, &mut Window, &mut Context<AppView>) -> R,
) -> Option<(R, f64, f64)> {
    let t0 = Instant::now();
    busy();
    let r = view
        .update_in(cx, |this, window, cx| {
            let r = f(this, window, cx);
            cx.notify();
            r
        })
        .ok()?;
    let sync = ms(t0.elapsed());
    frame(cx).await?;
    let t2 = frame(cx).await?;
    Some((r, sync, ms(t2.duration_since(t0))))
}

/// Type into the sidebar filter, then wait until the filter result (computed
/// off the UI thread) is on screen. Returns the latency.
async fn filter_to(view: &WeakEntity<AppView>, cx: &mut Cx, q: &'static str) -> Option<f64> {
    let t0 = Instant::now();
    busy();
    view.update_in(cx, |this, window, cx| {
        this.filter.update(cx, |s, cx| s.set_value(q, window, cx));
        cx.notify();
    })
    .ok()?;
    // Poll (not per frame, which would add a frame of latency) until the
    // result is applied; then the frame that draws it and the one after.
    while view.update(cx, |this, _| this.filter_pending()).ok()? {
        sleep(Duration::from_millis(1)).await;
    }
    frame(cx).await?;
    let t2 = frame(cx).await?;
    Some(ms(t2.duration_since(t0)))
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn pct(v: &[f64], p: f64) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    if s.is_empty() {
        return 0.0;
    }
    let ix = ((s.len() as f64 * p).ceil() as usize).clamp(1, s.len()) - 1;
    s[ix]
}

fn max(v: &[f64]) -> f64 {
    v.iter().copied().fold(0.0, f64::max)
}

/// Accumulates `"key":value` pairs of the result line.
struct Out(String);

impl Out {
    fn num(&mut self, k: &str, v: f64) {
        let sep = if self.0.is_empty() { "" } else { "," };
        let _ = write!(self.0, "{sep}\"{k}\":{}", (v * 100.0).round() / 100.0);
    }
    fn mem(&mut self, k: &str) {
        self.num(&format!("{k}_footprint_mb"), sys::footprint_mb());
        self.num(&format!("{k}_rss_mb"), sys::rss_mb());
    }
}

/// Interval between consecutive frames while `step` runs once per frame.
async fn frames(
    view: &WeakEntity<AppView>,
    cx: &mut Cx,
    n: usize,
    mut step: impl FnMut(usize, &mut AppView, &mut Context<AppView>),
) -> Option<Vec<f64>> {
    let mut prev = frame(cx).await?;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        busy();
        view.update(cx, |this, cx| {
            step(i, this, cx);
            cx.notify();
        })
        .ok()?;
        let now = frame(cx).await?;
        out.push(ms(now.duration_since(prev)));
        prev = now;
    }
    Some(out)
}

/// Drive the scale benchmark, print one JSON line, exit.
pub async fn run(view: WeakEntity<AppView>, cx: &mut Cx) -> Option<()> {
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(600));
        println!("{{\"error\":\"timeout\"}}");
        std::process::exit(2);
    });
    watchdog();
    let mut o = Out(String::new());

    // 1. Startup and open.
    while STARTUP_MS.get().is_none() {
        frame(cx).await?;
    }
    o.num("startup_ms", STARTUP_MS.get().copied().unwrap_or(0.0));
    loop {
        let ready = view
            .update(cx, |this, _| this.ws.is_some() && !this.rows.is_empty())
            .ok()?;
        if ready {
            break;
        }
        sleep(Duration::from_millis(5)).await;
    }
    o.num(
        "open_ms",
        T0.get().map_or(0.0, |t| ms(t.elapsed())) - STARTUP_MS.get().copied().unwrap_or(0.0),
    );
    let (paths, folders) = view
        .update(cx, |this, _| {
            let ws = this.ws.as_ref()?;
            let paths: Vec<String> = ws.index.requests().iter().map(|r| r.path.clone()).collect();
            let mut folders = Vec::new();
            fn go(f: &rigel_workspace::IndexFolder, out: &mut Vec<String>) {
                for it in &f.items {
                    if let rigel_workspace::IndexItem::Folder(s) = it {
                        out.push(s.path.clone());
                        go(s, out);
                    }
                }
            }
            go(&ws.index.root, &mut folders);
            Some((paths, folders))
        })
        .ok()??;
    o.num("requests", paths.len() as f64);
    sleep(Duration::from_millis(1500)).await;
    o.mem("open");

    // 2. Sidebar filter: typing a word, then a few one-shot queries. Typed
    // the way a user does: into the focused field, which loses focus after.
    // (`set_value` on an unfocused gpui-component input starts a cursor blink
    // that never stops, redrawing the window twice a second.)
    view.update_in(cx, |this, window, cx| {
        this.filter.update(cx, |s, cx| s.focus(window, cx))
    })
    .ok()?;
    let mut typing = Vec::new();
    let word = "customer";
    for n in 1..=word.len() {
        typing.push(filter_to(&view, cx, &word[..n]).await?);
    }
    o.num("filter_type_max_ms", max(&typing));
    o.num("filter_type_p50_ms", pct(&typing, 0.5));
    let mut shots = Vec::new();
    for q in ["inv pay", "zzzz-no-match", "post", "/api/v2/refund/4", ""] {
        shots.push(filter_to(&view, cx, q).await?);
    }
    o.num("filter_query_max_ms", max(&shots));
    view.update_in(cx, |this, window, _| window.focus(&this.focus))
        .ok()?;

    // 3. Expand every folder, then scroll the tree.
    let (rows, _, lat) = act(&view, cx, move |this, _, cx| {
        this.expanded.extend(folders);
        this.rebuild_rows(cx);
        this.rows.len()
    })
    .await?;
    o.num("rows_expanded", rows as f64);
    o.num("expand_all_ms", lat);
    let dts = frames(&view, cx, 300, |i, this, _| {
        let target = if i % 50 == 0 {
            [0, rows / 2, rows.saturating_sub(30), rows / 4][(i / 50) % 4]
        } else {
            (i * 97) % rows.max(1)
        };
        this.sidebar_scroll
            .scroll_to_item(target, ScrollStrategy::Top);
    })
    .await?;
    o.num("tree_scroll_p99_ms", pct(&dts, 0.99));
    o.num("tree_scroll_max_ms", max(&dts));

    // 4. Open 50 requests as tabs, then switch between them.
    let step = (paths.len() / 50).max(1);
    let picks: Vec<String> = paths.iter().step_by(step).take(50).cloned().collect();
    let mut opens = Vec::new();
    for p in &picks {
        let p = p.clone();
        let (_, _, lat) = act(&view, cx, move |this, window, cx| {
            this.open_request(&p, window, cx)
        })
        .await?;
        opens.push(lat);
    }
    o.num("tab_open_p50_ms", pct(&opens, 0.5));
    o.num("tab_open_max_ms", max(&opens));
    let ntabs = view.update(cx, |this, _| this.tabs.len()).ok()?;
    let mut switches = Vec::new();
    for i in 0..100 {
        let ix = (i * 7) % ntabs.max(1);
        let (_, _, lat) = act(&view, cx, move |this, window, cx| {
            this.activate(ix, window, cx)
        })
        .await?;
        switches.push(lat);
    }
    o.num("tab_switch_p50_ms", pct(&switches, 0.5));
    o.num("tab_switch_p99_ms", pct(&switches, 0.99));
    o.num("tab_switch_max_ms", max(&switches));
    sleep(Duration::from_millis(500)).await;
    o.mem("tabs");

    // 5. Large responses through the real send path.
    let base = std::env::var("RIGEL_BENCH_FILES_URL").unwrap_or_default();
    let names = std::env::var("RIGEL_BENCH_RESPONSES").unwrap_or_default();
    for name in names
        .split(',')
        .filter(|s| !s.is_empty() && !base.is_empty())
    {
        let key: String = name
            .trim_end_matches(".json")
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let url = format!("{base}/{name}");
        let t0 = Instant::now();
        act(&view, cx, move |this, window, cx| {
            this.open_new_tab(RigelRequest::new(name, "GET", url));
            let ix = this.tabs.len() - 1;
            this.activate(ix, window, cx);
            this.send(window, cx);
        })
        .await?;
        // Wait for the response (sampling memory: the peak is mid-flight).
        let mut peak = 0f64;
        let ok = loop {
            peak = peak.max(sys::footprint_mb());
            let state = view
                .update(cx, |this, cx| {
                    this.active_live().map(|l| match l.resp.read(cx).state() {
                        RespState::Done(_) => 1,
                        RespState::Error(e) => {
                            eprintln!("{name}: {e}");
                            2
                        }
                        _ => 0,
                    })
                })
                .ok()??;
            if state != 0 {
                break state == 1;
            }
            sleep(Duration::from_millis(10)).await;
        };
        if !ok {
            continue;
        }
        frame(cx).await?;
        let shown = frame(cx).await?;
        o.num(&format!("{key}_show_ms"), ms(shown.duration_since(t0)));
        sleep(Duration::from_millis(500)).await;
        o.num(
            &format!("{key}_peak_footprint_mb"),
            peak.max(sys::footprint_mb()),
        );
        o.mem(&key);
        let (handle, doc, weak_resp) = view
            .update(cx, |this, cx| {
                let resp = this.active_live()?.resp.clone();
                let r = resp.read(cx);
                let resp = r.response()?;
                Some((
                    r.pretty_scroll(cx),
                    resp.doc.clone(),
                    std::sync::Arc::downgrade(&resp),
                ))
            })
            .ok()??;
        let weak_doc = std::sync::Arc::downgrade(&doc);
        let lines = doc.line_count();
        if let Some(handle) = handle {
            let dts = frames(&view, cx, 200, |i, _, _| {
                let target = if i % 40 == 0 {
                    [0, lines / 2, lines.saturating_sub(40), lines / 4][(i / 40) % 4]
                } else {
                    (i * 131) % lines.max(1)
                };
                handle.scroll_to_item(target, ScrollStrategy::Top);
            })
            .await?;
            o.num(&format!("{key}_scroll_p99_ms"), pct(&dts, 0.99));
            o.num(&format!("{key}_scroll_max_ms"), max(&dts));
        }
        // Find runs off the UI thread in the app; time it the same way.
        let t = Instant::now();
        let d2 = doc.clone();
        let hits = runtime()
            .spawn_blocking(move || {
                d2.find_opts("customer", FindOpts::default(), 50_000)
                    .map(|v| v.len())
                    .unwrap_or(0)
            })
            .await
            .unwrap_or(0);
        o.num(&format!("{key}_find_ms"), ms(t.elapsed()));
        o.num(&format!("{key}_find_hits"), hits as f64);
        o.mem(&format!("{key}_after_find"));
        drop(doc);
        // The Raw view (a second document, built lazily).
        let (_, _, lat) = act(&view, cx, |this, _, cx| {
            if let Some(l) = this.active_live() {
                l.resp.update(cx, |r, cx| r.restore_ui("raw", 0.0, cx));
            }
        })
        .await?;
        o.num(&format!("{key}_raw_switch_ms"), lat);
        for _ in 0..30 {
            frame(cx).await?;
        }
        // Let go of the response: memory must come back.
        act(&view, cx, |this, _, cx| {
            if let Some(l) = this.active_live() {
                l.resp.update(cx, |r, cx| {
                    r.restore_ui("pretty", 0.0, cx);
                    r.set_state(RespState::Idle, cx)
                });
            }
        })
        .await?;
        sleep(Duration::from_millis(800)).await;
        for _ in 0..3 {
            frame(cx).await?;
        }
        o.mem(&format!("{key}_released"));
        // Anything still holding the response after it was cleared is a leak.
        o.num(
            &format!("{key}_resp_alive"),
            weak_resp.strong_count() as f64,
        );
        o.num(&format!("{key}_doc_alive"), weak_doc.strong_count() as f64);
    }

    // 6. Idle. With a stall directory, also sample what an idle process does.
    sleep(Duration::from_millis(2000)).await;
    if let Some(dir) = std::env::var_os("RIGEL_BENCH_STALL_DIR")
        && cfg!(target_os = "macos")
    {
        let file = std::path::Path::new(&dir).join("idle.txt");
        std::thread::spawn(move || {
            let _ = std::process::Command::new("/usr/bin/sample")
                .arg(std::process::id().to_string())
                .arg("2")
                .arg("-mayDie")
                .arg("-file")
                .arg(&file)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        });
    }
    let idle_secs = std::env::var("RIGEL_BENCH_IDLE_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3);
    let r0 = RENDERS.load(Ordering::Relaxed);
    let c0 = sys::cpu_time();
    let w0 = Instant::now();
    sleep(Duration::from_secs(idle_secs)).await;
    let cpu = (sys::cpu_time() - c0).as_secs_f64();
    o.num("idle_cpu_pct", cpu / w0.elapsed().as_secs_f64() * 100.0);
    o.num(
        "idle_root_renders",
        (RENDERS.load(Ordering::Relaxed) - r0) as f64,
    );
    o.mem("end");
    o.num("stalls", STALLS.load(Ordering::Relaxed) as f64);
    o.num("worst_stall_ms", WORST_STALL.load(Ordering::Relaxed) as f64);
    println!("{{{}}}", o.0);
    std::process::exit(0);
}
