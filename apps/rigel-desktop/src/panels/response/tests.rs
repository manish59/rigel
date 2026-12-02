//! Response Tests view (placeholder until the engine exposes a
//! single-request API that returns test results).

use gpui::{AnyView, App, AppContext as _};

use crate::panels::placeholder::Placeholder;

/// Build the placeholder entity.
pub fn build(cx: &mut App) -> AnyView {
    cx.new(|_| {
        Placeholder::new(
            "Test results",
            "Script test results appear here once requests run through the engine's script pipeline.",
        )
    })
    .into()
}
