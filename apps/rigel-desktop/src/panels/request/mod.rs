//! Request-section panels (Params, Authorization, Headers, Body, Scripts,
//! Settings, Docs, Validation).
//!
//! # Pattern
//!
//! A panel is a gpui entity (`struct XPanel` + `impl Render`) that holds a
//! clone of the tab's shared `Entity<Draft>`. It reads `draft.read(cx).request`
//! and edits through `draft.update(cx, |d, cx| ...)`, which marks the tab
//! dirty and emits [`DraftEvent`]s. Each panel module exports one
//! `pub const DEF: PanelDef` and is listed once in [`PANELS`]. Panel entities
//! are created lazily, only for the active tab.

use gpui::{AnyView, App, Entity, Window};
use rigel_model::Request;

use crate::model::Draft;

pub mod auth;
pub mod body;
pub mod docs;
pub mod headers;
pub mod params;
pub mod scripts;
pub mod settings;
pub mod suggest;
pub mod validation;

/// What a panel needs to build itself.
pub struct PanelCtx {
    /// The tab's shared editable request.
    pub draft: Entity<Draft>,
    /// Collection root (file parts resolve against it).
    pub root: Option<std::path::PathBuf>,
    /// Project root (where `requirements.toml` lives); `None` outside a project.
    pub project: Option<std::path::PathBuf>,
    /// Request path in the collection (`None` for scratch requests).
    pub src: Option<String>,
}

/// Static description of one request-section panel.
pub struct PanelDef {
    /// Stable id (used for tab ids and persistence).
    pub id: &'static str,
    /// Tab label.
    pub title: &'static str,
    /// Optional count/dot shown next to the label (e.g. number of params).
    pub badge: fn(&Request) -> Option<String>,
    /// Create the panel entity.
    pub build: fn(&PanelCtx, &mut Window, &mut App) -> AnyView,
}

/// Every request panel, in tab order. Add new panels here.
pub const PANELS: &[PanelDef] = &[
    params::DEF,
    auth::DEF,
    headers::DEF,
    body::DEF,
    scripts::DEF,
    settings::DEF,
    docs::DEF,
    validation::DEF,
];

/// Badge helper: count of enabled entries, hidden when zero.
pub fn count_badge(n: usize) -> Option<String> {
    (n > 0).then(|| n.to_string())
}
