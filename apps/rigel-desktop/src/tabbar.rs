//! The tab strip: open, focus, close (button or middle click), pin, drag to
//! reorder, dirty dot, horizontal overflow scroll. Only the active tab renders
//! content; a tab is a small struct.

use gpui::prelude::*;
use gpui::{
    Context, FontWeight, IntoElement, MouseButton, MouseDownEvent, MouseUpEvent, SharedString,
    Window, div, px,
};
use gpui_component::PixelsExt as _;

use crate::app::{AppView, CtxMenu, MenuTarget};
use crate::sidebar::method_badge;
use crate::theme::{font, pal, radius, s};

const TAB_W: f32 = 168.0;
const PINNED_W: f32 = 112.0;
const GAP: f32 = 2.0;

/// Drag payload for tab reordering.
#[derive(Clone)]
pub struct DragTab {
    id: u64,
    title: SharedString,
}

struct TabGhost(SharedString);

impl Render for TabGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        div()
            .px(s(10.))
            .py(s(5.))
            .rounded(s(radius::M))
            .bg(p.c(p.raised))
            .border_1()
            .border_color(p.c(p.accent))
            .text_size(s(font::S))
            .text_color(p.c(p.text))
            .child(self.0.clone())
    }
}

impl AppView {
    /// Render the tab strip.
    pub fn render_tabs(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        // Fixed widths make the strip virtualizable: only tabs intersecting
        // the viewport are built; spacers stand in for the rest.
        let widths: Vec<f32> = self
            .tabs
            .iter()
            .map(|t| (if t.pinned { PINNED_W } else { TAB_W }) * crate::theme::ui_scale() + GAP)
            .collect();
        let view_w = self.tab_scroll.bounds().size.width.as_f32().max(400.0);
        if self.reveal_tab {
            self.reveal_tab = false;
            let x: f32 = widths[..self.active.min(widths.len())].iter().sum();
            let w = widths.get(self.active).copied().unwrap_or(0.0);
            let off = -self.tab_scroll.offset().x.as_f32();
            let new = if x < off {
                x
            } else if x + w > off + view_w {
                x + w - view_w
            } else {
                off
            };
            self.tab_scroll.set_offset(gpui::point(px(-new), px(0.)));
        }
        let off = -self.tab_scroll.offset().x.as_f32();
        let (mut first, mut acc) = (0usize, 0.0f32);
        while first < widths.len() && acc + widths[first] < off - 200.0 {
            acc += widths[first];
            first += 1;
        }
        let (mut last, mut acc2) = (first, acc);
        while last < widths.len() && acc2 < off + view_w + 200.0 {
            acc2 += widths[last];
            last += 1;
        }
        let total: f32 = widths.iter().sum();
        let lead = acc;
        let trail = (total - acc2).max(0.0);
        let tabs = self
            .tabs
            .iter()
            .enumerate()
            .skip(first)
            .take(last - first)
            .map(|(ix, t)| {
                let active = ix == self.active;
                let id = t.id;
                let pinned = t.pinned;
                let dirty = t.dirty;
                let title: SharedString = t.title.clone().into();
                let drag = DragTab {
                    id,
                    title: title.clone(),
                };
                div()
                    .id(("tab", ix))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(7.))
                    .h(s(32.))
                    .pl(s(12.))
                    .pr(s(6.))
                    .w(s(if pinned { PINNED_W } else { TAB_W }))
                    .overflow_hidden()
                    .rounded_t(s(radius::L))
                    .cursor_pointer()
                    .text_size(s(font::S + 0.5))
                    .border_1()
                    .border_color(gpui::Hsla::transparent_black())
                    .when(active, |d| {
                        d.bg(p.c(p.bg))
                            .text_color(p.c(p.text))
                            .border_t_2()
                            .border_color(p.c(p.accent))
                    })
                    .when(!active, |d| {
                        d.text_color(p.c(p.muted))
                            .hover(move |h| h.bg(p.c(p.raised)).text_color(p.c(p.text)))
                    })
                    .focus(move |d| d.border_color(p.c(p.accent)))
                    .tab_index(0)
                    .drag_over::<DragTab>(move |d, _, _, _| d.bg(p.c(p.raised)))
                    .on_drag(drag, |d, _, _, cx| cx.new(|_| TabGhost(d.title.clone())))
                    .on_drop(
                        cx.listener(move |this, d: &DragTab, _, cx| this.reorder_tab(d.id, id, cx)),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(ix) = this.tabs.iter().position(|t| t.id == id) {
                            this.activate(ix, window, cx);
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Middle,
                        cx.listener(move |this, _: &MouseUpEvent, window, cx| {
                            if let Some(ix) = this.tabs.iter().position(|t| t.id == id) {
                                this.close_tab(ix, false, window, cx);
                            }
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                            this.menu = Some(CtxMenu {
                                pos: e.position,
                                target: MenuTarget::Tab(id),
                            });
                            cx.notify();
                        }),
                    )
                    .when(pinned, |d| {
                        d.child(div().text_size(s(9.)).text_color(p.c(p.accent)).child("◆"))
                    })
                    .child(method_badge(&t.method, p, if pinned { 0.0 } else { 34.0 }))
                    .when(!pinned || active, |d| {
                        d.child(div().truncate().child(title.clone()))
                    })
                    .child(
                        div()
                            .id(("close", ix))
                            .size(s(18.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(s(4.))
                            .text_size(s(11.))
                            .text_color(if dirty { p.c(p.warn) } else { p.c(p.faint) })
                            .hover(move |h| h.bg(p.c(p.raised)).text_color(p.c(p.text)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                if let Some(ix) = this.tabs.iter().position(|t| t.id == id) {
                                    this.close_tab(ix, false, window, cx);
                                }
                            }))
                            .child(if dirty { "●" } else { "✕" }),
                    )
            });
        div()
            .flex()
            .items_end()
            .flex_none()
            .h(s(36.))
            .pl(s(8.))
            .bg(p.c(p.chrome))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .id("tabs")
                    .flex()
                    .flex_row()
                    .items_end()
                    .gap(s(2.))
                    .min_w_0()
                    .overflow_x_scroll()
                    .track_scroll(&self.tab_scroll)
                    .child(div().flex_none().w(px(lead)))
                    .children(tabs)
                    .child(div().flex_none().w(px(trail))),
            )
            .child(
                div()
                    .id("tab-new")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(s(28.))
                    .mb(s(2.))
                    .ml(s(4.))
                    .rounded(s(radius::M))
                    .cursor_pointer()
                    .text_color(p.c(p.muted))
                    .hover(move |h| h.bg(p.c(p.raised)).text_color(p.c(p.text)))
                    .focus(move |d| d.border_1().border_color(p.c(p.accent)))
                    .tab_index(0)
                    .tooltip(crate::ui::tip("New request tab (⌘T)"))
                    .on_click(cx.listener(|this, _, window, cx| this.new_scratch(window, cx)))
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(px(16.))
                            .child("+"),
                    ),
            )
    }
}
