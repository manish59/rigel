//! GitHub #13 / BUG-009: a popup drawn inside another popup layer must not crash gpui
//! ("cannot call defer_draw during deferred drawing") and must still be drawn.

use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Render, Styled, TestAppContext,
    Window, div, px,
};
use gpui_component::layer::deferred;

struct Nested;

impl Render for Nested {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(deferred(
            div()
                .debug_selector(|| "outer-layer".into())
                .size(px(200.))
                .child(
                    deferred(div().debug_selector(|| "inner-layer".into()).size(px(20.)))
                        .with_priority(10),
                ),
        ))
    }
}

#[gpui::test]
fn a_layer_inside_a_layer_draws_without_crashing(cx: &mut TestAppContext) {
    let (_view, vcx) = cx.add_window_view(|_, _| Nested);
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("outer-layer").is_some(),
        "outer layer drawn"
    );
    assert!(
        vcx.debug_bounds("inner-layer").is_some(),
        "inner layer drawn in place"
    );
}
