//! `--smoke-test`: the release smoke test, run by CI on every OS (and by a
//! person after installing). Opens the real window on the offline demo
//! collection, sends one request to the in-process demo API server, checks the
//! response arrived, prints one JSON line and exits.
//!
//! ```text
//! rigel-desktop --smoke-test [--smoke-out=FILE] [--smoke-hold-ms=N]
//! ```
//!
//! Exit codes: 0 ok, 1 the request failed, 3 timed out (60 s), 101 a panic
//! anywhere. `--smoke-out` also writes the JSON line to FILE (CI waits for it
//! before taking a screenshot); `--smoke-hold-ms` keeps the window open that
//! long after success so the screenshot shows the response.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use gpui::{AsyncWindowContext, WeakEntity};

use crate::app::{AppView, STARTUP_MS};
use crate::exec::{RespState, runtime};

/// The whole run must finish within this.
pub const TIMEOUT: Duration = Duration::from_secs(60);
/// The demo request that is sent.
pub const REQUEST: &str = "users/list-users.req.toml";

/// What the run is waiting for, so a timeout names the stage that never finished:
/// 0 the window's first frame, 1 the demo workspace, 2 the response.
static STAGE: AtomicU8 = AtomicU8::new(0);

fn stage_name() -> &'static str {
    match STAGE.load(Ordering::Relaxed) {
        0 => "timeout waiting for the first frame to be presented",
        1 => "timeout waiting for the demo workspace to load",
        _ => "timeout waiting for the response",
    }
}

/// Smoke-test options from the command line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Opts {
    /// Also write the result line here.
    pub out: Option<PathBuf>,
    /// Keep the window open this long after success.
    pub hold: Duration,
}

impl Opts {
    /// `Some` when `--smoke-test` is among `args`.
    pub fn parse(args: &[String]) -> Option<Self> {
        if !args.iter().any(|a| a == "--smoke-test") {
            return None;
        }
        let mut o = Opts::default();
        for a in args {
            if let Some(p) = a.strip_prefix("--smoke-out=") {
                o.out = Some(PathBuf::from(p));
            } else if let Some(ms) = a.strip_prefix("--smoke-hold-ms=") {
                o.hold = Duration::from_millis(ms.parse().unwrap_or(0));
            }
        }
        Some(o)
    }
}

/// What a response state means for the smoke test: `None` while waiting.
pub fn verdict(state: &RespState) -> Option<Result<u16, String>> {
    match state {
        RespState::Idle | RespState::Loading => None,
        RespState::Error(e) => Some(Err(e.clone())),
        RespState::Done(r) => Some(status_verdict(r.status)),
    }
}

/// A 2xx or 3xx status passes.
pub fn status_verdict(status: u16) -> Result<u16, String> {
    if (200..400).contains(&status) {
        Ok(status)
    } else {
        Err(format!("unexpected status {status}"))
    }
}

/// The JSON result line.
pub fn result_line(result: &Result<u16, String>, startup_ms: f64, elapsed: Duration) -> String {
    let os = std::env::consts::OS;
    let ms = elapsed.as_millis();
    match result {
        Ok(status) => format!(
            "{{\"smoke\":\"ok\",\"os\":\"{os}\",\"status\":{status},\"startup_ms\":{startup_ms:.0},\"elapsed_ms\":{ms}}}"
        ),
        Err(e) => format!(
            "{{\"smoke\":\"fail\",\"os\":\"{os}\",\"error\":{},\"elapsed_ms\":{ms}}}",
            serde_json::Value::String(e.clone())
        ),
    }
}

/// Exit non-zero on any panic (after the crash reporter has written its file),
/// and on timeout. Call before the window opens.
pub fn arm(opts: &Opts) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        prev(info);
        eprintln!("smoke: panic: {info}");
        std::process::exit(101);
    }));
    let out = opts.out.clone();
    std::thread::spawn(move || {
        std::thread::sleep(TIMEOUT);
        let line = result_line(&Err(stage_name().into()), 0.0, TIMEOUT);
        finish(&line, out.as_ref());
        std::process::exit(3);
    });
}

fn finish(line: &str, out: Option<&PathBuf>) {
    println!("{line}");
    if let Some(p) = out {
        let _ = std::fs::write(p, format!("{line}\n"));
    }
}

async fn sleep(d: Duration) {
    let _ = runtime()
        .spawn(async move { tokio::time::sleep(d).await })
        .await;
}

/// Drive the window: wait for the demo workspace, send, wait for the response.
pub async fn run(view: WeakEntity<AppView>, opts: Opts, cx: &mut AsyncWindowContext) {
    let t0 = Instant::now();
    let result = drive(&view, cx).await;
    let startup = STARTUP_MS.get().copied().unwrap_or(0.0);
    let line = result_line(&result, startup, t0.elapsed());
    finish(&line, opts.out.as_ref());
    if result.is_ok() && !opts.hold.is_zero() {
        sleep(opts.hold).await;
    }
    std::process::exit(if result.is_ok() { 0 } else { 1 });
}

async fn drive(view: &WeakEntity<AppView>, cx: &mut AsyncWindowContext) -> Result<u16, String> {
    // First frame presented and the demo collection loaded.
    loop {
        let (ws, frame) = view
            .update(cx, |this, _| {
                (this.ws.is_some(), STARTUP_MS.get().is_some())
            })
            .map_err(|_| "the window closed".to_owned())?;
        STAGE.store(if frame { 1 } else { 0 }, Ordering::Relaxed);
        if ws && frame {
            STAGE.store(2, Ordering::Relaxed);
            break;
        }
        sleep(Duration::from_millis(30)).await;
    }
    view.update_in(cx, |this, window, cx| {
        this.set_env(Some(0), cx);
        this.open_request(REQUEST, window, cx);
        this.send(window, cx);
    })
    .map_err(|_| "the window closed".to_owned())?;
    loop {
        let v = view
            .update(cx, |this, cx| {
                this.active_live()
                    .and_then(|l| verdict(l.resp.read(cx).state()))
            })
            .map_err(|_| "the window closed".to_owned())?;
        if let Some(v) = v {
            return v;
        }
        sleep(Duration::from_millis(30)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn options_parse() {
        assert_eq!(Opts::parse(&args(&["--demo"])), None);
        assert_eq!(Opts::parse(&args(&["--smoke-test"])), Some(Opts::default()));
        let o = Opts::parse(&args(&[
            "--smoke-test",
            "--smoke-out=C:\\tmp\\r.json",
            "--smoke-hold-ms=1500",
        ]))
        .unwrap();
        assert_eq!(o.out, Some(PathBuf::from("C:\\tmp\\r.json")));
        assert_eq!(o.hold, Duration::from_millis(1500));
    }

    #[test]
    fn verdicts() {
        assert_eq!(verdict(&RespState::Idle), None);
        assert_eq!(verdict(&RespState::Loading), None);
        assert_eq!(
            verdict(&RespState::Error("refused".into())),
            Some(Err("refused".into()))
        );
        assert_eq!(status_verdict(200), Ok(200));
        assert_eq!(status_verdict(304), Ok(304));
        assert!(status_verdict(500).is_err());
        assert!(status_verdict(404).is_err());
    }

    #[test]
    fn result_lines_are_json() {
        let ok = result_line(&Ok(200), 812.4, Duration::from_millis(1500));
        let v: serde_json::Value = serde_json::from_str(&ok).unwrap();
        assert_eq!(v["smoke"], "ok");
        assert_eq!(v["status"], 200);
        let bad = result_line(&Err("a \"quoted\" error".into()), 0.0, TIMEOUT);
        let v: serde_json::Value = serde_json::from_str(&bad).unwrap();
        assert_eq!(v["smoke"], "fail");
        assert_eq!(v["error"], "a \"quoted\" error");
    }
}
