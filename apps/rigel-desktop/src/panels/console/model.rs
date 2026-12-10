//! Console view-model: script log lines plus request/response lines, with
//! level filter, search, clear and copy. Pure logic, unit tested.

use rigel_script::ConsoleLine;

/// Maximum lines kept; the oldest are dropped first.
pub const MAX_LINES: usize = 5_000;

/// Severity or kind of a console entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Level {
    /// Request/response traffic lines.
    Net,
    /// `console.debug`.
    Debug,
    /// `console.log`.
    Log,
    /// `console.info`.
    Info,
    /// `console.warn`.
    Warn,
    /// `console.error` and transport errors.
    Error,
}

impl Level {
    /// Every level, in filter-bar order.
    pub const ALL: [Level; 6] = [
        Level::Net,
        Level::Debug,
        Level::Log,
        Level::Info,
        Level::Warn,
        Level::Error,
    ];

    /// Map a script level string; unknown levels count as `Log`.
    pub fn from_script(s: &str) -> Level {
        match s.to_ascii_lowercase().as_str() {
            "debug" | "trace" => Level::Debug,
            "info" => Level::Info,
            "warn" | "warning" => Level::Warn,
            "error" => Level::Error,
            _ => Level::Log,
        }
    }

    /// Short display name.
    pub fn name(self) -> &'static str {
        match self {
            Level::Net => "net",
            Level::Debug => "debug",
            Level::Log => "log",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }

    fn bit(self) -> u8 {
        1 << (self as u8)
    }
}

/// One console entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Severity or kind.
    pub level: Level,
    /// Text of the line.
    pub text: String,
}

/// The console buffer and its filter.
#[derive(Debug)]
pub struct Console {
    entries: Vec<Entry>,
    /// Bitmask of visible levels.
    shown: u8,
    /// Case-insensitive substring filter.
    pub search: String,
}

impl Default for Console {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            shown: Level::ALL.iter().fold(0, |m, l| m | l.bit()),
            search: String::new(),
        }
    }
}

impl Console {
    /// An empty console showing every level.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of buffered lines (before filtering).
    #[allow(dead_code)] // used by tests
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when nothing is buffered.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Append one entry, dropping the oldest beyond [`MAX_LINES`].
    pub fn push(&mut self, level: Level, text: impl Into<String>) {
        if self.entries.len() >= MAX_LINES {
            let drop = self.entries.len() + 1 - MAX_LINES;
            self.entries.drain(..drop);
        }
        self.entries.push(Entry {
            level,
            text: text.into(),
        });
    }

    /// Append script console lines.
    pub fn push_script(&mut self, lines: &[ConsoleLine]) {
        for l in lines {
            self.push(Level::from_script(&l.level), l.message.clone());
        }
    }

    /// A request about to be sent.
    pub fn push_request(&mut self, method: &str, url: &str) {
        self.push(Level::Net, format!("--> {method} {url}"));
    }

    /// The most recent request line (`GET https://…`), if any.
    pub fn last_request(&self) -> Option<String> {
        self.entries
            .iter()
            .rev()
            .find_map(|e| e.text.strip_prefix("--> ").map(str::to_owned))
    }

    /// A response received.
    pub fn push_response(&mut self, status: u16, status_text: &str, time_ms: u64, size: u64) {
        let level = if status >= 500 {
            Level::Error
        } else if status >= 400 {
            Level::Warn
        } else {
            Level::Net
        };
        self.push(
            level,
            format!("<-- {status} {status_text} ({time_ms} ms, {size} B)").replace("  ", " "),
        );
    }

    /// A transport error (no response).
    pub fn push_error(&mut self, msg: &str) {
        self.push(Level::Error, format!("x   {msg}"));
    }

    /// Replace the buffer with the console of one finished send: the request
    /// line, the script lines, then the response or error line.
    #[allow(dead_code)] // used by tests
    pub fn set_script_lines(&mut self, lines: &[ConsoleLine]) {
        self.entries.clear();
        self.push_script(lines);
    }

    /// Remove every line.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Whether `level` is visible.
    pub fn is_shown(&self, level: Level) -> bool {
        self.shown & level.bit() != 0
    }

    /// Toggle visibility of one level.
    pub fn toggle(&mut self, level: Level) {
        self.shown ^= level.bit();
    }

    /// Indices of entries that pass the level and search filters.
    pub fn visible_indices(&self) -> Vec<usize> {
        let q = self.search.to_lowercase();
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| self.is_shown(e.level))
            .filter(|(_, e)| q.is_empty() || e.text.to_lowercase().contains(&q))
            .map(|(i, _)| i)
            .collect()
    }

    /// The entry at buffer index `i`.
    pub fn entry(&self, i: usize) -> Option<&Entry> {
        self.entries.get(i)
    }

    /// Entries that pass the level and search filters.
    pub fn visible(&self) -> Vec<&Entry> {
        self.visible_indices()
            .into_iter()
            .filter_map(|i| self.entries.get(i))
            .collect()
    }

    /// The visible lines as plain text, one per line, for the clipboard.
    pub fn copy_text(&self) -> String {
        let mut out = String::new();
        for e in self.visible() {
            if e.level != Level::Net {
                out.push('[');
                out.push_str(e.level.name());
                out.push_str("] ");
            }
            out.push_str(&e.text);
            out.push('\n');
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(level: &str, msg: &str) -> ConsoleLine {
        ConsoleLine {
            level: level.into(),
            message: msg.into(),
            source: None,
        }
    }

    #[test]
    fn level_mapping() {
        assert_eq!(Level::from_script("WARN"), Level::Warn);
        assert_eq!(Level::from_script("trace"), Level::Debug);
        assert_eq!(Level::from_script("whatever"), Level::Log);
    }

    #[test]
    fn filter_by_level_and_search() {
        let mut c = Console::new();
        c.push_request("GET", "http://x/a");
        c.push_script(&[
            line("log", "hello"),
            line("warn", "careful"),
            line("error", "boom"),
        ]);
        c.push_response(404, "Not Found", 12, 3);
        assert_eq!(c.visible().len(), 5);

        c.toggle(Level::Net);
        assert!(!c.is_shown(Level::Net));
        assert_eq!(c.visible().len(), 4, "404 is a warn line, not net");

        c.search = "CARE".into();
        assert_eq!(c.visible().len(), 1);
        assert_eq!(c.visible()[0].level, Level::Warn);

        c.search.clear();
        c.toggle(Level::Net);
        assert_eq!(c.visible().len(), 5);
    }

    #[test]
    fn response_levels() {
        let mut c = Console::new();
        c.push_response(200, "OK", 1, 2);
        c.push_response(503, "", 1, 2);
        let v = c.visible();
        assert_eq!(v[0].level, Level::Net);
        assert_eq!(v[1].level, Level::Error);
        assert_eq!(v[1].text, "<-- 503 (1 ms, 2 B)");
    }

    #[test]
    fn clear_and_copy() {
        let mut c = Console::new();
        c.push_request("POST", "http://x");
        c.push_script(&[line("info", "i")]);
        assert_eq!(c.copy_text(), "--> POST http://x\n[info] i\n");
        c.toggle(Level::Net);
        assert_eq!(c.copy_text(), "[info] i\n");
        c.clear();
        assert!(c.is_empty());
        assert_eq!(c.copy_text(), "");
    }

    #[test]
    fn set_script_lines_replaces() {
        let mut c = Console::new();
        c.push_error("old");
        c.set_script_lines(&[line("log", "new")]);
        assert_eq!(c.len(), 1);
        assert_eq!(c.visible()[0].text, "new");
    }

    #[test]
    fn buffer_is_bounded() {
        let mut c = Console::new();
        for i in 0..MAX_LINES + 10 {
            c.push(Level::Log, i.to_string());
        }
        assert_eq!(c.len(), MAX_LINES);
        assert_eq!(c.visible()[0].text, "10");
    }
}
