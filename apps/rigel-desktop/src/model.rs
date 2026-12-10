//! The thin view-model. Everything here is UI-framework free except the
//! `Draft` entity, so it can be swapped for `rigel-app-core::state` later.
//!
//! * [`Settings`]: persisted zoom/layout/recent workspaces.
//! * URL <-> params sync ([`compose_url`], [`apply_url_text`]).
//! * Variable scanning ([`var_segments`]) for `{{var}}` highlighting.
//! * Tab ordering helpers and fuzzy matching.
//! * [`Draft`]: the editable request of one tab, shared by all panels.

use std::path::{Path, PathBuf};

use gpui::{Context, EventEmitter};
use rigel_model::{KeyValue, Request};
use serde::{Deserialize, Serialize};

// ---- settings --------------------------------------------------------------

/// Smallest and largest editor font size.
pub const EDITOR_PX_RANGE: (f32, f32) = (9.0, 28.0);
/// Smallest and largest UI scale.
pub const UI_SCALE_RANGE: (f32, f32) = (0.8, 1.6);

/// Appearance choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    /// Follow the operating system.
    #[default]
    System,
    /// Always light.
    Light,
    /// Always dark.
    Dark,
}

impl ThemeMode {
    /// The next mode in the System, Light, Dark cycle.
    pub fn next(self) -> Self {
        match self {
            ThemeMode::System => ThemeMode::Light,
            ThemeMode::Light => ThemeMode::Dark,
            ThemeMode::Dark => ThemeMode::System,
        }
    }

    /// Resolve to dark/light given the OS appearance.
    pub fn is_dark(self, system_dark: bool) -> bool {
        match self {
            ThemeMode::System => system_dark,
            ThemeMode::Light => false,
            ThemeMode::Dark => true,
        }
    }
}

/// Persisted user settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Editor and response viewer font size in px.
    pub editor_px: f32,
    /// UI scale factor.
    pub ui_scale: f32,
    /// Request/response split is vertical (response below) when true.
    pub split_vertical: bool,
    /// Sidebar width in px.
    pub sidebar_w: f32,
    /// Request pane share of the split, 0.2..0.8.
    pub split_ratio: f32,
    /// Recently opened collection folders, newest first.
    pub recent: Vec<PathBuf>,
    /// Recently opened project roots, newest first (welcome screen, ADR 0033).
    pub recent_projects: Vec<PathBuf>,
    /// Appearance.
    pub theme: ThemeMode,
    /// What picking a file outside the project does (ask, copy, use in place).
    pub outside_files: OutsideFiles,
    /// Update preferences (channel, automatic check and download, last check).
    pub updates: rigel_update::UserSettings,
    /// The project open at quit; it opens again at startup (`coll_tabs.rs`).
    pub open_project: Option<PathBuf>,
    /// What is remembered per project (hidden top-level folders, the last current one),
    /// newest first (`ws_view.rs`).
    pub projects: Vec<WorkspacePref>,
    /// Language of new scripts (Settings > Scripting); existing scripts keep theirs.
    pub default_script_lang: rigel_model::ScriptLang,
    /// The main window's last bounds (restored, clamped to the screen, at startup).
    pub window: Option<crate::window_size::WinRect>,
    /// The display (its stable id) the main window was on; the bounds are relative to it.
    pub window_display: Option<String>,
    /// The main window was maximized when it closed.
    pub window_maximized: bool,
    /// Each tool window's last size in px (before UI scale), by window title.
    pub tool_sizes: std::collections::BTreeMap<String, (f32, f32)>,
    /// When edited requests are written to their files (Settings > Requests).
    pub autosave: AutosaveMode,
}

/// When an edited request is written to its file without pressing Save.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AutosaveMode {
    /// A couple of seconds after the last edit.
    #[default]
    Pause,
    /// When the tab loses focus, the window deactivates or the app quits.
    Switch,
    /// Only on Save / Save all (edits stay as drafts meanwhile).
    Off,
}

/// What picking a file outside the collection does (Rigel settings, BUG-011).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutsideFiles {
    /// Ask each time: copy it in, or use it from where it is.
    #[default]
    Ask,
    /// Copy it into the collection's `files/` folder.
    Copy,
    /// Use it from where it is (allowed for this user on this computer only).
    InPlace,
}

/// What is remembered about one project.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspacePref {
    /// The project root (canonical spelling).
    pub path: PathBuf,
    /// Top-level folders hidden from its tree (their files stay).
    pub hidden: Vec<PathBuf>,
    /// The top-level folder that was current last.
    pub last_active: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            editor_px: 13.0,
            ui_scale: 1.0,
            split_vertical: true,
            sidebar_w: 272.0,
            split_ratio: 0.55,
            recent: Vec::new(),
            recent_projects: Vec::new(),
            theme: ThemeMode::System,
            outside_files: OutsideFiles::Ask,
            updates: rigel_update::UserSettings::default(),
            open_project: None,
            projects: Vec::new(),
            default_script_lang: rigel_model::ScriptLang::Python,
            window: None,
            window_display: None,
            window_maximized: false,
            tool_sizes: Default::default(),
            autosave: AutosaveMode::Pause,
        }
    }
}

impl Settings {
    /// Clamp every field into its valid range (after loading or editing).
    pub fn sanitize(&mut self) {
        let fin = |v: f32, d: f32| if v.is_finite() { v } else { d };
        self.editor_px = fin(self.editor_px, 13.0).clamp(EDITOR_PX_RANGE.0, EDITOR_PX_RANGE.1);
        self.ui_scale = fin(self.ui_scale, 1.0).clamp(UI_SCALE_RANGE.0, UI_SCALE_RANGE.1);
        self.sidebar_w = fin(self.sidebar_w, 272.0).clamp(180.0, 560.0);
        self.split_ratio = fin(self.split_ratio, 0.45).clamp(0.2, 0.8);
        self.recent.truncate(10);
        self.recent_projects.truncate(10);
        self.projects.truncate(32);
        if self
            .window
            .is_some_and(|w| ![w.x, w.y, w.w, w.h].iter().all(|v| v.is_finite()))
        {
            self.window = None;
        }
        self.tool_sizes
            .retain(|_, (w, h)| w.is_finite() && h.is_finite() && *w > 0.0 && *h >= 0.0);
        while self.tool_sizes.len() > 40 {
            self.tool_sizes.pop_last();
        }
    }

    /// Zoom the editor font by `steps` (`0` resets).
    pub fn zoom_editor(&mut self, steps: i32) {
        self.editor_px = if steps == 0 {
            13.0
        } else {
            self.editor_px + steps as f32
        };
        self.sanitize();
    }

    /// Scale the UI by `steps` of 10% (`0` resets).
    pub fn zoom_ui(&mut self, steps: i32) {
        self.ui_scale = if steps == 0 {
            1.0
        } else {
            ((self.ui_scale + steps as f32 * 0.1) * 100.0).round() / 100.0
        };
        self.sanitize();
    }

    /// Editor zoom as a percentage of the default size.
    pub fn editor_percent(&self) -> u32 {
        (self.editor_px / 13.0 * 100.0).round() as u32
    }

    /// Remember `path` as the most recent workspace.
    pub fn push_recent(&mut self, path: &Path) {
        self.recent.retain(|p| p != path);
        self.recent.insert(0, path.to_owned());
        self.recent.truncate(10);
    }

    /// Remember the project at `root` as the most recent one.
    pub fn push_recent_project(&mut self, root: &Path) {
        self.recent_projects.retain(|p| p != root);
        self.recent_projects.insert(0, root.to_owned());
        self.recent_projects.truncate(10);
    }

    /// Load from `path`; any problem yields defaults.
    pub fn load(path: &Path) -> Self {
        let mut s: Settings = std::fs::read_to_string(path)
            .ok()
            .and_then(|t| toml::from_str(&t).ok())
            .unwrap_or_default();
        s.sanitize();
        s
    }

    /// Save to `path` (best effort).
    pub fn save(&self, path: &Path) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = toml::to_string_pretty(self) {
            let _ = std::fs::write(path, text);
        }
    }
}

/// `~/.config/rigel` (or the platform equivalent).
pub fn config_dir() -> PathBuf {
    crate::paths::config_dir()
}

/// Where settings live.
pub fn settings_path() -> PathBuf {
    if cfg!(test) {
        // `cargo test` runs tests on threads of one process: a settings file per
        // thread keeps their recents and open collection tabs apart.
        let id: String = format!("{:?}", std::thread::current().id())
            .chars()
            .filter(char::is_ascii_digit)
            .collect();
        return config_dir().join(format!("settings-{id}.toml"));
    }
    config_dir().join("settings.toml")
}

// ---- URL <-> params ----------------------------------------------------------

/// Compose what the URL bar shows: base URL plus the enabled params.
pub fn compose_url(base: &str, params: &[KeyValue]) -> String {
    let mut out = base.to_owned();
    let mut first = true;
    for p in params.iter().filter(|p| p.enabled) {
        out.push(if first { '?' } else { '&' });
        first = false;
        out.push_str(&p.key);
        if !p.value.is_empty() {
            out.push('=');
            out.push_str(&p.value);
        }
    }
    out
}

/// Apply text typed into the URL bar: updates `url` and `params`. Disabled
/// params are kept (after the enabled ones) so toggling never loses data.
pub fn apply_url_text(req: &mut Request, text: &str) {
    let text = text.split('#').next().unwrap_or("");
    let (base, query) = match text.split_once('?') {
        Some((b, q)) => (b, q),
        None => (text, ""),
    };
    let old: Vec<KeyValue> = req.params.iter().filter(|p| !p.enabled).cloned().collect();
    let mut params: Vec<KeyValue> = query
        .split('&')
        .filter(|s| !s.is_empty())
        .map(|pair| match pair.split_once('=') {
            Some((k, v)) => KeyValue::new(k, v),
            None => KeyValue::new(pair, ""),
        })
        .collect();
    params.extend(old);
    req.url = base.to_owned();
    req.params = params;
}

// ---- variables --------------------------------------------------------------

/// A piece of text, either literal or a `{{variable}}` reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    /// Plain text.
    Text(std::ops::Range<usize>),
    /// A `{{name}}` reference (range covers the braces); the name is trimmed.
    Var(std::ops::Range<usize>, String),
}

/// Split `s` into literal and `{{var}}` segments.
pub fn var_segments(s: &str) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut at = 0;
    let mut pos = 0;
    while let Some(i) = s[pos..].find("{{") {
        let start = pos + i;
        let Some(j) = s[start + 2..].find("}}") else {
            break;
        };
        let end = start + 2 + j + 2;
        if start > at {
            out.push(Segment::Text(at..start));
        }
        out.push(Segment::Var(
            start..end,
            s[start + 2..end - 2].trim().to_owned(),
        ));
        at = end;
        pos = end;
    }
    if at < s.len() {
        out.push(Segment::Text(at..s.len()));
    }
    out
}

// ---- tabs -----------------------------------------------------------------

/// Index a pinned tab should be inserted at (after the existing pinned ones).
pub fn pin_boundary(pinned: &[bool]) -> usize {
    pinned.iter().take_while(|p| **p).count()
}

/// Move element `from` to position `to` (both indexes into `v`).
pub fn move_item<T>(v: &mut Vec<T>, from: usize, to: usize) {
    if from >= v.len() || to >= v.len() || from == to {
        return;
    }
    let it = v.remove(from);
    v.insert(to, it);
}

/// Case-insensitive match; returns a score (lower is better) or `None`.
/// Ranking: prefix of the text, then prefix of a word, then a contiguous
/// substring, and only then a subsequence with at most one gap (so "env" does
/// not match "Zoom in (editor and viewer)").
pub fn fuzzy(query: &str, hay: &str) -> Option<u32> {
    match fuzzy_ascii(query.as_bytes(), hay.as_bytes()) {
        Some(score) => score,
        None => fuzzy_any(query, hay),
    }
}

/// [`fuzzy`] for any text (allocates).
fn fuzzy_any(query: &str, hay: &str) -> Option<u32> {
    let q: String = query
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if q.is_empty() {
        return Some(0);
    }
    let h = hay.to_lowercase();
    if h.starts_with(&q) {
        return Some(0);
    }
    let word_start = h
        .char_indices()
        .filter(|(i, c)| {
            *i > 0
                && h[..*i]
                    .chars()
                    .next_back()
                    .is_some_and(|p| !p.is_alphanumeric())
                && c.is_alphanumeric()
        })
        .map(|(i, _)| i)
        .find(|&i| h[i..].starts_with(&q));
    if let Some(i) = word_start {
        return Some(10 + i as u32);
    }
    if let Some(i) = h.find(&q) {
        return Some(40 + i as u32);
    }
    let hay_l: Vec<char> = h.chars().collect();
    let mut gaps = 0u32;
    let mut at = 0usize;
    let mut last: Option<usize> = None;
    let mut first = 0usize;
    for qc in q.chars() {
        if qc.is_whitespace() {
            continue;
        }
        let i = (at..hay_l.len()).find(|&i| hay_l[i] == qc)?;
        match last {
            Some(l) if i == l + 1 => {}
            Some(_) => gaps += 1,
            None => first = i,
        }
        last = Some(i);
        at = i + 1;
    }
    (gaps <= 1).then_some(100 + gaps * 20 + first as u32)
}

/// [`fuzzy`] without allocating, for ASCII text and an already normalized
/// query (no leading, trailing or repeated whitespace; only spaces). The
/// sidebar filter calls `fuzzy` for every request on each keystroke. `None`
/// means "not applicable here", not "no match".
fn fuzzy_ascii(q: &[u8], h: &[u8]) -> Option<Option<u32>> {
    let normalized = q.first().is_some_and(|b| *b != b' ')
        && q.last().is_some_and(|b| *b != b' ')
        && q.windows(2).all(|w| w != b"  ")
        && q.iter()
            .all(|b| b.is_ascii() && (*b == b' ' || !b.is_ascii_whitespace()));
    if !normalized || !h.is_ascii() {
        return None;
    }
    let at = |i: usize| h.len() >= i + q.len() && h[i..i + q.len()].eq_ignore_ascii_case(q);
    if at(0) {
        return Some(Some(0));
    }
    if let Some(i) = (1..h.len())
        .find(|&i| !h[i - 1].is_ascii_alphanumeric() && h[i].is_ascii_alphanumeric() && at(i))
    {
        return Some(Some(10 + i as u32));
    }
    if let Some(i) = (1..h.len()).find(|&i| at(i)) {
        return Some(Some(40 + i as u32));
    }
    let mut gaps = 0u32;
    let mut from = 0usize;
    let mut last: Option<usize> = None;
    let mut first = 0usize;
    for qc in q.iter().filter(|b| **b != b' ') {
        let Some(off) = h[from.min(h.len())..]
            .iter()
            .position(|b| b.eq_ignore_ascii_case(qc))
        else {
            return Some(None);
        };
        let i = from + off;
        match last {
            Some(l) if i == l + 1 => {}
            Some(_) => gaps += 1,
            None => first = i,
        }
        last = Some(i);
        from = i + 1;
    }
    Some((gaps <= 1).then_some(100 + gaps * 20 + first as u32))
}

/// Format a byte count for humans.
pub fn human_size(b: u64) -> String {
    match b {
        0..=1023 => format!("{b} B"),
        1024..=1_048_575 => format!("{:.1} KB", b as f64 / 1024.0),
        _ => format!("{:.1} MB", b as f64 / 1_048_576.0),
    }
}

/// Short method label for badges.
pub fn short_method(m: &str) -> &str {
    match m {
        "DELETE" => "DEL",
        "OPTIONS" => "OPT",
        "PATCH" => "PATCH",
        "HEAD" => "HEAD",
        o if o.len() > 6 => o.char_indices().nth(6).map_or(o, |(i, _)| &o[..i]),
        o => o,
    }
}

/// `1 row`, `2 rows`: a count with its noun in the right number.
pub fn count_noun(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

// ---- tab bookkeeping ---------------------------------------------------------

/// Rewrite a tab's collection path after `from` (a request or folder) moved
/// to `to`. `None` when the tab is unaffected.
pub fn remap_path(src: &str, from: &str, to: &str) -> Option<String> {
    if src == from {
        return Some(to.to_owned());
    }
    let rest = src.strip_prefix(from)?.strip_prefix('/')?;
    Some(format!("{to}/{rest}"))
}

/// Which of the `removed` index paths really are gone: a request that merely
/// fails to parse (mid-edit in an external editor) still exists on disk and
/// must not turn its tab into a scratch.
pub fn confirmed_removed(root: &Path, removed: Vec<String>) -> Vec<String> {
    removed
        .into_iter()
        .filter(|p| !root.join(p).exists())
        .collect()
}

/// Directory file parts resolve against. Without a collection this is an
/// empty private directory, never the process working directory (which is `/`
/// when launched from Finder).
pub fn base_dir_for(root: Option<&Path>, cache_dir: &Path) -> PathBuf {
    match root {
        Some(r) => r.to_owned(),
        None => cache_dir.join("no-workspace"),
    }
}

/// Split a "Save as" entry (`folder/sub/name`) into folder names and the
/// request name. `None` for an empty name or a path that tries to escape.
pub fn split_save_as(text: &str) -> Option<(Vec<String>, String)> {
    if text.contains('\\') {
        return None;
    }
    let mut parts: Vec<String> = text
        .split('/')
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty())
        .collect();
    if parts.iter().any(|p| p == ".." || p == ".") {
        return None;
    }
    let name = parts.pop()?;
    Some((parts, name))
}

/// The in-flight request of one tab. Every send gets a generation so a stale
/// completion (or cancel) can never touch a newer send.
pub struct Inflight<C> {
    generation: u64,
    cancel: Option<C>,
}

impl<C> Default for Inflight<C> {
    fn default() -> Self {
        Self {
            generation: 0,
            cancel: None,
        }
    }
}

impl<C> Inflight<C> {
    /// Start a send; returns its generation.
    pub fn begin(&mut self, cancel: C) -> u64 {
        self.generation += 1;
        self.cancel = Some(cancel);
        self.generation
    }

    /// A send is running.
    pub fn is_active(&self) -> bool {
        self.cancel.is_some()
    }

    /// Cancel the running send (its completion becomes stale).
    pub fn cancel(&mut self) -> Option<C> {
        self.generation += 1;
        self.cancel.take()
    }

    /// A send completed. `true` when it is still the current one (and clears it).
    pub fn finish(&mut self, generation: u64) -> bool {
        if generation != self.generation {
            return false;
        }
        self.cancel = None;
        true
    }
}

// ---- draft ----------------------------------------------------------------

/// Events a [`Draft`] emits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftEvent {
    /// Params, headers, body... changed; the tab is dirty.
    Edited,
    /// A panel changed the params: the URL bar must re-read.
    UrlChanged,
    /// The URL bar changed the params: the Params panel must re-read.
    ParamsChanged,
}

/// The editable request of one tab. Panels share it as `Entity<Draft>`.
pub struct Draft {
    /// The request being edited.
    pub request: Request,
    /// Differs from what is on disk.
    pub dirty: bool,
}

impl EventEmitter<DraftEvent> for Draft {}

impl Draft {
    /// Wrap a request.
    pub fn new(request: Request, dirty: bool) -> Self {
        Self { request, dirty }
    }

    /// The text shown in the URL bar.
    pub fn url_text(&self) -> String {
        compose_url(&self.request.url, &self.request.params)
    }

    /// The user typed into the URL bar.
    pub fn set_url_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if text == self.url_text() {
            return;
        }
        apply_url_text(&mut self.request, text);
        self.dirty = true;
        cx.emit(DraftEvent::ParamsChanged);
        cx.emit(DraftEvent::Edited);
        cx.notify();
    }

    /// Replace the params (panel edit); the URL bar follows.
    pub fn set_params(&mut self, params: Vec<KeyValue>, cx: &mut Context<Self>) {
        self.request.params = params;
        self.dirty = true;
        cx.emit(DraftEvent::UrlChanged);
        cx.emit(DraftEvent::Edited);
        cx.notify();
    }

    /// Change the method.
    pub fn set_method(&mut self, m: String, cx: &mut Context<Self>) {
        self.request.method = m;
        self.dirty = true;
        cx.emit(DraftEvent::Edited);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remap_follows_moved_requests_and_folders() {
        assert_eq!(
            remap_path("a/r.toml", "a/r.toml", "b/r.toml").unwrap(),
            "b/r.toml"
        );
        assert_eq!(
            remap_path("a/x/r.toml", "a/x", "b/x").unwrap(),
            "b/x/r.toml"
        );
        assert_eq!(remap_path("a/xy/r.toml", "a/x", "b/x"), None);
        assert_eq!(remap_path("c.toml", "a", "b"), None);
    }

    #[test]
    fn settings_keep_projects_and_drop_the_old_view_choice() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        std::fs::write(
            &path,
            "editor_px = 14.0\nopen_project = \"/w/shop\"\n\n[[projects]]\npath = \"/w/shop\"\nview = \"collection\"\n",
        )
        .unwrap();
        let s = Settings::load(&path);
        assert_eq!(s.editor_px, 14.0, "the rest of the file still loads");
        assert_eq!(s.projects.len(), 1);
        assert_eq!(s.projects[0].path, Path::new("/w/shop"));
        assert_eq!(s.open_project.as_deref(), Some(Path::new("/w/shop")));
        s.save(&path);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("view"), "{text}");
        assert_eq!(Settings::load(&path).projects, s.projects);
    }

    #[test]
    fn parse_errors_are_not_deletions() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("broken.toml"), "not = [valid").unwrap();
        let gone = confirmed_removed(
            dir.path(),
            vec!["broken.toml".into(), "deleted.toml".into()],
        );
        assert_eq!(gone, vec!["deleted.toml".to_owned()]);
    }

    #[test]
    fn save_as_splits_folder_and_name() {
        assert_eq!(
            split_save_as(" users / admin /Get user "),
            Some((vec!["users".into(), "admin".into()], "Get user".into()))
        );
        assert_eq!(
            split_save_as("Just a name"),
            Some((vec![], "Just a name".into()))
        );
        assert_eq!(split_save_as("../evil"), None);
        assert_eq!(split_save_as("a\\b"), None);
        assert_eq!(split_save_as("  / "), None);
    }

    #[test]
    fn no_workspace_never_resolves_against_cwd() {
        let cache = Path::new("/cache");
        let b = base_dir_for(None, cache);
        assert_ne!(b, Path::new("."));
        assert!(b.starts_with(cache));
        assert_eq!(base_dir_for(Some(Path::new("/w")), cache), Path::new("/w"));
    }

    #[test]
    fn stale_completion_never_clears_a_newer_send() {
        let mut f: Inflight<u8> = Inflight::default();
        let first = f.begin(1);
        assert!(f.cancel().is_some());
        let second = f.begin(2);
        // The first send's completion arrives late.
        assert!(!f.finish(first));
        assert!(f.is_active(), "second send still in flight");
        assert!(f.finish(second));
        assert!(!f.is_active());
    }

    #[test]
    fn url_roundtrip() {
        let mut r = Request::new("x", "GET", "");
        apply_url_text(&mut r, "https://a.io/p?x=1&y=two&z");
        assert_eq!(r.url, "https://a.io/p");
        assert_eq!(r.params.len(), 3);
        assert_eq!(r.params[2], KeyValue::new("z", ""));
        assert_eq!(compose_url(&r.url, &r.params), "https://a.io/p?x=1&y=two&z");
    }

    #[test]
    fn disabled_params_survive_url_edits() {
        let mut r = Request::new("x", "GET", "");
        apply_url_text(&mut r, "/a?x=1&y=2");
        r.params[0].enabled = false;
        assert_eq!(compose_url(&r.url, &r.params), "/a?y=2");
        apply_url_text(&mut r, "/a?y=3");
        assert_eq!(r.params.len(), 2);
        assert!(!r.params[1].enabled && r.params[1].key == "x");
        assert_eq!(compose_url(&r.url, &r.params), "/a?y=3");
    }

    #[test]
    fn fragment_and_variables_in_urls() {
        let mut r = Request::new("x", "GET", "");
        apply_url_text(&mut r, "{{base_url}}/u?id={{id}}#frag");
        assert_eq!(r.url, "{{base_url}}/u");
        assert_eq!(r.params[0].value, "{{id}}");
    }

    #[test]
    fn segments() {
        let s = var_segments("{{a}}/x/{{ b }}?q=1{{");
        assert_eq!(
            s,
            vec![
                Segment::Var(0..5, "a".into()),
                Segment::Text(5..8),
                Segment::Var(8..15, "b".into()),
                Segment::Text(15..21),
            ]
        );
        assert!(var_segments("").is_empty());
    }

    #[test]
    fn zoom_persists_and_clamps() {
        let mut s = Settings::default();
        s.zoom_editor(30);
        assert_eq!(s.editor_px, EDITOR_PX_RANGE.1);
        s.zoom_editor(0);
        assert_eq!(s.editor_px, 13.0);
        s.zoom_ui(-10);
        assert_eq!(s.ui_scale, UI_SCALE_RANGE.0);
        s.zoom_ui(2);
        s.push_recent(Path::new("/a"));
        s.push_recent(Path::new("/b"));
        s.push_recent(Path::new("/a"));
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.toml");
        s.save(&p);
        let back = Settings::load(&p);
        assert_eq!(back, s);
        assert_eq!(back.recent[0], PathBuf::from("/a"));
        assert_eq!(
            Settings::load(&dir.path().join("none")),
            Settings::default()
        );
    }

    #[test]
    fn theme_mode_cycles_and_persists() {
        assert_eq!(ThemeMode::System.next().next().next(), ThemeMode::System);
        assert!(ThemeMode::System.is_dark(true) && !ThemeMode::Light.is_dark(true));
        assert!(ThemeMode::Dark.is_dark(false));
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.toml");
        let s = Settings {
            theme: ThemeMode::Dark,
            ..Settings::default()
        };
        s.save(&p);
        assert_eq!(Settings::load(&p).theme, ThemeMode::Dark);
    }

    #[test]
    fn corrupt_settings_fall_back() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.toml");
        std::fs::write(&p, "editor_px = 'abc'").unwrap();
        assert_eq!(Settings::load(&p), Settings::default());
        std::fs::write(&p, "editor_px = 1000.0\nui_scale = 0.0").unwrap();
        let s = Settings::load(&p);
        assert_eq!(s.editor_px, EDITOR_PX_RANGE.1);
        assert_eq!(s.ui_scale, UI_SCALE_RANGE.0);
    }

    #[test]
    fn tabs_and_fuzzy() {
        assert_eq!(pin_boundary(&[true, true, false, true]), 2);
        let mut v = vec![1, 2, 3, 4];
        move_item(&mut v, 0, 2);
        assert_eq!(v, [2, 3, 1, 4]);
        move_item(&mut v, 9, 0);
        assert_eq!(v, [2, 3, 1, 4]);
        assert!(fuzzy("nr", "New request").is_some());
        assert!(fuzzy("zzz", "New request").is_none());
        assert!(fuzzy("new", "New request") < fuzzy("rq", "New request"));
        // Word starts rank before weak subsequences, which are dropped.
        assert!(
            fuzzy("env", "Switch environment") < fuzzy("sw", "Switch environment").map(|x| x + 50)
        );
        assert!(fuzzy("env", "Zoom in (editor and viewer)").is_none());
        assert_eq!(fuzzy("req", "New request"), Some(14));
        assert_eq!(fuzzy("", "x"), Some(0));
    }

    #[test]
    fn counts_use_the_singular_for_one() {
        assert_eq!(count_noun(1, "row", "rows"), "1 row");
        assert_eq!(count_noun(0, "row", "rows"), "0 rows");
        assert_eq!(count_noun(12, "row", "rows"), "12 rows");
    }

    #[test]
    fn ascii_fuzzy_agrees_with_the_general_path() {
        let hays = [
            "New request",
            "Get User #1 (admin)",
            "customer invoice payment refund",
            "{{base}}/api/v2/refund/4?page=1",
            "POST",
            "a-b_c d",
            "",
        ];
        let queries = [
            "n", "nr", "req", "user", "inv pay", "cust", "refund/4", "post", "zz", "a d", "ab",
            "pg", "Get", "  get ", "a\tb", "api  v2",
        ];
        for h in hays {
            for q in queries {
                assert_eq!(fuzzy(q, h), fuzzy_any(q, h), "{q:?} in {h:?}");
            }
        }
    }

    #[test]
    fn short_method_handles_non_ascii() {
        assert_eq!(short_method("ABCDE\u{d6}"), "ABCDE\u{d6}");
        assert_eq!(short_method("ABCDEF\u{d6}\u{d6}"), "ABCDEF");
        assert_eq!(short_method("ABCD\u{d6}\u{d6}\u{d6}"), "ABCD\u{d6}\u{d6}");
        assert_eq!(short_method("DELETE"), "DEL");
    }
}
