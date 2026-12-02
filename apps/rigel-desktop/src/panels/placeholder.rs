//! A shared "coming soon" view used by panels that are not built yet.

use gpui::prelude::*;
use gpui::{Context, IntoElement, SharedString, Window, div};

use crate::theme::pal;
use crate::ui::empty_state;

/// A panel that only shows a title and a one-line description of what will
/// live there. Replace the module's `build` with a real entity to implement.
pub struct Placeholder {
    title: SharedString,
    blurb: SharedString,
}

impl Placeholder {
    /// Create a placeholder view.
    pub fn new(title: impl Into<SharedString>, blurb: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            blurb: blurb.into(),
        }
    }
}

impl Render for Placeholder {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        div()
            .flex()
            .flex_1()
            .size_full()
            .child(empty_state(&self.title, &self.blurb, p))
    }
}
