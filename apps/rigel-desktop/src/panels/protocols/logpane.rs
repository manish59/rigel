//! The live message log shared by every protocol screen: a capped list with
//! direction, time, size, search, pause, follow and a detail view that pretty
//! prints JSON and truncates huge bodies behind "Show full".

use gpui::prelude::*;
use gpui::{
    ClipboardItem, Context, Entity, FontWeight, IntoElement, SharedString, Subscription,
    UniformListScrollHandle, Window, div, uniform_list,
};
use gpui_component::input::{Input, InputEvent, InputState};

use super::model::{
    Dir, LOG_CAP, Line, LineFilter, LineLog, clip, clock_ms, pretty, preview, size_label,
};
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{empty_state, icon_btn};

/// Bytes of a body shown before "Show full".
pub const DETAIL_CAP: usize = 64 * 1024;

/// The log pane entity.
pub struct LogPane {
    id: &'static str,
    log: LineLog,
    filter: LineFilter,
    shown: Vec<usize>,
    shown_rev: u64,
    selected: Option<u64>,
    raw: bool,
    full: bool,
    follow: bool,
    tz: i32,
    hint: (String, String),
    /// The pane holds one direction only (a Produced or Received list):
    /// the filter chips are All / Messages / Errors instead of directions.
    one_way: bool,
    scroll: UniformListScrollHandle,
    search: Entity<InputState>,
    _sub: Subscription,
}

impl LogPane {
    /// An empty log pane. `hint` is the empty-state title and subtitle.
    pub fn new(
        id: &'static str,
        tz_offset_min: i32,
        hint: (&str, &str),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search messages"));
        let sub = cx.subscribe(&search, |this: &mut Self, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.filter.query = input.read(cx).value().to_string();
                this.refresh(cx);
            }
        });
        LogPane {
            id,
            log: LineLog::new(LOG_CAP),
            filter: LineFilter::default(),
            shown: Vec::new(),
            shown_rev: u64::MAX,
            selected: None,
            raw: false,
            full: false,
            follow: true,
            tz: tz_offset_min,
            hint: (hint.0.to_owned(), hint.1.to_owned()),
            one_way: false,
            scroll: UniformListScrollHandle::new(),
            search,
            _sub: sub,
        }
    }

    /// The pane lists one direction (sent or received) plus notices: show
    /// All / Messages / Errors chips rather than Sent / Received.
    pub fn set_one_way(&mut self) {
        self.one_way = true;
    }

    /// The underlying log.
    pub fn log(&self) -> &LineLog {
        &self.log
    }

    /// Mask these values in every line stored from now on.
    pub fn set_secrets(&mut self, secrets: Vec<String>) {
        self.log.set_secrets(secrets);
    }

    /// Append lines and refresh the view once.
    pub fn push_all(&mut self, lines: impl IntoIterator<Item = Line>, cx: &mut Context<Self>) {
        for l in lines {
            self.log.push(l);
        }
        self.refresh(cx);
    }

    /// Append one line.
    pub fn push(&mut self, line: Line, cx: &mut Context<Self>) {
        self.push_all([line], cx);
    }

    /// Drop every line.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.log.clear();
        self.selected = None;
        self.refresh(cx);
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.shown = self.filter.shown(&self.log);
        self.shown_rev = self.log.rev();
        if self.follow && !self.shown.is_empty() && !self.log.paused() {
            self.scroll
                .scroll_to_item(self.shown.len() - 1, gpui::ScrollStrategy::Bottom);
        }
        cx.notify();
    }

    fn set_dir(&mut self, d: Option<Dir>, messages: bool, cx: &mut Context<Self>) {
        self.filter.dir = d;
        self.filter.messages = messages;
        self.refresh(cx);
    }

    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        if self.log.paused() {
            self.log.resume();
        } else {
            self.log.pause();
        }
        self.refresh(cx);
    }

    fn visible_text(&self) -> String {
        self.shown
            .iter()
            .filter_map(|&i| self.log.get(i))
            .map(|l| {
                format!(
                    "{} {} {} {}",
                    clock_ms(l.ts_ms, self.tz),
                    l.dir.glyph(),
                    l.label,
                    l.body
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn dir_color(p: Palette, d: Dir) -> gpui::Hsla {
        p.c(match d {
            Dir::Sent => p.accent,
            Dir::Received => p.ok,
            Dir::Info => p.faint,
            Dir::Error => p.err,
        })
    }

    fn toolbar(&self, p: Palette, cx: &mut Context<Self>) -> gpui::Div {
        let id = self.id;
        let errors = self.log.count(Dir::Error);
        let error_chip = if errors > 0 {
            format!("Errors {errors}")
        } else {
            "Errors".to_owned()
        };
        let chips: Vec<(String, Option<Dir>, bool)> = if self.one_way {
            vec![
                ("All".into(), None, false),
                ("Messages".into(), None, true),
                (error_chip, Some(Dir::Error), false),
            ]
        } else {
            vec![
                ("All".into(), None, false),
                ("Sent".into(), Some(Dir::Sent), false),
                ("Received".into(), Some(Dir::Received), false),
                (error_chip, Some(Dir::Error), false),
            ]
        };
        let chips = chips.into_iter().enumerate().map(|(ix, (name, d, msgs))| {
            let on = self.filter.dir == d && self.filter.messages == msgs;
            let is_err = d == Some(Dir::Error) && errors > 0;
            div()
                .id((SharedString::from(format!("{id}-dir")), ix))
                .px(s(8.))
                .h(s(22.))
                .flex()
                .items_center()
                .rounded(s(11.))
                .cursor_pointer()
                .text_size(s(font::S))
                .text_color(if on {
                    p.c(p.accent)
                } else if is_err {
                    p.c(p.err)
                } else {
                    p.c(p.muted)
                })
                .when(on, |x| x.bg(p.c(p.accent).opacity(0.15)))
                .hover(move |st| st.bg(p.c(p.raised)))
                .on_click(cx.listener(move |this, _, _, cx| this.set_dir(d, msgs, cx)))
                .child(name)
        });
        let paused = self.log.paused();
        let messages = self.log.count(Dir::Sent) + self.log.count(Dir::Received);
        let count = if self.shown.len() == self.log.len() {
            format!("{messages} message{}", if messages == 1 { "" } else { "s" })
        } else {
            format!("{} of {} lines", self.shown.len(), self.log.len())
        };
        let mut note = String::new();
        if paused {
            note.push_str(&format!("paused, {} waiting  ", self.log.held()));
        }
        if self.log.evicted() > 0 {
            note.push_str(&format!("{} older dropped", self.log.evicted()));
        }
        div()
            .flex()
            .items_center()
            .gap(s(8.))
            .px(s(10.))
            .h(s(34.))
            .flex_none()
            .border_b_1()
            .border_color(p.c(p.border))
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.search)
                        .appearance(false)
                        .bordered(false)
                        .focus_bordered(false)
                        .cleanable(true),
                ),
            )
            .children(chips)
            .child(
                div()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(format!("{count} {note}")),
            )
            .child(
                icon_btn(
                    SharedString::from(format!("{id}-pause")),
                    if paused { "Resume" } else { "Pause" },
                    "Freeze the list; new messages wait",
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_pause(cx))),
            )
            .child(
                icon_btn(
                    SharedString::from(format!("{id}-follow")),
                    if self.follow {
                        "Follow: on"
                    } else {
                        "Follow: off"
                    },
                    "Keep the newest message in view",
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.follow = !this.follow;
                    cx.notify();
                })),
            )
            .child(
                icon_btn(
                    SharedString::from(format!("{id}-copy")),
                    "Copy",
                    "Copy the visible messages",
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(this.visible_text()));
                })),
            )
            .child(
                icon_btn(
                    SharedString::from(format!("{id}-clear")),
                    "Clear",
                    "Clear the log",
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| this.clear(cx))),
            )
    }

    fn detail(&self, line: &Line, p: Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let id = self.id;
        let pretty_text = (!self.raw).then(|| pretty(&line.body)).flatten();
        let text: &str = pretty_text.as_deref().unwrap_or(&line.body);
        let (shown, clipped) = if self.full {
            (text, false)
        } else {
            clip(text, DETAIL_CAP)
        };
        let copy_body = line.body.to_string();
        div()
            .id(SharedString::from(format!("{id}-detail")))
            .flex()
            .flex_col()
            .h(s(190.))
            .flex_none()
            .border_t_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .px(s(10.))
                    .h(s(28.))
                    .flex_none()
                    .text_size(s(font::S))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(Self::dir_color(p, line.dir))
                            .child(format!("{} {}", line.dir.glyph(), line.label)),
                    )
                    .child(div().flex_1().text_color(p.c(p.faint)).child(format!(
                        "{}  {}{}{}",
                        clock_ms(line.ts_ms, self.tz),
                        size_label(line.size),
                        if line.binary { "  binary" } else { "" },
                        if line.cut { "  cut at 16 MB" } else { "" },
                    )))
                    .when(clipped, |d| {
                        d.child(
                            icon_btn(
                                SharedString::from(format!("{id}-full")),
                                "Show full",
                                "Show the whole body",
                                p,
                            )
                            .text_color(p.c(p.accent))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.full = true;
                                cx.notify();
                            })),
                        )
                    })
                    .child(
                        icon_btn(
                            SharedString::from(format!("{id}-raw")),
                            if self.raw { "Pretty" } else { "Raw" },
                            "Toggle pretty JSON",
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.raw = !this.raw;
                            cx.notify();
                        })),
                    )
                    .child(
                        icon_btn(
                            SharedString::from(format!("{id}-copy-one")),
                            "Copy",
                            "Copy this body",
                            p,
                        )
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_body.clone()));
                        }),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("{id}-detail-body")))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(s(10.))
                    .pb(s(8.))
                    .font_family(font::MONO)
                    .text_size(s(font::S))
                    .text_color(p.c(p.text))
                    .child(shown.to_owned()),
            )
            .into_any_element()
    }
}

impl Render for LogPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        if self.shown_rev != self.log.rev() {
            self.shown = self.filter.shown(&self.log);
            self.shown_rev = self.log.rev();
        }
        let toolbar = self.toolbar(p, cx);
        let id = self.id;
        let list: gpui::AnyElement = if self.shown.is_empty() {
            let (t, sub) = if self.log.is_empty() {
                (self.hint.0.as_str(), self.hint.1.as_str())
            } else {
                ("No matches", "Change the search or the filter.")
            };
            empty_state(t, sub, p).into_any_element()
        } else {
            let tz = self.tz;
            uniform_list(
                SharedString::from(format!("{id}-rows")),
                self.shown.len(),
                cx.processor(move |this, range: std::ops::Range<usize>, _w, cx| {
                    range
                        .filter_map(|ix| {
                            let l = this.log.get(*this.shown.get(ix)?)?;
                            let seq = l.seq;
                            let on = this.selected == Some(seq);
                            Some(
                                div()
                                    .id((SharedString::from(format!("{id}-row")), ix))
                                    .flex()
                                    .items_center()
                                    .gap(s(8.))
                                    .px(s(10.))
                                    .h(s(22.))
                                    .cursor_pointer()
                                    .font_family(font::MONO)
                                    .text_size(s(font::S))
                                    .when(on, |d| d.bg(p.c(p.selection)))
                                    .hover(move |st| st.bg(p.c(p.raised)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.selected = Some(seq);
                                        this.full = false;
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .w(s(12.))
                                            .flex_none()
                                            .text_color(Self::dir_color(p, l.dir))
                                            .child(l.dir.glyph()),
                                    )
                                    .child(
                                        div()
                                            .w(s(104.))
                                            .flex_none()
                                            .whitespace_nowrap()
                                            .text_color(p.c(p.faint))
                                            .child(clock_ms(l.ts_ms, tz)),
                                    )
                                    .child(
                                        div()
                                            .w(s(96.))
                                            .flex_none()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_color(p.c(p.violet))
                                            .child(l.label.clone()),
                                    )
                                    .child(
                                        div()
                                            .w(s(56.))
                                            .flex_none()
                                            .text_color(p.c(p.faint))
                                            .child(size_label(l.size)),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_color(if l.dir == Dir::Error {
                                                p.c(p.err)
                                            } else {
                                                p.c(p.text)
                                            })
                                            .child(preview(&l.body, 400)),
                                    ),
                            )
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(self.scroll.clone())
            .flex_1()
            .into_any_element()
        };
        let detail = self
            .selected
            .and_then(|seq| self.log.by_seq(seq))
            .map(|l| self.detail(l, p, cx));
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .bg(p.c(p.bg))
            .rounded(s(radius::S))
            .child(toolbar)
            .child(div().flex().flex_col().flex_1().min_h_0().child(list))
            .children(detail)
    }
}
