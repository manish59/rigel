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

const TAB_MIN_W: f32 = 112.0;
const TAB_MAX_W: f32 = 220.0;
const PINNED_W: f32 = 112.0;
const GAP: f32 = 2.0;

/// Width in unscaled pixels of a tab: sized to its title (method badge, close
/// button and padding included), between a minimum and a maximum. Long titles
/// ellipsize inside the maximum and show the full title in a tooltip.
/// Width of a tab while its title is being edited.
const RENAME_W: f32 = 300.0;

pub(crate) fn tab_width(title: &str, pinned: bool) -> f32 {
    if pinned {
        return PINNED_W;
    }
    // About 7 px per glyph at the tab's text size, plus badge, close, padding.
    let text = title.chars().count() as f32 * 7.0;
    (text + 34.0 + 18.0 + 7.0 * 2.0 + 18.0).clamp(TAB_MIN_W, TAB_MAX_W)
}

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
        let rename_id = self.rename.as_ref().and_then(|r| r.tab);
        let widths: Vec<f32> = self
            .tabs
            .iter()
            .map(|t| {
                let w = if Some(t.id) == rename_id {
                    RENAME_W
                } else {
                    tab_width(&t.title, t.pinned)
                };
                w * crate::theme::ui_scale() + GAP
            })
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
        let tabs: Vec<_> = self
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
                let tip_text: SharedString = format!(
                    "{} {}{}",
                    t.method,
                    t.title,
                    t.src
                        .as_deref()
                        .map(|p| format!("\n{p}"))
                        .unwrap_or_default()
                )
                .into();
                let renaming = self
                    .rename
                    .as_ref()
                    .filter(|r| r.tab == Some(id))
                    .map(|r| r.input.clone());
                let tab_w = if renaming.is_some() {
                    RENAME_W
                } else {
                    tab_width(&t.title, pinned)
                };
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
                    .w(s(tab_w))
                    .tooltip(crate::ui::tip(tip_text))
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
                    .on_click(cx.listener(move |this, e: &gpui::ClickEvent, window, cx| {
                        if let Some(ix) = this.tabs.iter().position(|t| t.id == id) {
                            this.activate(ix, window, cx);
                            if e.click_count() >= 2 {
                                this.start_tab_rename(id, window, cx);
                            }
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
                    .when(renaming.is_none() && (!pinned || active), |d| {
                        d.child(div().truncate().child(title.clone()))
                    })
                    .when_some(renaming, |d, input| {
                        d.child(
                            div()
                                .flex_1()
                                .min_w(s(180.))
                                .h(s(24.))
                                .flex()
                                .items_center()
                                .px(s(4.))
                                .rounded(s(4.))
                                .bg(p.c(p.panel))
                                .border_1()
                                .border_color(p.c(p.accent))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(
                                    gpui_component::input::Input::new(&input)
                                        .w_full()
                                        .appearance(false)
                                        .bordered(false)
                                        .focus_bordered(false),
                                ),
                        )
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
            })
            .collect();
        let overflowing = total > view_w;
        let menu = (self.tab_menu_open && overflowing).then(|| self.render_tab_menu(p, cx));
        div()
            .flex()
            .items_end()
            .flex_none()
            .relative()
            .h(s(36.))
            .pl(s(8.))
            .bg(p.c(p.chrome))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .relative()
                    .min_w_0()
                    .h_full()
                    .child(
                        div()
                            .id("tabs")
                            .flex()
                            .flex_row()
                            .items_end()
                            .h_full()
                            .gap(s(2.))
                            .min_w_0()
                            .overflow_x_scroll()
                            .track_scroll(&self.tab_scroll)
                            .child(div().flex_none().w(px(lead)))
                            .children(tabs)
                            .child(div().flex_none().w(px(trail))),
                    )
                    .when(overflowing, |d| {
                        d.child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .bottom_0()
                                .h(px(8.))
                                .child(gpui_component::scroll::Scrollbar::horizontal(
                                    &self.tab_scroll,
                                )),
                        )
                    }),
            )
            .child(
                div()
                    .id("tab-new")
                    .flex_none()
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
            .when(overflowing, |d| {
                d.child(
                    div()
                        .id("tab-list")
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .h(s(28.))
                        .px(s(6.))
                        .mb(s(2.))
                        .rounded(s(radius::M))
                        .cursor_pointer()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .hover(move |h| h.bg(p.c(p.raised)).text_color(p.c(p.text)))
                        .focus(move |d| d.border_1().border_color(p.c(p.accent)))
                        .tab_index(0)
                        .tooltip(crate::ui::tip("All tabs"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.tab_menu_open = !this.tab_menu_open;
                            cx.notify();
                        }))
                        .child(format!("▾ {}", self.tabs.len())),
                )
            })
            .children(menu)
    }

    /// The overflow list: every tab, the active one marked, click to jump.
    fn render_tab_menu(
        &mut self,
        p: crate::theme::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let items = self.tabs.iter().enumerate().map(|(ix, t)| {
            let id = t.id;
            let active = ix == self.active;
            div()
                .id(("tab-item", ix))
                .flex()
                .items_center()
                .gap(s(8.))
                .h(s(28.))
                .px(s(10.))
                .rounded(s(6.))
                .cursor_pointer()
                .text_size(s(font::S))
                .text_color(if active { p.c(p.text) } else { p.c(p.muted) })
                .when(active, |d| d.bg(p.c(p.panel)))
                .hover(move |h| h.bg(p.c(p.panel)).text_color(p.c(p.text)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.tab_menu_open = false;
                    if let Some(ix) = this.tabs.iter().position(|t| t.id == id) {
                        this.activate(ix, window, cx);
                    }
                }))
                .child(method_badge(&t.method, p, 34.0))
                .child(div().flex_1().min_w_0().truncate().child(t.title.clone()))
                .when(t.dirty, |d| {
                    d.child(div().text_size(s(10.)).text_color(p.c(p.warn)).child("●"))
                })
        });
        gpui::deferred(
            div()
                .absolute()
                .top(s(36.))
                .right(s(6.))
                .w(s(300.))
                .max_h(s(360.))
                .p(s(4.))
                .rounded(s(radius::L))
                .bg(p.c(p.raised))
                .border_1()
                .border_color(p.c(p.border))
                .shadow_lg()
                .occlude()
                .overflow_hidden()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.tab_menu_open = false;
                    cx.notify();
                }))
                .children(items),
        )
        .with_priority(10)
        .into_any_element()
    }
}
