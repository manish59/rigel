//! Settings → Integrations at dialog size: the list and editor were squeezed to nothing and
//! drawn over each other, and the button row ran off the right edge (owner screenshot).

use gpui::{
    AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, TestAppContext,
    Window, div, px, size,
};

use super::init;
use crate::panels::coll_settings::integrations::IntegrationsView;

/// The Integrations page in a box the size of the settings dialog's content area.
struct Host(Entity<IntegrationsView>);

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().w(px(600.)).h(px(640.)).child(self.0.clone())
    }
}

fn open(
    cx: &mut TestAppContext,
    with_form: bool,
) -> (Entity<IntegrationsView>, &mut gpui::VisualTestContext) {
    init(cx);
    let dir = tempfile::tempdir().unwrap().keep();
    let (host, vcx) = cx.add_window_view(|window, cx| {
        Host(cx.new(|cx| {
            let mut v = IntegrationsView::new(dir.clone(), window, cx);
            if with_form {
                v.open_storage_form(window, cx);
            }
            v
        }))
    });
    vcx.simulate_resize(size(px(1000.), px(800.)));
    let view = host.read_with(vcx, |h, _| h.0.clone());
    vcx.run_until_parked();
    (view, vcx)
}

#[gpui::test]
fn the_list_and_buttons_fit_the_dialog(cx: &mut TestAppContext) {
    let (_view, vcx) = open(cx, false);
    let page = vcx.debug_bounds("int-page").expect("page drawn");
    let list = vcx.debug_bounds("int-list").expect("list drawn");
    assert!(list.size.height >= px(300.), "list has room: {list:?}");
    for id in [
        "int-new-s",
        "int-add-s",
        "int-new-o",
        "int-add-o",
        "int-add-b",
    ] {
        let b = vcx.debug_bounds(id).expect("button drawn");
        assert!(
            b.right() <= page.right() + px(0.5),
            "{id} inside the page: {b:?} {page:?}"
        );
    }
}

/// While a New connection form is open it has the page to itself: the list, editor and
/// add buttons below it were squeezed and drawn over each other.
#[gpui::test]
fn an_open_form_takes_the_page(cx: &mut TestAppContext) {
    let (_view, vcx) = open(cx, true);
    assert!(vcx.debug_bounds("int-page").is_some(), "page drawn");
    assert!(
        vcx.debug_bounds("int-list").is_none(),
        "no list under the form"
    );
    assert!(
        vcx.debug_bounds("int-new-s").is_none(),
        "no add buttons under the form"
    );
}
