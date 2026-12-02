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
    /// Appearance.
    pub theme: ThemeMode,
    /// Allow file parts outside the collection folder (engine opt-in).
    pub allow_outside_files: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            editor_px: 13.0,
            ui_scale: 1.0,
            split_vertical: true,
            sidebar_w: 272.0,
            split_ratio: 0.45,
            recent: Vec::new(),
            theme: ThemeMode::System,
            allow_outside_files: false,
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
    directories::ProjectDirs::from("dev", "rigel", "Rigel")
        .map(|d| d.config_dir().to_owned())
        .unwrap_or_else(|| std::env::temp_dir().join("rigel-config"))
}

/// Where settings live.
pub fn settings_path() -> PathBuf {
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

/// Case-insensitive subsequence match; returns a score (lower is better) or
/// `None`. Consecutive and prefix matches score best.
pub fn fuzzy(query: &str, hay: &str) -> Option<u32> {
    if query.is_empty() {
        return Some(0);
    }
    let hay_l: Vec<char> = hay.to_lowercase().chars().collect();
    let mut score = 0u32;
    let mut at = 0usize;
    let mut last: Option<usize> = None;
    for qc in query.to_lowercase().chars() {
        if qc.is_whitespace() {
            continue;
        }
        let i = (at..hay_l.len()).find(|&i| hay_l[i] == qc)?;
        score += match last {
            Some(l) if i == l + 1 => 0,
            Some(_) => 3,
            None => i as u32,
        };
        last = Some(i);
        at = i + 1;
    }
    Some(score)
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
        assert!(fuzzy("new", "New request") < fuzzy("nrq", "New request"));
        assert_eq!(fuzzy("", "x"), Some(0));
    }

    #[test]
    fn short_method_handles_non_ascii() {
        assert_eq!(short_method("ABCDE\u{d6}"), "ABCDE\u{d6}");
        assert_eq!(short_method("ABCDEF\u{d6}\u{d6}"), "ABCDEF");
        assert_eq!(short_method("ABCD\u{d6}\u{d6}\u{d6}"), "ABCD\u{d6}\u{d6}");
        assert_eq!(short_method("DELETE"), "DEL");
    }
}
