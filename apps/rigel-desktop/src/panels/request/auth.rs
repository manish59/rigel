//! Authorization panel (placeholder).

use gpui::{AnyView, App, AppContext as _, Window};

use super::{PanelCtx, PanelDef};
use crate::panels::placeholder::Placeholder;

/// Registration entry for this panel.
pub const DEF: PanelDef = PanelDef {
    id: "auth",
    title: "Authorization",
    badge: |r| {
        (!r.auth.is_inherit() && !matches!(r.auth, rigel_model::Auth::None)).then(|| "•".to_owned())
    },
    build,
};

fn build(_: &PanelCtx, _: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|_| Placeholder::new("Authorization", "Auth type picker and per-scheme forms (Bearer, Basic, OAuth 2.0, AWS SigV4, ...) land here. The engine already executes them.")).into()
}
