//! Docs panel (placeholder).

use gpui::{AnyView, App, AppContext as _, Window};

use super::{PanelCtx, PanelDef};
use crate::panels::placeholder::Placeholder;

/// Registration entry for this panel.
pub const DEF: PanelDef = PanelDef {
    id: "docs",
    title: "Docs",
    badge: |r| {
        r.docs
            .as_ref()
            .is_some_and(|d| !d.trim().is_empty())
            .then(|| "•".to_owned())
    },
    build,
};

fn build(_: &PanelCtx, _: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|_| Placeholder::new("Documentation", "Markdown notes attached to this request."))
        .into()
}
