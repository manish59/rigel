//! Response and request compare drawer. `diff` and `report` are pure and
//! tested; this module is the gpui view and the AppView hooks.
//!
//! Workflow: send a request, "Capture A", change something, send again,
//! "Capture B". History entries keep only a response summary (no body), so
//! they cannot be compared as responses.

pub mod diff;
pub mod report;

use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    AnyElement, Context, FontWeight, IntoElement, SharedString, WeakEntity, Window, div,
    uniform_list,
};
use rigel_model::Request;

use self::diff::{Change, Kind, Op};
use self::report::{Report, compare_requests, compare_responses};
use crate::app::AppView;
use crate::exec::{Resp, runtime};
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::empty_state;

/// One side of a comparison, captured from a tab.
#[derive(Clone)]
pub struct Snapshot {
    /// Short description for the slot card.
    pub label: String,
    /// The request at capture time.
    pub request: Request,
    /// Its last response, if it had one.
    pub resp: Option<Arc<Resp>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Responses,
    Requests,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BodyView {
    Structural,
    Lines,
}

/// The compare drawer.
pub struct ComparePanel {
    app: WeakEntity<AppView>,
    a: Option<Snapshot>,
    b: Option<Snapshot>,
    mode: Mode,
    body_view: BodyView,
    report: Option<Arc<Report>>,
    busy: bool,
    generation: u64,
}

impl ComparePanel {
    /// Create the panel; `a` seeds slot A (the current tab).
    pub fn new(app: WeakEntity<AppView>, a: Option<Snapshot>) -> Self {
        Self {
            app,
            a,
            b: None,
            mode: Mode::Responses,
            body_view: BodyView::Structural,
            report: None,
            busy: false,
            generation: 0,
        }
    }

    /// A panel comparing two given snapshots (e.g. two logged attempts).
    pub fn with_pair(
        app: WeakEntity<AppView>,
        a: Snapshot,
        b: Snapshot,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut me = Self::new(app, Some(a));
        me.b = Some(b);
        me.recompute(cx);
        me
    }

    fn capture(&mut self, side_a: bool, cx: &mut Context<Self>) {
        let snap = self
            .app
            .update(cx, |app, cx| app.compare_snapshot(cx))
            .ok()
            .flatten();
        if side_a {
            self.a = snap;
        } else {
            self.b = snap;
        }
        self.recompute(cx);
    }

    fn recompute(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.report = None;
        let (Some(a), Some(b)) = (self.a.clone(), self.b.clone()) else {
            self.busy = false;
            cx.notify();
            return;
        };
        let mode = self.mode;
        let gen_ = self.generation;
        self.busy = true;
        let job = runtime().spawn_blocking(move || match mode {
            Mode::Requests => Some(compare_requests(&a.request, &b.request)),
            Mode::Responses => match (&a.resp, &b.resp) {
                (Some(x), Some(y)) => Some(compare_responses(x, y)),
                _ => None,
            },
        });
        cx.spawn(async move |this, cx| {
            let r = job.await.ok().flatten();
            let _ = this.update(cx, |this, cx| {
                if this.generation == gen_ {
                    this.report = r.map(Arc::new);
                    this.busy = false;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        if self.mode != mode {
            self.mode = mode;
            self.recompute(cx);
        }
    }

    fn slot(
        &self,
        id: &'static str,
        title: &str,
        snap: &Option<Snapshot>,
        a: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(s(4.))
            .p(s(8.))
            .rounded(s(radius::M))
            .bg(p.c(p.raised))
            .child(
                div()
                    .text_size(s(font::XS))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.c(p.muted))
                    .child(SharedString::from(title.to_owned())),
            )
            .child(
                div()
                    .overflow_hidden()
                    .text_size(s(font::S))
                    .text_color(p.c(if snap.is_some() { p.text } else { p.faint }))
                    .child(SharedString::from(
                        snap.as_ref()
                            .map_or("Empty".to_owned(), |s| s.label.clone()),
                    )),
            )
            .child(
                btn(id, "Capture current tab", p, false)
                    .on_click(cx.listener(move |this, _, _, cx| this.capture(a, cx))),
            )
            .into_any_element()
    }

    fn change_rows(&self, title: &str, rows: &[Change], p: Palette) -> Option<AnyElement> {
        if rows.is_empty() {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_col()
                .child(heading(&format!("{title} ({})", rows.len()), p))
                .child(
                    div()
                        .id(SharedString::from(format!("cmp-{title}")))
                        .max_h(s(150.))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .children(rows.iter().map(|c| change_row(c, p))),
                )
                .into_any_element(),
        )
    }
}

fn change_row(c: &Change, p: Palette) -> AnyElement {
    let (sign, color) = match c.kind {
        Kind::Added => ("+", p.ok),
        Kind::Removed => ("-", p.err),
        Kind::Changed => ("~", p.warn),
    };
    let detail = match c.kind {
        Kind::Added => c.right.clone(),
        Kind::Removed => c.left.clone(),
        Kind::Changed => format!("{}  →  {}", c.left, c.right),
    };
    div()
        .flex()
        .gap(s(8.))
        .px(s(10.))
        .text_size(s(font::S))
        .font_family(font::MONO)
        .child(div().w(s(10.)).text_color(p.c(color)).child(sign))
        .child(
            div()
                .text_color(p.c(p.text))
                .child(SharedString::from(c.path.clone())),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_color(p.c(p.muted))
                .child(SharedString::from(detail)),
        )
        .into_any_element()
}

fn heading(text: &str, p: Palette) -> gpui::Div {
    div()
        .px(s(10.))
        .py(s(4.))
        .text_size(s(font::XS))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.c(p.muted))
        .child(SharedString::from(text.to_uppercase()))
}

fn btn(id: &'static str, label: &str, p: Palette, active: bool) -> gpui::Stateful<gpui::Div> {
    let b = div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .h(s(24.))
        .px(s(10.))
        .rounded(s(radius::M))
        .cursor_pointer()
        .text_size(s(font::S))
        .child(SharedString::from(label.to_owned()));
    if active {
        b.bg(p.c(p.accent)).text_color(p.c(p.on_accent))
    } else {
        b.bg(p.c(p.panel))
            .text_color(p.c(p.text))
            .border_1()
            .border_color(p.c(p.border))
            .hover(move |h| h.border_color(p.c(p.accent)))
    }
}

fn clip(s: &str) -> String {
    s.chars().take(300).collect()
}

impl Render for ComparePanel {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let mode = self.mode;
        let top = div()
            .flex()
            .flex_col()
            .gap(s(8.))
            .p(s(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(s(font::L))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.c(p.text))
                            .child("Compare"),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(s(6.))
                            .child(
                                btn("cmp-m-resp", "Responses", p, mode == Mode::Responses)
                                    .on_click(
                                        cx.listener(|t, _, _, cx| t.set_mode(Mode::Responses, cx)),
                                    ),
                            )
                            .child(
                                btn("cmp-m-req", "Requests", p, mode == Mode::Requests).on_click(
                                    cx.listener(|t, _, _, cx| t.set_mode(Mode::Requests, cx)),
                                ),
                            )
                            .child(btn("cmp-swap", "Swap", p, false).on_click(cx.listener(
                                |t, _, _, cx| {
                                    std::mem::swap(&mut t.a, &mut t.b);
                                    t.recompute(cx);
                                },
                            )))
                            .child(btn("cmp-close", "Close", p, false).on_click(cx.listener(
                                |t, _, _, cx| {
                                    let _ = t.app.update(cx, |a, cx| {
                                        a.compare_panel = None;
                                        cx.notify();
                                    });
                                },
                            ))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(s(8.))
                    .child(self.slot("cmp-cap-a", "A (left)", &self.a, true, p, cx))
                    .child(self.slot("cmp-cap-b", "B (right)", &self.b, false, p, cx)),
            );

        let missing = match (&self.a, &self.b) {
            (Some(a), Some(b))
                if mode == Mode::Responses && (a.resp.is_none() || b.resp.is_none()) =>
            {
                Some("Both sides need a response. Send the request, then capture.")
            }
            (Some(_), Some(_)) => None,
            _ => Some("Capture the current tab into A and B to compare."),
        };

        let content: AnyElement = match (&self.report, missing) {
            (_, Some(m)) => empty_state("Nothing to compare yet", m, p).into_any_element(),
            (None, None) => empty_state("Comparing", "Working...", p).into_any_element(),
            (Some(r), None) => {
                let r = r.clone();
                let fields = r.fields.iter().map(|f| {
                    let same = f.same();
                    div()
                        .flex()
                        .gap(s(8.))
                        .px(s(10.))
                        .text_size(s(font::S))
                        .child(
                            div()
                                .w(s(80.))
                                .text_color(p.c(p.muted))
                                .child(SharedString::from(f.name)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .font_family(font::MONO)
                                .text_color(p.c(if same { p.faint } else { p.warn }))
                                .child(SharedString::from(if same {
                                    format!("{} (same)", clip(&f.left))
                                } else {
                                    format!("{}  →  {}", clip(&f.left), clip(&f.right))
                                })),
                        )
                });
                let (del, ins) = r.lines.counts();
                let structural = self.body_view == BodyView::Structural && r.json.is_some();
                let n = if structural {
                    r.json.as_ref().map_or(0, Vec::len)
                } else {
                    r.lines.rows.len()
                };
                let rr = r.clone();
                let list = uniform_list(
                    "cmp-body",
                    n,
                    cx.processor(move |_, range: std::ops::Range<usize>, _, _| {
                        range
                            .map(|ix| {
                                if structural {
                                    rr.json.as_ref().map_or_else(
                                        || div().into_any_element(),
                                        |j| change_row(&j[ix], p),
                                    )
                                } else {
                                    line_row(&rr, ix, p)
                                }
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1()
                .min_h_0();
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap(s(4.))
                    .children(fields)
                    .children(self.change_rows("Params", &r.params, p))
                    .children(self.change_rows("Headers", &r.headers, p))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(heading(
                                &format!(
                                    "Body ({})",
                                    if structural {
                                        format!("{n} changes")
                                    } else {
                                        format!("-{del} +{ins} lines")
                                    }
                                ),
                                p,
                            ))
                            .child(
                                div()
                                    .flex()
                                    .gap(s(6.))
                                    .pr(s(10.))
                                    .when(r.json.is_some(), |d| {
                                        d.child(
                                            btn("cmp-b-struct", "JSON structure", p, structural)
                                                .on_click(cx.listener(|t, _, _, cx| {
                                                    t.body_view = BodyView::Structural;
                                                    cx.notify();
                                                })),
                                        )
                                    })
                                    .child(btn("cmp-b-lines", "Lines", p, !structural).on_click(
                                        cx.listener(|t, _, _, cx| {
                                            t.body_view = BodyView::Lines;
                                            cx.notify();
                                        }),
                                    )),
                            ),
                    )
                    .child(list)
                    .into_any_element()
            }
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .opacity(if self.busy { 0.7 } else { 1.0 })
            .child(top)
            .child(content)
    }
}

fn line_row(r: &Report, ix: usize, p: Palette) -> AnyElement {
    let row = r.lines.rows[ix];
    let cell = |text: Option<&str>, no: u32, color: Option<u32>| {
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .gap(s(6.))
            .overflow_hidden()
            .bg(match color {
                Some(c) => p.c(c).opacity(0.14),
                None => gpui::Hsla::transparent_black(),
            })
            .child(
                div()
                    .w(s(38.))
                    .text_color(p.c(p.faint))
                    .child(SharedString::from(if text.is_some() {
                        (no + 1).to_string()
                    } else {
                        String::new()
                    })),
            )
            .child(
                div()
                    .text_color(p.c(p.text))
                    .child(SharedString::from(text.map(clip).unwrap_or_default())),
            )
    };
    let (l, rt) = match row.op {
        Op::Equal => (
            cell(Some(r.lines.left(row.a)), row.a, None),
            cell(Some(r.lines.right(row.b)), row.b, None),
        ),
        Op::Del => (
            cell(Some(r.lines.left(row.a)), row.a, Some(p.err)),
            cell(None, 0, None),
        ),
        Op::Ins => (
            cell(None, 0, None),
            cell(Some(r.lines.right(row.b)), row.b, Some(p.ok)),
        ),
    };
    div()
        .flex()
        .text_size(s(font::S))
        .font_family(font::MONO)
        .child(l)
        .child(div().w(s(1.)).bg(p.c(p.border)))
        .child(rt)
        .into_any_element()
}

impl AppView {
    /// Snapshot of the active tab for the compare sheet.
    pub fn compare_snapshot(&self, cx: &mut Context<Self>) -> Option<Snapshot> {
        let live = self.active_live()?;
        let request = live.draft.read(cx).request.clone();
        let resp = live.resp.read(cx).response();
        let label = format!(
            "{} {}{}",
            request.method,
            request.url,
            resp.as_ref().map_or(String::new(), |r| format!(
                "  ·  {} {}",
                r.status, r.status_text
            )),
        );
        Some(Snapshot {
            label,
            request,
            resp,
        })
    }

    /// Open or close the compare drawer.
    pub fn toggle_compare(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.compare_panel.take().is_some() {
            cx.notify();
            return;
        }
        let a = self.compare_snapshot(cx);
        let weak = cx.entity().downgrade();
        self.compare_panel = Some(cx.new(|_| ComparePanel::new(weak, a)));
        cx.notify();
    }

    /// The compare drawer, if open.
    pub fn render_compare_drawer(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let panel = self.compare_panel.clone()?;
        let p = pal(cx);
        Some(
            gpui::deferred(
                div()
                    .absolute()
                    .top(s(40.))
                    .right_0()
                    .bottom(s(26.))
                    .w(s(780.))
                    .occlude()
                    .bg(p.c(p.panel))
                    .border_l_1()
                    .border_color(p.c(p.border))
                    .shadow_lg()
                    .child(panel),
            )
            .into_any_element(),
        )
    }
}
