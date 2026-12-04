//! A small, local, rotating log of warnings and errors (`<dir>/rigel.log`).
//!
//! Nothing is ever sent anywhere: the log only feeds the "last lines" of a
//! problem report the user previews first. Every line is scrubbed before it
//! is written, so secrets never reach the disk through it.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The current log file name.
pub const LOG_FILE: &str = "rigel.log";
/// The previous log file (one generation is kept).
pub const OLD_LOG_FILE: &str = "rigel.log.1";
/// Size at which the log rotates.
pub const MAX_BYTES: u64 = 256 * 1024;
/// Longest single line kept (longer messages are cut).
const MAX_LINE: usize = 2_000;

static DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);

/// Severity of a log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Something unexpected that the app recovered from.
    Warn,
    /// An error the user saw.
    Error,
}

impl Level {
    fn tag(self) -> &'static str {
        match self {
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }
}

/// Start logging into `dir` (created if missing). Later calls switch directories.
pub fn init(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    if let Ok(mut d) = DIR.lock() {
        *d = Some(dir.to_owned());
    }
}

/// The directory the log writes to, once [`init`] ran.
pub fn dir() -> Option<PathBuf> {
    DIR.lock().ok().and_then(|d| d.clone())
}

/// Log a warning.
pub fn warn(msg: &str) {
    if let Some(d) = dir() {
        append(&d, Level::Warn, msg);
    }
}

/// Log an error and remember it as the last error the user saw.
pub fn error(msg: &str) {
    let clean = crate::scrub::scrub(msg);
    if let Ok(mut l) = LAST_ERROR.lock() {
        *l = Some(clean);
    }
    if let Some(d) = dir() {
        append(&d, Level::Error, msg);
    }
}

/// The last error passed to [`error`] in this process (already scrubbed).
pub fn last_error() -> Option<String> {
    LAST_ERROR.lock().ok().and_then(|l| l.clone())
}

/// Append one scrubbed line to `<dir>/rigel.log`, rotating it past [`MAX_BYTES`].
pub fn append(dir: &Path, level: Level, msg: &str) {
    let mut text = crate::scrub::scrub(msg).replace(['\r', '\n'], " ");
    if text.len() > MAX_LINE {
        let mut cut = MAX_LINE;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push('…');
    }
    let line = format!("{} {} {}\n", crate::utc_now(), level.tag(), text);
    let path = dir.join(LOG_FILE);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() + line.len() as u64 > MAX_BYTES) {
        let _ = std::fs::rename(&path, dir.join(OLD_LOG_FILE));
    }
    let _ = std::fs::create_dir_all(dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = f.write_all(line.as_bytes());
    }
}

/// The last `n` lines of the log (reaching into the rotated file when needed).
pub fn tail(dir: &Path, n: usize) -> Vec<String> {
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap_or_default();
    let cur = read(LOG_FILE);
    let mut lines: Vec<&str> = cur.lines().collect();
    let old;
    if lines.len() < n {
        old = read(OLD_LOG_FILE);
        let mut prev: Vec<&str> = old.lines().collect();
        prev.extend(lines);
        lines = prev;
    }
    let start = lines.len().saturating_sub(n);
    lines[start..].iter().map(|s| (*s).to_owned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_scrubbed_and_tail_reads_the_end() {
        let d = tempfile::tempdir().unwrap();
        for i in 0..60 {
            append(d.path(), Level::Warn, &format!("line {i}"));
        }
        append(
            d.path(),
            Level::Error,
            "send failed: https://api.x.io/a?token=abc\nAuthorization: Bearer abcdefgh",
        );
        let t = tail(d.path(), 50);
        assert_eq!(t.len(), 50);
        let last = t.last().unwrap();
        assert!(last.contains(" ERROR send failed: https://api.x.io/a?[REDACTED]"));
        assert!(!last.contains("abcdefgh") && !last.contains("token=abc"));
        assert!(t[0].ends_with("WARN line 11"), "{}", t[0]);
    }

    #[test]
    fn the_log_rotates_and_tail_spans_both_files() {
        let d = tempfile::tempdir().unwrap();
        let big = "x".repeat(1_900);
        let mut n = 0;
        while !d.path().join(OLD_LOG_FILE).exists() {
            append(d.path(), Level::Warn, &format!("{n} {big}"));
            n += 1;
        }
        append(d.path(), Level::Warn, "fresh");
        let cur = std::fs::metadata(d.path().join(LOG_FILE)).unwrap().len();
        assert!(cur < MAX_BYTES);
        let t = tail(d.path(), 5);
        assert_eq!(t.len(), 5);
        assert!(t[4].ends_with("WARN fresh"));
    }
}
