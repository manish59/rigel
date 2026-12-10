//! `--bench`: scripted, headless-of-humans benchmark run inside the real window.
//!
//! Frame time = interval between consecutive `Window::on_next_frame`
//! callbacks, which gpui runs at the start of each frame it draws. Every
//! iteration changes state and calls `notify`, so each interval is one full
//! layout+paint+present cycle (capped by display vsync).

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::*;
use rigel_model::Request as RigelRequest;
use tokio::task::JoinSet;

use crate::app::{AppView, RENDERS, STARTUP_MS};
use crate::exec::{self, Env, Resp, RespState, runtime};
use crate::json::{self, Doc};
use crate::sys;

type Cx = AsyncWindowContext;

async fn frame(cx: &mut Cx) -> Option<Instant> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    cx.update(|window, _| {
        window.on_next_frame(move |_, _| {
            let _ = tx.send(Instant::now());
        });
    })
    .ok()?;
    rx.await.ok()
}

async fn sleep(d: Duration) {
    let _ = runtime()
        .spawn(async move { tokio::time::sleep(d).await })
        .await;
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let ix = ((sorted.len() as f64 * p).ceil() as usize).clamp(1, sorted.len()) - 1;
    sorted[ix]
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// One scripted frame: scroll somewhere, request a frame, wait for it.
async fn step(
    view: &WeakEntity<AppView>,
    cx: &mut Cx,
    handle: &UniformListScrollHandle,
    line: usize,
    prev: &mut Instant,
) -> Option<f64> {
    handle.scroll_to_item(line, ScrollStrategy::Top);
    view.update(cx, |_, cx| cx.notify()).ok()?;
    let now = frame(cx).await?;
    let dt = now.duration_since(*prev).as_secs_f64() * 1000.0;
    *prev = now;
    Some(dt)
}

fn target_line(f: usize, lines: usize, last: usize) -> usize {
    if f.is_multiple_of(60) {
        let jumps = [
            0,
            lines / 2,
            lines.saturating_sub(40),
            lines / 4,
            lines * 3 / 4,
        ];
        jumps[(f / 60) % jumps.len()]
    } else {
        (last + 37) % lines.max(1)
    }
}

/// Drive the whole benchmark, print one JSON line, exit.
pub async fn run(view: WeakEntity<AppView>, port: u16, cx: &mut Cx) -> Option<()> {
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(300));
        println!("{{\"error\":\"timeout\"}}");
        std::process::exit(2);
    });

    // 1. startup: wait until the first frame has been presented.
    while STARTUP_MS.get().is_none() {
        frame(cx).await?;
    }
    let startup_ms = STARTUP_MS.get().copied().unwrap_or(0.0);
    // Wait for the workspace (sidebar from the index) to load.
    loop {
        let ready = view.update(cx, |this, _| this.ws.is_some()).ok()?;
        if ready {
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    sleep(Duration::from_millis(300)).await;

    // 2. 200 tabs.
    view.update_in(cx, |this, window, cx| {
        for i in 0..200 {
            let mut r =
                RigelRequest::new(format!("Request #{}", i + 1), "GET", "{{base_url}}/users");
            if i % 3 == 0 {
                r.method = "POST".into();
            }
            this.open_new_tab(r);
        }
        this.activate(199, window, cx);
    })
    .ok()?;
    for _ in 0..4 {
        frame(cx).await?;
    }
    sleep(Duration::from_millis(300)).await;
    let rss_tabs = sys::rss_mb();

    // 3. 50 MB document: generate (untimed), then time pretty-print + index
    //    + first frame showing it.
    let src = runtime()
        .spawn_blocking(|| json::generate(50 * 1024 * 1024))
        .await
        .ok()?;
    let size = src.len() as u64;
    let t0 = Instant::now();
    let doc = runtime()
        .spawn_blocking(move || Doc::build(src.into_bytes(), true))
        .await
        .ok()?;
    let lines = doc.line_count();
    let handle = view
        .update(cx, |this, cx| {
            let resp = this.active_live()?.resp.clone();
            resp.update(cx, |r, cx| {
                r.set_state(
                    RespState::Done(Arc::new(Resp {
                        status: 200,
                        status_text: "OK".into(),
                        size,
                        time_ms: 0,
                        ready_doc: std::sync::Mutex::new(Some(doc)),
                        headers: vec![("content-type".into(), "application/json".into())],
                        body: Default::default(),
                        tests: vec![],
                        console: vec![],
                        visualizer: None,
                        timeline: None,
                        vars: None,
                        sent: None,
                    })),
                    cx,
                )
            });
            cx.notify();
            resp.read(cx).pretty_scroll(cx)
        })
        .ok()??;
    frame(cx).await?;
    let t1 = frame(cx).await?;
    let load_ms = t1.duration_since(t0).as_secs_f64() * 1000.0;
    sleep(Duration::from_millis(300)).await;
    let rss_50 = sys::rss_mb();

    // 4. 600 scripted scroll frames.
    let mut prev = frame(cx).await?;
    let mut dts = Vec::with_capacity(600);
    let mut last = 0usize;
    for f in 0..600 {
        last = target_line(f, lines, last);
        dts.push(step(&view, cx, &handle, last, &mut prev).await?);
    }
    if let Some((i, m)) = dts.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)) {
        eprintln!(
            "worst scroll frame: #{i} = {m:.1} ms (line {})",
            target_line(i, lines, 0)
        );
    }
    let mut sorted = dts.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));

    // 5. 20 concurrent requests through rigel-engine while still scrolling.
    let env = view
        .update(cx, |this, _| Env {
            client: this.client.clone(),
            tokens: this.tokens_handle(),
            vars: Default::default(),
            base_dir: std::path::PathBuf::from("."),
            inherited_auth: rigel_model::Auth::None,
            allowed_outside_files: Default::default(),
            collection: None,
            path: String::new(),
            run_scripts: false,
            trust: rigel_engine::Trust::Full,
            environment: None,
            guard: None,
            secret_resolver: None,
            capture: None,
            seed: None,
            netlog_key: None,
        })
        .ok()?;
    let job = runtime().spawn(async move {
        let mut set = JoinSet::new();
        for i in 0..20 {
            let r = RigelRequest::new(
                format!("bench {i}"),
                "GET",
                format!("http://127.0.0.1:{port}/big?mb=1&delay=250"),
            );
            let e = env.clone();
            set.spawn(async move {
                let (h, _c) = exec::spawn(move || e, r, false);
                h.await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r.map_err(|f| f.message))
            });
        }
        let mut ok = 0;
        while let Some(res) = set.join_next().await {
            if matches!(res, Ok(Ok(_))) {
                ok += 1;
            }
        }
        ok
    });
    let mut prev = frame(cx).await?;
    let mut during = Vec::new();
    let mut f = 0usize;
    while !job.is_finished() || during.len() < 20 {
        last = target_line(f, lines, last);
        during.push(step(&view, cx, &handle, last, &mut prev).await?);
        f += 1;
        if f > 5000 {
            break;
        }
    }
    let ok = job.await.unwrap_or(0);
    during.sort_by(|a, b| a.total_cmp(b));
    eprintln!(
        "concurrent requests ok: {ok}/20, frames during: {}",
        during.len()
    );

    // 6. idle for 3 s (after a 2 s settle so scrollbar fades have finished).
    sleep(Duration::from_millis(2000)).await;
    let r0 = RENDERS.load(std::sync::atomic::Ordering::Relaxed);
    let c0 = sys::cpu_time();
    let w0 = Instant::now();
    sleep(Duration::from_secs(3)).await;
    let cpu = (sys::cpu_time() - c0).as_secs_f64();
    let idle = cpu / w0.elapsed().as_secs_f64() * 100.0;

    eprintln!(
        "renders during idle: {}",
        RENDERS.load(std::sync::atomic::Ordering::Relaxed) - r0
    );
    let binary_mb = std::env::current_exe()
        .ok()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| m.len() as f64 / (1024.0 * 1024.0))
        .unwrap_or(0.0);

    println!(
        "{{\"framework\":\"gpui\",\"startup_ms\":{},\"rss_mb_200_tabs\":{},\"load_50mb_ms\":{},\"rss_mb_50mb\":{},\"frame_p50_ms\":{},\"frame_p99_ms\":{},\"frame_max_ms\":{},\"frame_p99_ms_during_requests\":{},\"idle_cpu_pct\":{},\"binary_mb\":{}}}",
        round2(startup_ms),
        round2(rss_tabs),
        round2(load_ms),
        round2(rss_50),
        round2(pct(&sorted, 0.5)),
        round2(pct(&sorted, 0.99)),
        round2(sorted.last().copied().unwrap_or(0.0)),
        round2(pct(&during, 0.99)),
        round2(idle),
        round2(binary_mb),
    );
    std::process::exit(0);
}
