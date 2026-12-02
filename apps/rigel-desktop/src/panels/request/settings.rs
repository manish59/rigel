//! Settings panel (placeholder).

use gpui::{AnyView, App, AppContext as _, Window};

use super::{PanelCtx, PanelDef};
use crate::panels::placeholder::Placeholder;

/// Registration entry for this panel.
pub const DEF: PanelDef = PanelDef {
    id: "settings",
    title: "Settings",
    badge: |_| None,
    build,
};

fn build(_: &PanelCtx, _: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|_| {
        Placeholder::new(
            "Request settings",
            "Timeout, redirects and TLS verification for this request.",
        )
    })
    .into()
}
