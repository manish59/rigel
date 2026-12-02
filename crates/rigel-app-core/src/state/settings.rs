//! Zoom and application settings. Serialized as TOML; unknown keys (at the
//! top level and inside each section) survive a load/save round trip.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Editor font zoom steps in percent (50-300).
pub const EDITOR_ZOOM_STEPS: &[u16] = &[50, 60, 70, 80, 90, 100, 110, 125, 150, 175, 200, 250, 300];
/// UI scale steps in percent (75-200).
pub const UI_SCALE_STEPS: &[u16] = &[75, 90, 100, 110, 125, 150, 175, 200];

fn step(steps: &[u16], cur: u16, dir: i32) -> u16 {
    // Index of the nearest step, then move.
    let nearest = steps
        .iter()
        .enumerate()
        .min_by_key(|(_, s)| (i32::from(**s) - i32::from(cur)).abs())
        .map(|(i, _)| i)
        .unwrap_or(0);
    let next = (nearest as i32 + dir).clamp(0, steps.len() as i32 - 1);
    steps[next as usize]
}

fn snap(steps: &[u16], v: u16) -> u16 {
    step(steps, v, 0)
}

/// Editor font zoom and UI scale, kept separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Zoom {
    /// Editor font zoom percent.
    #[serde(default = "d100")]
    pub editor_percent: u16,
    /// Whole-UI scale percent.
    #[serde(default = "d100")]
    pub ui_percent: u16,
}

fn d100() -> u16 {
    100
}

impl Default for Zoom {
    fn default() -> Self {
        Self {
            editor_percent: 100,
            ui_percent: 100,
        }
    }
}

impl Zoom {
    /// Next editor zoom step (clamped at 300%).
    pub fn editor_in(&mut self) {
        self.editor_percent = step(EDITOR_ZOOM_STEPS, self.editor_percent, 1);
    }
    /// Previous editor zoom step (clamped at 50%).
    pub fn editor_out(&mut self) {
        self.editor_percent = step(EDITOR_ZOOM_STEPS, self.editor_percent, -1);
    }
    /// Editor zoom back to 100%.
    pub fn editor_reset(&mut self) {
        self.editor_percent = 100;
    }
    /// Next UI scale step (clamped at 200%).
    pub fn ui_in(&mut self) {
        self.ui_percent = step(UI_SCALE_STEPS, self.ui_percent, 1);
    }
    /// Previous UI scale step (clamped at 75%).
    pub fn ui_out(&mut self) {
        self.ui_percent = step(UI_SCALE_STEPS, self.ui_percent, -1);
    }
    /// UI scale back to 100%.
    pub fn ui_reset(&mut self) {
        self.ui_percent = 100;
    }
    /// Snap both values onto valid steps (used after loading).
    pub fn normalize(&mut self) {
        self.editor_percent = snap(EDITOR_ZOOM_STEPS, self.editor_percent);
        self.ui_percent = snap(UI_SCALE_STEPS, self.ui_percent);
    }
    /// Editor font size in points after zoom.
    pub fn editor_font_px(&self, base_size: f32) -> f32 {
        base_size * f32::from(self.editor_percent) / 100.0
    }
    /// UI scale as a factor (1.0 = 100%).
    pub fn ui_factor(&self) -> f32 {
        f32::from(self.ui_percent) / 100.0
    }
}

/// Indentation used by the editor and Beautify.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Indent {
    /// Two spaces.
    #[default]
    Spaces2,
    /// Four spaces.
    Spaces4,
    /// A tab character.
    Tab,
}

/// Color theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    /// Follow the OS.
    #[default]
    System,
    /// Light.
    Light,
    /// Dark.
    Dark,
}

/// Editor settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditorSettings {
    /// Font family name.
    #[serde(default = "default_family")]
    pub font_family: String,
    /// Base font size in points (before zoom).
    #[serde(default = "default_font_size")]
    pub font_size: f32,
    /// Indentation.
    #[serde(default)]
    pub indent: Indent,
    /// Wrap long lines.
    #[serde(default)]
    pub word_wrap: bool,
    #[serde(flatten)]
    extra: BTreeMap<String, toml::Value>,
}

fn default_family() -> String {
    "monospace".to_owned()
}
fn default_font_size() -> f32 {
    13.0
}

impl Default for EditorSettings {
    fn default() -> Self {
        Self {
            font_family: default_family(),
            font_size: default_font_size(),
            indent: Indent::default(),
            word_wrap: false,
            extra: BTreeMap::new(),
        }
    }
}

/// Appearance settings.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct AppearanceSettings {
    /// Light, dark or system.
    #[serde(default)]
    pub theme: Theme,
    /// High-contrast variant of the chosen theme.
    #[serde(default)]
    pub high_contrast: bool,
    #[serde(flatten)]
    extra: BTreeMap<String, toml::Value>,
}

/// Network defaults for requests.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetworkSettings {
    /// Proxy URL, e.g. `http://proxy:8080`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
    /// Comma-separated hosts that bypass the proxy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_proxy: Option<String>,
    /// Verify TLS certificates.
    #[serde(default = "yes")]
    pub verify_tls: bool,
    /// Follow redirects.
    #[serde(default = "yes")]
    pub follow_redirects: bool,
    /// Default request timeout in milliseconds (0 = none).
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
    #[serde(flatten)]
    extra: BTreeMap<String, toml::Value>,
}

fn yes() -> bool {
    true
}
fn default_timeout() -> u64 {
    30_000
}

impl Default for NetworkSettings {
    fn default() -> Self {
        Self {
            proxy: None,
            no_proxy: None,
            verify_tls: true,
            follow_redirects: true,
            timeout_ms: default_timeout(),
            extra: BTreeMap::new(),
        }
    }
}

/// Failure to read settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsError(pub String);

impl std::fmt::Display for SettingsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid settings: {}", self.0)
    }
}

impl std::error::Error for SettingsError {}

/// All user settings.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Settings {
    /// Editor font zoom and UI scale.
    #[serde(default)]
    pub zoom: Zoom,
    /// Editor font, indent.
    #[serde(default)]
    pub editor: EditorSettings,
    /// Theme.
    #[serde(default)]
    pub appearance: AppearanceSettings,
    /// Proxy, TLS, timeout defaults.
    #[serde(default)]
    pub network: NetworkSettings,
    /// Keybinding overrides: command id to key strings (empty = unbound).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub keybindings: BTreeMap<String, Vec<String>>,
    #[serde(flatten)]
    extra: BTreeMap<String, toml::Value>,
}

impl Settings {
    /// Parse settings from TOML, snapping zoom values onto valid steps and
    /// clamping the font size. Unknown keys are kept.
    pub fn from_toml(text: &str) -> Result<Settings, SettingsError> {
        let mut s: Settings = toml::from_str(text).map_err(|e| SettingsError(e.to_string()))?;
        s.zoom.normalize();
        s.editor.font_size = s.editor.font_size.clamp(6.0, 72.0);
        Ok(s)
    }

    /// Serialize to TOML.
    pub fn to_toml(&self) -> Result<String, SettingsError> {
        toml::to_string_pretty(self).map_err(|e| SettingsError(e.to_string()))
    }

    /// Effective editor font size after zoom.
    pub fn effective_font_px(&self) -> f32 {
        self.zoom.editor_font_px(self.editor.font_size)
    }

    /// Spaces/tab string for one indent level.
    pub fn indent_unit(&self) -> &'static str {
        match self.editor.indent {
            Indent::Spaces2 => "  ",
            Indent::Spaces4 => "    ",
            Indent::Tab => "\t",
        }
    }
}
