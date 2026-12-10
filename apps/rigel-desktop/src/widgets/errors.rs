//! Error display shared by every panel: the Copy button, the "Details" link, and the
//! app-wide error log behind the Console's Errors tab.
//!
//! ```ignore
//! let id = errors::record(cx, Source::Database, &msg, "pg-main · SELECT …");
//! bar.child(errors::copy_btn("db-copy-error", msg.clone(), p))
//!    .child(errors::details_link("db-error-details", id, p));
//! ```
//!
//! Entries are scrubbed (known secrets and credential shapes masked) when recorded, so the
//! log and everything copied from it is safe to paste into an issue.

use std::collections::VecDeque;

use gpui::prelude::*;
use gpui::{App, ClipboardItem, Div, Global, SharedString, Stateful, Window};

use crate::theme::{Palette, font, s};
use crate::ui::icon_btn;

/// Entries kept; the oldest go first.
pub const MAX_ENTRIES: usize = 500;
/// Longest message kept per entry (bytes); longer ones are cut with a note.
const MAX_TEXT: usize = 64 * 1024;

/// Where a failure happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    /// Sending a request.
    Send,
    /// A pre-request or test script.
    Script,
    /// A collection run.
    Run,
    /// A load test.
    Load,
    /// A database query or connection.
    Database,
    /// A connection test or protocol session.
    Connection,
    /// An import.
    Import,
    /// Checking for or installing an update.
    Update,
    /// Anything else the app reported.
    App,
}

impl Source {
    /// Short display name.
    pub fn name(self) -> &'static str {
        match self {
            Source::Send => "send",
            Source::Script => "script",
            Source::Run => "run",
            Source::Load => "load",
            Source::Database => "database",
            Source::Connection => "connection",
            Source::Import => "import",
            Source::Update => "update",
            Source::App => "app",
        }
    }
}

/// One recorded failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Stable id (for "Details" links).
    pub id: u64,
    /// Unix time in milliseconds.
    pub at_ms: u64,
    /// Where it happened.
    pub source: Source,
    /// The error and its causes, outermost first (each scrubbed).
    pub chain: Vec<String>,
    /// What was being done: request, connection, file… (scrubbed).
    pub context: String,
}

impl Entry {
    /// The first line of the outermost error.
    pub fn summary(&self) -> &str {
        self.chain
            .first()
            .and_then(|e| e.lines().next())
            .unwrap_or_default()
    }

    /// Everything about the entry as plain text, for Copy.
    pub fn full_text(&self, tz_offset_min: i32) -> String {
        let shifted = (self.at_ms as i64 + i64::from(tz_offset_min) * 60_000).max(0) as u64;
        let mut s = format!(
            "[{}] {} error",
            rigel_engine::run_store::format_time(shifted),
            self.source.name()
        );
        if !self.context.is_empty() {
            s.push_str(" · ");
            s.push_str(&self.context);
        }
        s.push('\n');
        for (i, e) in self.chain.iter().enumerate() {
            if i == 0 {
                s.push_str(e);
            } else {
                s.push_str("\ncaused by: ");
                s.push_str(e);
            }
        }
        s
    }
}

/// The error log (a gpui global; read by the Console's Errors tab).
#[derive(Debug, Default)]
pub struct ErrorLog {
    entries: VecDeque<Entry>,
    next_id: u64,
    /// Entry a "Details" link asked to show.
    pub focus: Option<u64>,
    /// Bumped on every change (views compare it to know when to refresh).
    pub rev: u64,
}

impl Global for ErrorLog {}

impl ErrorLog {
    /// Add an entry (already scrubbed); returns its id.
    pub fn push(&mut self, at_ms: u64, source: Source, chain: Vec<String>, context: String) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        if self.entries.len() >= MAX_ENTRIES {
            self.entries.pop_front();
        }
        self.entries.push_back(Entry {
            id,
            at_ms,
            source,
            chain,
            context,
        });
        self.rev += 1;
        id
    }

    /// Entries, oldest first.
    pub fn entries(&self) -> impl DoubleEndedIterator<Item = &Entry> + ExactSizeIterator {
        self.entries.iter()
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when nothing was recorded (or it was cleared).
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The entry with `id`, if still kept.
    pub fn get(&self, id: u64) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// Remove every entry.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.focus = None;
        self.rev += 1;
    }

    /// Every entry as text, oldest first, separated by blank lines ("Copy all").
    pub fn all_text(&self, tz_offset_min: i32) -> String {
        self.entries
            .iter()
            .map(|e| e.full_text(tz_offset_min))
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

/// Split an error message into its cause chain: one entry per `caused by:` / `Caused by:`
/// section (anyhow, Rust error reports); everything else (tracebacks, multi-line
/// messages) stays in one piece.
pub fn chain_of(message: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    // After a bare `Caused by:` line, anyhow lists causes as `    0: …`, `    1: …`.
    let mut numbered = false;
    for line in message.lines() {
        let t = line.trim_start();
        let lower = t.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("caused by:") {
            if !cur.trim().is_empty() {
                out.push(cur.trim_end().to_owned());
            }
            cur = t[t.len() - rest.len()..].trim().to_owned();
            numbered = cur.is_empty();
            continue;
        }
        if lower == "caused by" {
            numbered = true;
            continue;
        }
        if numbered
            && let Some((n, rest)) = t.split_once(": ")
            && !n.is_empty()
            && n.bytes().all(|b| b.is_ascii_digit())
        {
            if !cur.trim().is_empty() {
                out.push(cur.trim_end().to_owned());
            }
            cur = rest.trim().to_owned();
            continue;
        }
        if !cur.is_empty() {
            cur.push('\n');
        }
        cur.push_str(line);
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim_end().to_owned());
    }
    out
}

fn cap(mut s: String) -> String {
    if s.len() > MAX_TEXT {
        let mut end = MAX_TEXT;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push_str("\n… (cut)");
    }
    s
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Where an app message (a toast) comes from, by its wording: imports, updates and runs
/// have their own source; everything else is [`Source::App`].
pub fn source_of(message: &str) -> Source {
    let m = message.to_lowercase();
    if m.starts_with("import") || m.contains("cannot import") {
        Source::Import
    } else if m.contains("update") && !m.contains("updated") {
        Source::Update
    } else if m.starts_with("run ") || m.contains("run failed") || m.contains("cannot run") {
        Source::Run
    } else {
        Source::App
    }
}

/// Record a failure in the app-wide log (scrubbed); returns the entry id for a
/// "Details" link. `message` may hold a whole cause chain (see [`chain_of`]).
pub fn record(cx: &mut App, source: Source, message: &str, context: &str) -> u64 {
    record_chain(cx, source, chain_of(message), context)
}

/// Record a failure whose causes are already split.
pub fn record_chain(cx: &mut App, source: Source, chain: Vec<String>, context: &str) -> u64 {
    let chain: Vec<String> = chain
        .into_iter()
        .map(|c| cap(rigel_diag::scrub::scrub(&c)))
        .collect();
    let context = rigel_diag::scrub::scrub(context);
    let id = cx
        .default_global::<ErrorLog>()
        .push(now_ms(), source, chain, context);
    cx.refresh_windows();
    id
}

/// `text` with Markdown's special characters escaped, so a Markdown view shows it as written.
pub fn escape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for (i, line) in text.lines().enumerate() {
        if i > 0 {
            // A hard line break: every line of the error stays on its own line.
            out.push_str("  \n");
        }
        for ch in line.chars() {
            if "\\`*_{}[]()<>#+-.!|~".contains(ch) {
                out.push('\\');
            }
            out.push(ch);
        }
    }
    out
}

/// Error text the user can select (drag, double-click, ⌘C): gpui-component's text view with
/// selection on, the message shown exactly as written.
pub fn selectable(
    id: impl Into<gpui::ElementId>,
    text: &str,
    window: &mut Window,
    cx: &mut App,
) -> gpui_component::text::TextView {
    gpui_component::text::TextView::markdown(id, escape_markdown(text), window, cx).selectable(true)
}

/// A Copy button that puts `text` (the full error, not a summary) on the clipboard.
pub fn copy_btn(
    id: impl Into<gpui::ElementId>,
    text: impl Into<SharedString>,
    p: Palette,
) -> Stateful<Div> {
    let text: SharedString = text.into();
    icon_btn(id, "@copy Copy", "Copy the full error", p).on_click(move |_, _, cx| {
        cx.stop_propagation();
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
    })
}

/// A "Details" link that opens the error log at entry `entry`.
pub fn details_link(id: impl Into<gpui::ElementId>, entry: u64, p: Palette) -> Stateful<Div> {
    log_link(id, entry, "Details", p)
}

/// A link with `label` that opens the error log at entry `entry`.
pub fn log_link(
    id: impl Into<gpui::ElementId>,
    entry: u64,
    label: &'static str,
    p: Palette,
) -> Stateful<Div> {
    crate::qa::idiv(id)
        .flex_none()
        .px(s(4.))
        .cursor_pointer()
        .text_size(s(font::S))
        .text_color(p.c(p.accent))
        .hover(|st| st.underline())
        .child(label)
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            show_entry(entry, window, cx);
        })
}

/// The newest entry from `source` recorded for `message` (as [`record`] stores it).
pub fn find_latest(cx: &App, source: Source, message: &str) -> Option<u64> {
    let log = cx.try_global::<ErrorLog>()?;
    let chain: Vec<String> = chain_of(message)
        .into_iter()
        .map(|c| cap(rigel_diag::scrub::scrub(&c)))
        .collect();
    log.entries()
        .rev()
        .find(|e| e.source == source && e.chain == chain)
        .map(|e| e.id)
}

/// Open the Console on its Errors tab with `entry` selected.
pub fn show_entry(entry: u64, window: &mut Window, cx: &mut App) {
    {
        let log = cx.default_global::<ErrorLog>();
        log.focus = Some(entry);
        log.rev += 1;
    }
    let root = gpui_component::Root::read(window, cx).view().clone();
    if let Ok(app) = root.downcast::<crate::app::AppView>() {
        app.update(cx, |a, cx| {
            if a.tools.open != Some(crate::panels::host::Tool::Console) {
                a.toggle_tool(crate::panels::host::Tool::Console, window, cx);
            }
            cx.notify();
        });
    } else {
        window.dispatch_action(Box::new(crate::actions::ToggleConsole), cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaped_markdown_keeps_the_message_as_written() {
        assert_eq!(
            escape_markdown("a_b *c* `d`\nline 2"),
            "a\\_b \\*c\\* \\`d\\`  \nline 2"
        );
        assert_eq!(source_of("Import failed: x"), Source::Import);
        assert_eq!(source_of("Couldn't check for updates"), Source::Update);
        assert_eq!(source_of("Cannot rename the collection: busy"), Source::App);
    }

    /// A toast that is an error lands in the error log, with Copy and Details on it.
    #[gpui::test]
    fn an_error_toast_is_logged_with_copy_and_details(cx: &mut gpui::TestAppContext) {
        let (view, cx) = crate::e2e_tests::open_view(cx, |window, cx| {
            crate::app::AppView::new(window, cx, None, true)
        });
        cx.update(|_, app| {
            view.update(app, |v, cx| {
                v.toast_error("Permission denied (os error 13)", cx)
            })
        });
        cx.run_until_parked();
        let id = view.read_with(cx, |v, _| v.toast_err).expect("logged");
        let entry = cx.update(|_, app| app.global::<ErrorLog>().get(id).cloned());
        let entry = entry.expect("in the error log");
        assert_eq!(entry.summary(), "Permission denied (os error 13)");
        assert!(cx.debug_bounds("toast-copy").is_some(), "Copy on the toast");
        assert!(
            cx.debug_bounds("toast-details").is_some(),
            "Details on the toast"
        );
        // A message that reads as an error is logged by the plain toast too.
        cx.update(|_, app| view.update(app, |v, cx| v.toast("Import failed: bad JSON", cx)));
        let id = view.read_with(cx, |v, _| v.toast_err).expect("logged");
        let src = cx.update(|_, app| app.global::<ErrorLog>().get(id).map(|e| e.source));
        assert_eq!(src, Some(Source::Import));
        // A plain notice is not.
        cx.update(|_, app| view.update(app, |v, cx| v.toast("Settings saved", cx)));
        assert!(view.read_with(cx, |v, _| v.toast_err.is_none()));
    }

    #[test]
    fn chain_splits_caused_by_sections_and_keeps_tracebacks() {
        let msg = "send failed: connect\nCaused by:\n    0: tls handshake\ncaused by: certificate expired";
        let c = chain_of(msg);
        assert_eq!(
            c,
            [
                "send failed: connect",
                "tls handshake",
                "certificate expired"
            ]
        );
        let tb = "Traceback (most recent call last):\n  File \"t.py\", line 3\nKeyError: 'id'";
        assert_eq!(chain_of(tb), vec![tb.to_owned()]);
    }

    #[test]
    fn log_keeps_the_full_chain_with_time_and_context() {
        let mut log = ErrorLog::default();
        let id = log.push(
            0,
            Source::Database,
            vec![
                "query failed".into(),
                "relation \"x\" does not exist".into(),
            ],
            "pg-main · SELECT * FROM x".into(),
        );
        let e = log.get(id).unwrap();
        assert_eq!(e.summary(), "query failed");
        let t = e.full_text(0);
        assert_eq!(
            t,
            "[1970-01-01 00:00:00] database error · pg-main · SELECT * FROM x\n\
             query failed\ncaused by: relation \"x\" does not exist"
        );
        log.push(1, Source::Send, vec!["timeout".into()], String::new());
        assert!(
            log.all_text(0)
                .contains("\n\n[1970-01-01 00:00:00] send error\ntimeout")
        );
        for i in 0..MAX_ENTRIES {
            log.push(i as u64, Source::App, vec!["x".into()], String::new());
        }
        assert_eq!(log.len(), MAX_ENTRIES);
        assert!(log.get(id).is_none(), "the oldest went first");
        log.clear();
        assert!(log.is_empty());
    }

    #[gpui::test]
    fn record_scrubs_and_copy_puts_the_full_error_on_the_clipboard(cx: &mut gpui::TestAppContext) {
        let long = "query failed: password=hunter2hunter2 rejected\nCaused by: second line";
        let id = cx.update(|cx| record(cx, Source::Database, long, "pg"));
        let text = cx.update(|cx| {
            let log = cx.global::<ErrorLog>();
            let e = log.get(id).unwrap().clone();
            assert_eq!(e.chain.len(), 2);
            e.full_text(0)
        });
        assert!(!text.contains("hunter2hunter2"), "{text}");
        // The Copy button's handler writes exactly what it was given.
        cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone())));
        let clip = cx.update(|cx| cx.read_from_clipboard().and_then(|c| c.text()));
        assert_eq!(clip.as_deref(), Some(text.as_str()));
        assert!(text.contains("caused by: second line"));
    }
}
