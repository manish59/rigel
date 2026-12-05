//! Crash capture: a panic hook that writes a scrubbed report to
//! `<dir>/crash-<millis>-<pid>.json` and then runs the default hook.
//!
//! Reports stay on disk until the user reports or dismisses them; at most
//! [`KEEP`] are kept. Nothing is sent: the app only offers to open the report
//! dialog on the next launch.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Most crash reports kept on disk.
pub const KEEP: usize = 5;
/// Longest backtrace kept (bytes).
const MAX_BACKTRACE: usize = 12 * 1024;
const PREFIX: &str = "crash-";

/// One captured crash (every text field is scrubbed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashReport {
    /// Which program crashed (`rigel-desktop`, `rigel`).
    pub app: String,
    /// App version.
    pub version: String,
    /// Git commit of the build.
    pub commit: String,
    /// When (UTC, RFC 3339).
    pub time: String,
    /// The panic message.
    pub message: String,
    /// `file:line:column` of the panic.
    pub location: Option<String>,
    /// Name of the panicking thread.
    pub thread: Option<String>,
    /// Backtrace, when one could be captured.
    pub backtrace: Option<String>,
    /// The user reported or dismissed it.
    #[serde(default)]
    pub handled: bool,
}

impl CrashReport {
    /// A short title for an issue: `Crash: <first line of the message>`.
    pub fn title(&self) -> String {
        let first = self.message.lines().next().unwrap_or("panic");
        let mut t: String = first.chars().take(80).collect();
        if first.chars().count() > 80 {
            t.push('…');
        }
        format!("Crash: {t}")
    }

    /// Plain-text block for the diagnostics section.
    pub fn to_text(&self) -> String {
        let mut s = format!(
            "Crash ({app} {v}, {time})\nMessage: {m}\n",
            app = self.app,
            v = self.version,
            time = self.time,
            m = self.message
        );
        if let Some(l) = &self.location {
            s.push_str(&format!("Location: {l}\n"));
        }
        if let Some(t) = &self.thread {
            s.push_str(&format!("Thread: {t}\n"));
        }
        if let Some(b) = &self.backtrace {
            s.push_str("Backtrace:\n");
            s.push_str(b.trim_end());
            s.push('\n');
        }
        s
    }
}

/// Build a scrubbed report from panic details.
pub fn report(
    app: &str,
    message: &str,
    location: Option<String>,
    thread: Option<&str>,
    backtrace: Option<String>,
) -> CrashReport {
    let scrub = crate::scrub::scrub;
    // A stripped release build has no symbols: such a trace says nothing.
    let backtrace = backtrace.filter(|b| b.contains("::")).map(|b| {
        let mut b = scrub(&b);
        if b.len() > MAX_BACKTRACE {
            let mut cut = MAX_BACKTRACE;
            while !b.is_char_boundary(cut) {
                cut -= 1;
            }
            b.truncate(cut);
            b.push_str("\n… (truncated)");
        }
        b
    });
    CrashReport {
        app: app.to_owned(),
        version: crate::VERSION.to_owned(),
        commit: crate::COMMIT.to_owned(),
        time: crate::utc_now(),
        message: scrub(message),
        location: location.map(|l| scrub(&l)),
        thread: thread.map(scrub),
        backtrace,
        handled: false,
    }
}

/// Write a report into `dir` and drop the oldest beyond [`KEEP`].
pub fn write(dir: &Path, r: &CrashReport) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = dir.join(format!("{PREFIX}{ms:015}-{}.json", std::process::id()));
    let json = serde_json::to_vec_pretty(r).map_err(std::io::Error::other)?;
    std::fs::write(&path, json)?;
    rotate(dir, KEEP);
    Ok(path)
}

/// Report files in `dir`, oldest first (names sort by time).
pub fn list(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with(PREFIX) && n.ends_with(".json"))
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// Keep only the newest `keep` reports.
pub fn rotate(dir: &Path, keep: usize) {
    let all = list(dir);
    let extra = all.len().saturating_sub(keep);
    for p in &all[..extra] {
        let _ = std::fs::remove_file(p);
    }
}

/// Read one report.
pub fn read(path: &Path) -> Option<CrashReport> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The newest report the user has not reported or dismissed yet.
pub fn pending(dir: &Path) -> Option<(PathBuf, CrashReport)> {
    list(dir)
        .into_iter()
        .rev()
        .find_map(|p| read(&p).filter(|r| !r.handled).map(|r| (p, r)))
}

/// The newest unhandled report of `app` written by this very build (same version
/// and commit). After an update, crashes of the old build are not offered again:
/// they may already be fixed, and the report would name the wrong version.
pub fn pending_from_this_build(dir: &Path, app: &str) -> Option<(PathBuf, CrashReport)> {
    list(dir).into_iter().rev().find_map(|p| {
        read(&p)
            .filter(|r| {
                !r.handled
                    && r.app == app
                    && r.version == crate::VERSION
                    && r.commit == crate::COMMIT
            })
            .map(|r| (p, r))
    })
}

/// Mark a report as reported or dismissed so it is not offered again.
pub fn mark_handled(path: &Path) -> std::io::Result<()> {
    let mut r = read(path).ok_or_else(|| std::io::Error::other("unreadable crash report"))?;
    r.handled = true;
    let json = serde_json::to_vec_pretty(&r).map_err(std::io::Error::other)?;
    std::fs::write(path, json)
}

fn payload_text(info: &std::panic::PanicHookInfo<'_>) -> String {
    let p = info.payload();
    p.downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic with a non-text payload".into())
}

/// Install the panic hook: write a crash report to `dir`, log it, then run the
/// previous (default) hook so the usual message and exit behaviour are kept.
pub fn install(dir: PathBuf, app: &'static str) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = payload_text(info);
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
        let bt = std::backtrace::Backtrace::force_capture();
        let backtrace = matches!(bt.status(), std::backtrace::BacktraceStatus::Captured)
            .then(|| bt.to_string());
        let thread = std::thread::current();
        let r = report(app, &message, location, thread.name(), backtrace);
        crate::log::error(&format!("panic: {}", r.message));
        let _ = write(&dir, &r);
        prev(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(msg: &str) -> CrashReport {
        report(
            "rigel-desktop",
            msg,
            Some("src/app.rs:10:5".into()),
            Some("main"),
            Some("0: std::panicking\n1: rigel::boom".into()),
        )
    }

    #[test]
    fn symbol_less_backtraces_are_dropped() {
        let r = report(
            "r",
            "m",
            None,
            None,
            Some("0: __mh_execute_header\n1: <unknown>".into()),
        );
        assert_eq!(r.backtrace, None);
        assert!(sample("x").backtrace.unwrap().contains("rigel::boom"));
    }

    #[test]
    fn rotation_keeps_the_newest_five() {
        let d = tempfile::tempdir().unwrap();
        for i in 0..8 {
            write(d.path(), &sample(&format!("boom {i}"))).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        let all = list(d.path());
        assert_eq!(all.len(), KEEP);
        let msgs: Vec<String> = all.iter().map(|p| read(p).unwrap().message).collect();
        assert_eq!(msgs, ["boom 3", "boom 4", "boom 5", "boom 6", "boom 7"]);
    }

    #[test]
    fn pending_is_the_newest_unhandled_report() {
        let d = tempfile::tempdir().unwrap();
        assert!(pending(d.path()).is_none());
        let a = write(d.path(), &sample("first")).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(3));
        let b = write(d.path(), &sample("second")).unwrap();
        assert_eq!(pending(d.path()).unwrap().1.message, "second");
        mark_handled(&b).unwrap();
        assert_eq!(pending(d.path()).unwrap().0, a);
        mark_handled(&a).unwrap();
        assert!(pending(d.path()).is_none());
    }

    #[test]
    fn only_crashes_of_this_build_and_app_are_offered() {
        let d = tempfile::tempdir().unwrap();
        let mut old = sample("old build");
        old.version = "0.0.1-old".into();
        write(d.path(), &old).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(3));
        let mut cli = sample("cli");
        cli.app = "rigel".into();
        write(d.path(), &cli).unwrap();
        assert!(pending_from_this_build(d.path(), "rigel-desktop").is_none());
        std::thread::sleep(std::time::Duration::from_millis(3));
        let mut other_commit = sample("other commit");
        other_commit.commit = "ffffffffff".into();
        write(d.path(), &other_commit).unwrap();
        assert!(pending_from_this_build(d.path(), "rigel-desktop").is_none());
        std::thread::sleep(std::time::Duration::from_millis(3));
        write(d.path(), &sample("this build")).unwrap();
        let (_, r) = pending_from_this_build(d.path(), "rigel-desktop").unwrap();
        assert_eq!(r.message, "this build");
        // The old reports are kept for "Report a problem".
        assert_eq!(list(d.path()).len(), 4);
    }

    #[test]
    fn reports_are_scrubbed() {
        let r =
            sample("request to https://u:p@h.io/x?key=ghp_aB3dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW3xY5");
        assert!(!r.message.contains("ghp_"), "{}", r.message);
        assert!(!r.message.contains("u:p@"), "{}", r.message);
        assert_eq!(r.title(), format!("Crash: {}", r.message));
        assert!(r.to_text().contains("Location: src/app.rs:10:5"));
    }

    #[test]
    fn the_hook_writes_a_report_and_keeps_the_default_behaviour() {
        let d = tempfile::tempdir().unwrap();
        install(d.path().to_owned(), "rigel-test");
        let res = std::thread::Builder::new()
            .name("crasher".into())
            .spawn(|| panic!("deliberate test panic"))
            .unwrap()
            .join();
        let _ = std::panic::take_hook();
        assert!(res.is_err(), "the panic still unwinds");
        let (_, r) = pending(d.path()).expect("a crash report");
        assert_eq!(r.message, "deliberate test panic");
        assert_eq!(r.thread.as_deref(), Some("crasher"));
        assert!(r.location.unwrap().contains("crash.rs"));
    }
}
