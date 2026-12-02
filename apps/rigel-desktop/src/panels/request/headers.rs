//! Headers panel (placeholder).

use gpui::{AnyView, App, AppContext as _, Window};

use super::{PanelCtx, PanelDef};
use crate::panels::placeholder::Placeholder;

/// Registration entry for this panel.
pub const DEF: PanelDef = PanelDef {
    id: "headers",
    title: "Headers",
    badge: |r| super::count_badge(r.headers.iter().filter(|h| h.enabled).count()),
    build,
};

fn build(_: &PanelCtx, _: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|_| {
        Placeholder::new(
            "Headers",
            "A key-value table like Params, with preset header suggestions and bulk edit.",
        )
    })
    .into()
}
