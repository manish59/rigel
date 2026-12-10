//! GitHub #13 / BUG-009: a popup drawn inside another popup layer must not crash gpui
//! ("cannot call defer_draw during deferred drawing") and must still be drawn.

use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement,
    Styled, TestAppContext, Window, div, px,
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

/// A dropdown nested in a layer is drawn over what comes after it in that layer and takes the
/// click (the Settings → Appearance → Theme list was hidden under the font-size buttons).
struct Overlap {
    hit: std::rc::Rc<std::cell::Cell<&'static str>>,
}

impl Render for Overlap {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (menu_hit, button_hit) = (self.hit.clone(), self.hit.clone());
        div().size_full().child(deferred(
            div()
                .size(px(200.))
                .child(
                    div().relative().h(px(20.)).child(deferred(
                        div()
                            .id("menu")
                            .absolute()
                            .top(px(20.))
                            .left_0()
                            .size(px(60.))
                            .occlude()
                            .on_click(move |_, _, _| menu_hit.set("menu")),
                    )),
                )
                .child(
                    div()
                        .id("button")
                        .size(px(60.))
                        .on_click(move |_, _, _| button_hit.set("button")),
                ),
        ))
    }
}

#[gpui::test]
fn a_nested_dropdown_is_on_top_of_later_content_and_takes_the_click(cx: &mut TestAppContext) {
    let hit = std::rc::Rc::new(std::cell::Cell::new(""));
    let h = hit.clone();
    let (_view, vcx) = cx.add_window_view(move |_, _| Overlap { hit: h });
    vcx.run_until_parked();
    vcx.simulate_click(gpui::point(px(10.), px(30.)), gpui::Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(hit.get(), "menu");
}
