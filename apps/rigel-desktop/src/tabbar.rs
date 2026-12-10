//! The tab strip: open, focus, close (button or middle click), pin, drag to
//! reorder, dirty dot, horizontal overflow scroll. Only the active tab renders
//! content; a tab is a small struct.

use gpui::prelude::*;
use gpui::{
    Context, IntoElement, MouseButton, MouseDownEvent, MouseUpEvent, SharedString, Window, div, px,
};
use gpui_component::PixelsExt as _;

use crate::app::{AppView, CtxMenu, MenuTarget};
use crate::sidebar::method_badge;
use crate::theme::{font, pal, radius, s};

const TAB_MIN_W: f32 = 112.0;
const TAB_MAX_W: f32 = 220.0;
const PINNED_W: f32 = 112.0;
const GAP: f32 = 2.0;
/// Narrowest a tab gets when many are open, before the strip scrolls.
const TAB_COMPACT_W: f32 = 132.0;
/// Width of the soft fade over a clipped edge of the strip.
const FADE_W: f32 = 28.0;

/// Fit tab widths (unscaled px) into `view` (unscaled px), Chrome style: when
/// the natural widths overflow, every tab except the active and pinned ones
/// shrinks evenly, down to [`TAB_COMPACT_W`]; only past that does the strip
/// scroll. The active tab keeps its natural width so its title stays readable.
pub(crate) fn fit_tab_widths(
    natural: &[f32],
    pinned: &[bool],
    active: usize,
    view: f32,
) -> Vec<f32> {
    let gaps = GAP * natural.len() as f32;
    let total: f32 = natural.iter().sum::<f32>() + gaps;
    if total <= view || natural.is_empty() {
        return natural.to_vec();
    }
    let fixed: f32 = natural
        .iter()
        .enumerate()
        .filter(|(i, _)| *i == active || pinned.get(*i).copied().unwrap_or(false))
        .map(|(_, w)| *w)
        .sum();
    let flexible = natural
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != active && !pinned.get(*i).copied().unwrap_or(false))
        .count()
        .max(1);
    let share = ((view - fixed - gaps) / flexible as f32).max(TAB_COMPACT_W);
    natural
        .iter()
        .enumerate()
        .map(|(i, w)| {
            if i == active || pinned.get(i).copied().unwrap_or(false) {
                *w
            } else {
                w.min(share)
            }
        })
        .collect()
}

/// New scroll offset (px, positive) for a page step left (`dir < 0`) or right,
/// snapped to tab edges so no tab is left cut in half at the leading edge.
pub(crate) fn page_offset(widths: &[f32], off: f32, view: f32, dir: i32) -> f32 {
    let total: f32 = widths.iter().sum();
    let max = (total - view).max(0.0);
    let starts: Vec<f32> = widths
        .iter()
        .scan(0.0f32, |acc, w| {
            let s = *acc;
            *acc += w;
            Some(s)
        })
        .collect();
    let target = if dir > 0 {
        // The first tab cut by (or beyond) the right edge becomes the first visible.
        starts
            .iter()
            .zip(widths)
            .find(|(s, w)| **s + **w > off + view + 0.5)
            .map(|(s, _)| *s)
            .unwrap_or(max)
            .max(off + 1.0)
    } else {
        // Step back about one page, landing on a tab start.
        let goal = off - view + 1.0;
        starts
            .iter()
            .copied()
            .find(|s| *s >= goal)
            .filter(|s| *s < off - 0.5)
            .unwrap_or_else(|| {
                starts
                    .iter()
                    .copied()
                    .rfind(|s| *s < off - 0.5)
                    .unwrap_or(0.0)
            })
    };
    target.clamp(0.0, max)
}

/// Width in unscaled pixels of a tab: sized to its title (method badge, close
/// button and padding included), between a minimum and a maximum. Long titles
/// ellipsize inside the maximum and show the full title in a tooltip.
/// Width of a tab while its title is being edited.
const RENAME_W: f32 = 300.0;

pub(crate) fn tab_width(title: &str, pinned: bool) -> f32 {
    if pinned {
        return PINNED_W;
    }
    // Estimated text width plus badge, close, padding.
    (text_w(title) + 34.0 + 18.0 + 7.0 * 2.0 + 18.0).clamp(TAB_MIN_W, TAB_MAX_W)
}

/// Estimated width of one glyph at the tab's text size: capitals and wide
/// letters take more room than the 7 px average ("MQTT temp" must fit).
fn glyph_w(c: char) -> f32 {
    if c.is_uppercase() || matches!(c, 'm' | 'w' | '@' | '%') {
        9.0
    } else {
        7.0
    }
}

/// Estimated width of a text at the tab's text size.
fn text_w(text: &str) -> f32 {
    text.chars().map(glyph_w).sum()
}

/// The title cut to what fits a tab of unscaled width `tab_w`, ending in "…".
/// gpui's own ellipsis needs a definite text width, which a flex child does not
/// have, so the string is shortened here with the same 7 px per glyph that sizes
/// the tab (`tab_width`).
pub(crate) fn fit_title(title: &str, tab_w: f32) -> String {
    let room = (tab_w - (34.0 + 18.0 + 7.0 * 2.0 + 18.0)).max(0.0);
    if text_w(title) <= room {
        return title.to_owned();
    }
    // Keep whole glyphs while they and the ellipsis fit.
    let mut used = 7.0;
    let mut out = String::new();
    for c in title.chars() {
        used += glyph_w(c);
        if used > room && !out.is_empty() {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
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
    /// Unscaled fitted widths and scaled strip widths (gap included) of every tab.
    fn tab_layout(&self) -> (Vec<f32>, Vec<f32>, f32) {
        let scale = crate::theme::ui_scale();
        let rename_id = self.rename.as_ref().and_then(|r| r.tab);
        let natural: Vec<f32> = self
            .tabs
            .iter()
            .map(|t| {
                if Some(t.id) == rename_id {
                    RENAME_W
                } else {
                    tab_width(&t.title, t.pinned)
                }
            })
            .collect();
        let pinned: Vec<bool> = self.tabs.iter().map(|t| t.pinned).collect();
        let view_w = self.tab_scroll.bounds().size.width.as_f32().max(400.0);
        let fitted = fit_tab_widths(&natural, &pinned, self.active, view_w / scale);
        let widths = fitted.iter().map(|w| w * scale + GAP).collect();
        (fitted, widths, view_w)
    }

    /// Scroll the tab strip one page left (`dir < 0`) or right.
    pub fn scroll_tabs(&mut self, dir: i32, cx: &mut Context<Self>) {
        let (_, widths, view_w) = self.tab_layout();
        let off = -self.tab_scroll.offset().x.as_f32();
        let new = page_offset(&widths, off, view_w, dir);
        self.tab_scroll.set_offset(gpui::point(px(-new), px(0.)));
        cx.notify();
    }

    /// Render the tab strip.
    pub fn render_tabs(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        // Fixed widths make the strip virtualizable: only tabs intersecting
        // the viewport are built; spacers stand in for the rest.
        let (fitted, widths, view_w) = self.tab_layout();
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
                let tab_w = fitted.get(ix).copied().unwrap_or(TAB_MIN_W);
                let drag = DragTab {
                    id,
                    title: title.clone(),
                };
                crate::qa::idiv(("tab", ix))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(7.))
                    .h(s(32.))
                    .pl(s(12.))
                    .pr(s(6.))
                    .w(s(tab_w))
                    // No tooltip over an open tab menu: it would cover the menu's items.
                    .when(self.menu.is_none(), |d| d.tooltip(crate::ui::tip(tip_text)))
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
                        d.child(crate::ui::icon("pin", 12.0, p.c(p.accent)))
                    })
                    .child(method_badge(&t.method, p, if pinned { 0.0 } else { 34.0 }))
                    .when(renaming.is_none() && (!pinned || active), |d| {
                        d.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(fit_title(&title, tab_w)),
                        )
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
                                .on_action(cx.listener(
                                    |this, _: &gpui_component::input::Escape, window, cx| {
                                        this.cancel_rename(window, cx)
                                    },
                                ))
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
                        crate::qa::idiv(("close", ix))
                            .flex_none()
                            .size(s(18.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(s(4.))
                            .text_color(if dirty { p.c(p.warn) } else { p.c(p.faint) })
                            .hover(move |h| h.bg(p.c(p.raised)).text_color(p.c(p.text)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                if let Some(ix) = this.tabs.iter().position(|t| t.id == id) {
                                    this.close_tab(ix, false, window, cx);
                                }
                            }))
                            .child(if dirty {
                                div().size(s(8.)).rounded_full().bg(p.c(p.warn))
                            } else {
                                div().child(crate::ui::icon("x", 13.0, p.c(p.faint)))
                            }),
                    )
            })
            .collect();
        let overflowing = total > view_w + 0.5;
        let off_now = -self.tab_scroll.offset().x.as_f32();
        let can_left = overflowing && off_now > 0.5;
        let can_right = overflowing && off_now < total - view_w - 0.5;
        let menu = (self.tab_menu_open && overflowing).then(|| self.render_tab_menu(p, cx));
        let chrome = p.c(p.chrome);
        let clear = chrome.opacity(0.0);
        let arrow =
            |id: &'static str, icon: &'static str, dir: i32, enabled: bool, tip: &'static str| {
                crate::qa::idiv(id)
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(s(26.))
                    .mb(s(3.))
                    .rounded(s(radius::M))
                    .when(enabled, |d| {
                        d.cursor_pointer()
                            .hover(move |h| h.bg(p.c(p.raised)))
                            .on_click(cx.listener(move |this, _, _, cx| this.scroll_tabs(dir, cx)))
                    })
                    .tooltip(crate::ui::tip(tip))
                    .child(crate::ui::icon(
                        icon,
                        15.0,
                        if enabled {
                            p.c(p.muted)
                        } else {
                            p.c(p.faint).opacity(0.5)
                        },
                    ))
            };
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
            .when(overflowing, |d| {
                d.child(arrow(
                    "tab-left",
                    "chevron-left",
                    -1,
                    can_left,
                    "Scroll tabs left",
                ))
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(
                        crate::qa::idiv("tabs")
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
                    // Soft fades say "more tabs this way" without covering a scrollbar
                    // over the tab titles.
                    .when(can_left, |d| {
                        d.child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .bottom(s(1.))
                                .w(s(FADE_W))
                                .bg(gpui::linear_gradient(
                                    90.,
                                    gpui::linear_color_stop(chrome, 0.),
                                    gpui::linear_color_stop(clear, 1.),
                                )),
                        )
                    })
                    .when(can_right, |d| {
                        d.child(
                            div()
                                .absolute()
                                .right_0()
                                .top_0()
                                .bottom(s(1.))
                                .w(s(FADE_W))
                                .bg(gpui::linear_gradient(
                                    90.,
                                    gpui::linear_color_stop(clear, 0.),
                                    gpui::linear_color_stop(chrome, 1.),
                                )),
                        )
                    }),
            )
            .when(overflowing, |d| {
                d.child(arrow(
                    "tab-right",
                    "chevron-right",
                    1,
                    can_right,
                    "Scroll tabs right",
                ))
            })
            .child(
                crate::qa::idiv("tab-new")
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
                    .child(crate::ui::icon("plus", 16.0, p.c(p.muted))),
            )
            .when(overflowing, |d| {
                d.child(
                    crate::qa::idiv("tab-list")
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
                        .gap(s(4.))
                        .tooltip(crate::ui::tip("All open tabs"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.tab_menu_open = !this.tab_menu_open;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .px(s(6.))
                                .h(s(18.))
                                .flex()
                                .items_center()
                                .rounded_full()
                                .bg(p.c(p.raised))
                                .text_size(s(font::XS))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .child(self.tabs.len().to_string()),
                        )
                        .child(crate::ui::icon("chevron-down", 14.0, p.c(p.muted))),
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
            crate::qa::idiv(("tab-item", ix))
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
        gpui_component::layer::deferred(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_that_fit_keep_their_width() {
        let n = [150.0, 180.0, 120.0];
        assert_eq!(fit_tab_widths(&n, &[false; 3], 0, 1000.0), n.to_vec());
    }

    #[test]
    fn long_titles_end_in_an_ellipsis_and_short_ones_are_untouched() {
        let long = "GET a very long request title that cannot fit";
        let w = tab_width(long, false);
        let cut = fit_title(long, w);
        assert!(
            cut.ends_with('…') && cut.chars().count() < long.chars().count(),
            "{cut}"
        );
        assert_eq!(fit_title("Users", tab_width("Users", false)), "Users");
        // A squeezed tab shortens further.
        let squeezed = fit_title("Create order", 110.0);
        assert!(squeezed.ends_with('…'), "{squeezed}");
    }

    #[test]
    fn capitals_get_room_so_short_titles_are_not_cut() {
        // "MQTT temp" was drawn as "MQTT tem": capitals are wider than average.
        for t in [
            "MQTT temp",
            "NATS orders",
            "RabbitMQ jobs",
            "Kafka publish order",
        ] {
            let w = tab_width(t, false);
            assert_eq!(fit_title(t, w), t);
            assert!(w >= text_w(t) + 84.0 || w == TAB_MAX_W, "{t}: {w}");
        }
        assert!(tab_width("MQTT temp", false) > tab_width("mqtt temp", false));
    }

    #[test]
    fn overflow_shrinks_others_evenly_but_not_the_active_or_pinned() {
        let n = vec![200.0; 10];
        let mut pinned = vec![false; 10];
        pinned[0] = true;
        let f = fit_tab_widths(&n, &pinned, 5, 1500.0);
        assert_eq!(f[0], 200.0, "pinned keeps width");
        assert_eq!(f[5], 200.0, "active keeps width");
        let share = (1500.0 - 400.0 - GAP * 10.0) / 8.0;
        assert!((f[1] - share).abs() < 0.01 && f[1] < 200.0);
        let total: f32 = f.iter().sum::<f32>() + GAP * 10.0;
        assert!(total <= 1500.0 + 0.01, "fits after shrinking: {total}");
    }

    #[test]
    fn shrinking_stops_at_the_compact_width_then_scrolls() {
        let n = vec![200.0; 40];
        let f = fit_tab_widths(&n, &[false; 40], 0, 1200.0);
        assert!(f[1..].iter().all(|w| *w == TAB_COMPACT_W));
    }

    #[test]
    fn paging_snaps_to_tab_edges_and_clamps() {
        let w = vec![100.0; 20]; // total 2000
        // Right from 0 with a 450 view: tab 4 (400..500) is cut, so it leads next.
        assert_eq!(page_offset(&w, 0.0, 450.0, 1), 400.0);
        // Left from 400 goes back a page to a tab start, never below 0.
        assert_eq!(page_offset(&w, 400.0, 450.0, -1), 0.0);
        assert_eq!(page_offset(&w, 1000.0, 450.0, -1), 600.0);
        // Never past the end.
        assert_eq!(page_offset(&w, 1550.0, 450.0, 1), 1550.0);
        assert_eq!(page_offset(&w, 1500.0, 450.0, 1), 1550.0);
    }
}
