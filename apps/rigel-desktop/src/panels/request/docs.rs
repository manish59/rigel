//! Docs panel: Markdown notes attached to the request, with an edit pane and
//! a rendered preview (headings, lists, code, quotes, links).

use gpui::prelude::*;
use gpui::{
    AnyElement, AnyView, App, Context, Entity, FontStyle, FontWeight, HighlightStyle,
    InteractiveText, IntoElement, StyledText, Subscription, UnderlineStyle, Window, div,
};
use gpui_component::input::{Input, InputEvent, InputState};

pub(crate) mod markdown;

use markdown::{Block, Span};

use super::{PanelCtx, PanelDef};
use crate::model::{Draft, DraftEvent};
use crate::theme::{Palette, font, pal, radius, s};

/// Registration entry for this panel.
pub const DEF: PanelDef = PanelDef {
    id: "docs",
    title: "Docs",
    badge: |r| {
        r.docs
            .as_ref()
            .is_some_and(|d| !d.trim().is_empty())
            .then(|| "•".to_owned())
    },
    build,
};

fn build(ctx: &PanelCtx, window: &mut Window, cx: &mut App) -> AnyView {
    let draft = ctx.draft.clone();
    cx.new(|cx| DocsPanel::new(draft, window, cx)).into()
}

/// Which panes are visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Edit,
    Split,
    Preview,
}

/// Store editor text in the request: blank notes are `None` (and not saved).
pub(crate) fn docs_value(text: &str) -> Option<String> {
    (!text.trim().is_empty()).then(|| text.to_owned())
}

/// The Docs panel entity.
pub struct DocsPanel {
    draft: Entity<Draft>,
    input: Entity<InputState>,
    blocks: Vec<Block>,
    mode: Mode,
    writing: bool,
    _subs: [Subscription; 2],
}

impl DocsPanel {
    fn new(draft: Entity<Draft>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let text = draft.read(cx).request.docs.clone().unwrap_or_default();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .placeholder("Describe this request in Markdown")
        });
        input.update(cx, |st, cx| st.set_value(text.clone(), window, cx));
        let s1 = cx.subscribe(&input, |this: &mut Self, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let text = input.read(cx).value().to_string();
                this.blocks = markdown::parse(&text);
                let new = docs_value(&text);
                if this.draft.read(cx).request.docs != new {
                    this.writing = true;
                    this.draft.update(cx, |d, cx| {
                        d.request.docs = new;
                        d.dirty = true;
                        cx.emit(DraftEvent::Edited);
                        cx.notify();
                    });
                    this.writing = false;
                }
                cx.notify();
            }
        });
        let s2 = cx.subscribe_in(
            &draft,
            window,
            |this: &mut Self, draft, ev: &DraftEvent, window, cx| {
                if *ev == DraftEvent::Edited && !this.writing {
                    let want = draft.read(cx).request.docs.clone().unwrap_or_default();
                    if this.input.read(cx).value().as_ref() != want.as_str() {
                        this.blocks = markdown::parse(&want);
                        this.input
                            .update(cx, |st, cx| st.set_value(want, window, cx));
                    }
                }
            },
        );
        Self {
            blocks: markdown::parse(&text),
            draft,
            input,
            mode: if text.trim().is_empty() {
                Mode::Edit
            } else {
                Mode::Preview
            },
            writing: false,
            _subs: [s1, s2],
        }
    }

    fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        self.mode = mode;
        cx.notify();
    }
}

fn mode_button(
    id: &'static str,
    text: &'static str,
    on: bool,
    p: Palette,
) -> gpui::Stateful<gpui::Div> {
    crate::qa::idiv(id)
        .flex()
        .items_center()
        .h(s(24.))
        .px(s(10.))
        .rounded(s(radius::M))
        .text_size(s(font::S))
        .cursor_pointer()
        .tab_index(0)
        .border_1()
        .border_color(gpui::Hsla::transparent_black())
        .focus(move |st| st.border_color(p.c(p.accent)))
        .when(on, |d| d.bg(p.c(p.raised)).text_color(p.c(p.text)))
        .when(!on, |d| {
            d.text_color(p.c(p.muted))
                .hover(move |st| st.text_color(p.c(p.text)))
        })
        .child(text)
}

impl Render for DocsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let mode = self.mode;
        let toolbar = div()
            .flex()
            .items_center()
            .gap(s(4.))
            .child(
                mode_button("docs-edit", "Edit", mode == Mode::Edit, p)
                    .on_click(cx.listener(|t, _, _, cx| t.set_mode(Mode::Edit, cx))),
            )
            .child(
                mode_button("docs-split", "Split", mode == Mode::Split, p)
                    .on_click(cx.listener(|t, _, _, cx| t.set_mode(Mode::Split, cx))),
            )
            .child(
                mode_button("docs-preview", "Preview", mode == Mode::Preview, p)
                    .on_click(cx.listener(|t, _, _, cx| t.set_mode(Mode::Preview, cx))),
            );

        let editor = crate::qa::idiv("docs-editor")
            .flex_1()
            .min_w_0()
            .h_full()
            .p(s(8.))
            .rounded(s(radius::M))
            .bg(p.c(p.panel))
            .border_1()
            .border_color(p.c(p.border))
            .font_family(font::MONO)
            .text_size(s(font::S))
            .child(
                Input::new(&self.input)
                    .h_full()
                    .appearance(false)
                    .bordered(false)
                    .focus_bordered(false),
            );

        let empty = self.blocks.is_empty();
        let preview = crate::qa::idiv("docs-preview-pane")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .px(s(8.))
            .flex()
            .flex_col()
            .gap(s(8.))
            .when(empty, |d| {
                d.child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.faint))
                        .child("No documentation yet. Switch to Edit and write some Markdown."),
                )
            })
            .children(
                self.blocks
                    .iter()
                    .enumerate()
                    .map(|(i, b)| render_block(i, b, p)),
            );

        div()
            .flex()
            .flex_col()
            .size_full()
            .p(s(14.))
            .gap(s(8.))
            .child(toolbar)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap(s(10.))
                    .when(mode != Mode::Preview, |d| d.child(editor))
                    .when(mode != Mode::Edit, |d| d.child(preview)),
            )
    }
}

/// Styled, clickable text for a run of spans.
fn rich(id: (&'static str, usize), spans: &[Span], p: Palette) -> AnyElement {
    let flat = markdown::flatten(spans);
    let highlights: Vec<_> = flat
        .runs
        .iter()
        .filter(|(r, st)| !r.is_empty() && (st.bold || st.italic || st.code || st.link.is_some()))
        .map(|(r, st)| {
            let mut h = HighlightStyle::default();
            if st.bold {
                h.font_weight = Some(FontWeight::BOLD);
            }
            if st.italic {
                h.font_style = Some(FontStyle::Italic);
            }
            if st.code {
                h.background_color = Some(p.c(p.raised));
                h.color = Some(p.c(p.text));
            }
            if st.link.is_some() {
                h.color = Some(p.c(p.accent));
                h.underline = Some(UnderlineStyle {
                    thickness: gpui::px(1.),
                    color: Some(p.c(p.accent)),
                    wavy: false,
                });
            }
            (r.clone(), h)
        })
        .collect();
    let (ranges, targets): (Vec<_>, Vec<String>) = flat
        .links()
        .into_iter()
        .filter(|(_, l)| markdown::is_safe_link(l))
        .map(|(r, l)| (r, l.to_owned()))
        .unzip();
    let styled = StyledText::new(flat.text).with_highlights(highlights);
    if ranges.is_empty() {
        styled.into_any_element()
    } else {
        InteractiveText::new(id, styled)
            .on_click(ranges, move |ix, _, cx| {
                if let Some(url) = targets.get(ix) {
                    cx.open_url(url);
                }
            })
            .into_any_element()
    }
}

/// Render one Markdown block (also used for release notes in Settings > Updates).
pub(crate) fn render_block(i: usize, block: &Block, p: Palette) -> AnyElement {
    match block {
        Block::Heading(level, spans) => {
            let size = match level {
                1 => 22.0,
                2 => 18.0,
                3 => 15.5,
                _ => 13.5,
            };
            div()
                .mt(s(if i == 0 { 0. } else { 6. }))
                .text_size(s(size))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.c(p.text))
                .child(rich(("md-h", i), spans, p))
                .into_any_element()
        }
        Block::Paragraph(spans) => div()
            .text_size(s(font::M))
            .line_height(s(font::M * 1.55))
            .text_color(p.c(p.text))
            .child(rich(("md-p", i), spans, p))
            .into_any_element(),
        Block::List { ordered, items } => {
            let mut counters: Vec<usize> = Vec::new();
            div()
                .flex()
                .flex_col()
                .gap(s(3.))
                .children(items.iter().enumerate().map(|(k, (depth, spans))| {
                    counters.truncate(depth + 1);
                    counters.resize(depth + 1, 0);
                    counters[*depth] += 1;
                    let marker = if *ordered {
                        format!("{}.", counters[*depth])
                    } else {
                        "•".to_owned()
                    };
                    div()
                        .flex()
                        .gap(s(8.))
                        .pl(s(8. + 18. * *depth as f32))
                        .text_size(s(font::M))
                        .text_color(p.c(p.text))
                        .child(div().flex_none().text_color(p.c(p.muted)).child(marker))
                        .child(div().flex_1().min_w_0().child(rich(
                            ("md-li", i * 10_000 + k),
                            spans,
                            p,
                        )))
                }))
                .into_any_element()
        }
        Block::Code { text, .. } => div()
            .p(s(10.))
            .rounded(s(radius::M))
            .bg(p.c(p.panel))
            .border_1()
            .border_color(p.c(p.border))
            .font_family(font::MONO)
            .text_size(s(font::S + 0.5))
            .text_color(p.c(p.text))
            .child(text.clone())
            .into_any_element(),
        Block::Quote(spans) => div()
            .pl(s(10.))
            .border_l_2()
            .border_color(p.c(p.border))
            .text_size(s(font::M))
            .text_color(p.c(p.muted))
            .child(rich(("md-q", i), spans, p))
            .into_any_element(),
        Block::Rule => div()
            .h(s(1.))
            .w_full()
            .my(s(4.))
            .bg(p.c(p.border))
            .into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_docs_are_none() {
        assert_eq!(docs_value(""), None);
        assert_eq!(docs_value("  \n\t"), None);
        assert_eq!(docs_value(" # Hi\n"), Some(" # Hi\n".to_owned()));
    }

    #[test]
    fn docs_survive_model_roundtrip() {
        let mut r = rigel_model::Request::new("r", "GET", "http://x");
        r.docs = docs_value("# Notes\n\n- one\n- two with `code`");
        let toml = toml::to_string(&r).unwrap();
        let back: rigel_model::Request = toml::from_str(&toml).unwrap();
        assert_eq!(back.docs, r.docs);
        let r2 = rigel_model::Request::new("r", "GET", "http://x");
        assert!(!toml::to_string(&r2).unwrap().contains("docs"));
    }
}
