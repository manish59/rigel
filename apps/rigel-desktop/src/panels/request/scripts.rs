//! Scripts panel (placeholder).

use gpui::{AnyView, App, AppContext as _, Window};

use super::{PanelCtx, PanelDef};
use crate::panels::placeholder::Placeholder;

/// Registration entry for this panel.
pub const DEF: PanelDef = PanelDef {
    id: "scripts",
    title: "Scripts",
    badge: |r| (!r.scripts.is_empty()).then(|| "•".to_owned()),
    build,
};

fn build(_: &PanelCtx, _: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|_| {
        Placeholder::new(
            "Scripts",
            "Pre-request and test script editors (pm.* API) with console output.",
        )
    })
    .into()
}
