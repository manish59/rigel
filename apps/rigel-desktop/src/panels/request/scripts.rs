//! Scripts panel: Pre-request and Post-response editors with `pm.*`
//! completion and a snippets sidebar.
//!
//! The editor is gpui-component's code-editor `Input` (the lead swaps it for
//! the shared `CodeEditor` later). Completion and snippet logic is pure and
//! lives in [`api`] and [`snippets`]; this file is the thin view.

use gpui::prelude::*;
use gpui::{
    AnyView, App, Context, Entity, EntityInputHandler as _, FontWeight, IntoElement, KeyDownEvent,
    Subscription, Window, div,
};
use gpui_component::input::{Input, InputEvent, InputState};
use rigel_model::{Request, Script, ScriptLang};

use super::{PanelCtx, PanelDef};
use crate::model::{Draft, DraftEvent};
use crate::theme::{font, pal, radius, s};
use crate::ui::label;

pub mod api;
pub mod snippets;

use snippets::Phase;

/// Registration entry for this panel.
pub const DEF: PanelDef = PanelDef {
    id: "scripts",
    title: "Scripts",
    badge,
    build,
};

fn badge(r: &Request) -> Option<String> {
    (!r.scripts.is_empty()).then(|| "•".to_owned())
}

fn build(ctx: &PanelCtx, window: &mut Window, cx: &mut App) -> AnyView {
    let draft = ctx.draft.clone();
    cx.new(|cx| ScriptsPanel::new(draft, window, cx)).into()
}

const MAX_SUGGESTIONS: usize = 8;

/// Which script is being edited.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Which {
    Pre,
    Post,
}

impl Which {
    fn phase(self) -> Phase {
        match self {
            Which::Pre => Phase::Pre,
            Which::Post => Phase::Post,
        }
    }
}

/// The completion popup state.
struct Popup {
    /// Byte offset where the word being completed starts.
    start: usize,
    /// Byte offset of the cursor.
    cursor: usize,
    items: Vec<&'static api::ApiItem>,
    selected: usize,
}

/// The Scripts panel entity.
pub struct ScriptsPanel {
    draft: Entity<Draft>,
    which: Which,
    pre: Entity<InputState>,
    post: Entity<InputState>,
    popup: Option<Popup>,
    snippets_open: bool,
    _subs: [Subscription; 2],
}

impl ScriptsPanel {
    fn new(draft: Entity<Draft>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (pre_text, post_text) = {
            let sc = &draft.read(cx).request.scripts;
            (
                sc.pre_request.as_ref().map(|x| x.code.clone()),
                sc.tests.as_ref().map(|x| x.code.clone()),
            )
        };
        let mk = |text: Option<String>, ph: &'static str, window: &mut Window, cx: &mut App| {
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .code_editor("javascript")
                    .placeholder(ph)
            });
            if let Some(t) = text {
                input.update(cx, |s, cx| s.set_value(t, window, cx));
            }
            input
        };
        let pre = mk(
            pre_text,
            "// Runs before the request is sent. Try pm.environment.set(...)",
            window,
            cx,
        );
        let post = mk(
            post_text,
            "// Runs after the response arrives. Try pm.test(...)",
            window,
            cx,
        );
        let subscribe = |which: Which, input: &Entity<InputState>, cx: &mut Context<Self>| {
            cx.subscribe_in(
                input,
                window,
                move |this: &mut Self, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        this.changed(which, cx);
                    }
                },
            )
        };
        let subs = [
            subscribe(Which::Pre, &pre, cx),
            subscribe(Which::Post, &post, cx),
        ];
        Self {
            draft,
            which: Which::Pre,
            pre,
            post,
            popup: None,
            snippets_open: true,
            _subs: subs,
        }
    }

    fn input(&self, which: Which) -> &Entity<InputState> {
        match which {
            Which::Pre => &self.pre,
            Which::Post => &self.post,
        }
    }

    fn changed(&mut self, which: Which, cx: &mut Context<Self>) {
        self.commit(cx);
        if which == self.which {
            self.refresh_popup(cx);
        }
    }

    /// Push both editors' text into the draft (empty text clears the script).
    fn commit(&mut self, cx: &mut Context<Self>) {
        let pre = self.pre.read(cx).value().to_string();
        let post = self.post.read(cx).value().to_string();
        let to_script = |code: String| {
            (!code.trim().is_empty()).then_some(Script {
                lang: ScriptLang::Js,
                code,
            })
        };
        let (pre, post) = (to_script(pre), to_script(post));
        self.draft.update(cx, |d, cx| {
            if d.request.scripts.pre_request == pre && d.request.scripts.tests == post {
                return;
            }
            d.request.scripts.pre_request = pre;
            d.request.scripts.tests = post;
            d.dirty = true;
            cx.emit(DraftEvent::Edited);
            cx.notify();
        });
    }

    fn refresh_popup(&mut self, cx: &mut Context<Self>) {
        let state = self.input(self.which).read(cx);
        let text = state.value();
        let cursor = state.cursor();
        let (start, word) = api::word_at(&text, cursor);
        let items = api::suggest(word, MAX_SUGGESTIONS);
        self.popup = (!items.is_empty()).then_some(Popup {
            start,
            cursor,
            items,
            selected: 0,
        });
        cx.notify();
    }

    fn set_which(&mut self, which: Which, cx: &mut Context<Self>) {
        self.which = which;
        self.popup = None;
        cx.notify();
    }

    fn accept(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(popup) = self.popup.take() else {
            return;
        };
        let Some(item) = popup.items.get(ix) else {
            return;
        };
        let input = self.input(self.which).clone();
        input.update(cx, |st, cx| {
            let text = st.value();
            let start = api::utf16_offset(&text, popup.start);
            let end = api::utf16_offset(&text, popup.cursor);
            st.replace_text_in_range(Some(start..end), item.insert, window, cx);
            st.focus(window, cx);
        });
        cx.notify();
    }

    fn insert_snippet(&mut self, code: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.input(self.which).clone();
        input.update(cx, |st, cx| {
            let text = st.value();
            let cursor = st.cursor().min(text.len());
            let ins = snippets::prepare(&text[..cursor], code);
            st.insert(ins, window, cx);
            st.focus(window, cx);
        });
        self.popup = None;
        // `insert` does not emit Change.
        self.commit(cx);
        cx.notify();
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(popup) = self.popup.as_mut() else {
            return;
        };
        let handled = match ev.keystroke.key.as_str() {
            "down" => {
                popup.selected = (popup.selected + 1) % popup.items.len();
                true
            }
            "up" => {
                popup.selected = (popup.selected + popup.items.len() - 1) % popup.items.len();
                true
            }
            "tab" => {
                let ix = popup.selected;
                self.accept(ix, window, cx);
                true
            }
            "escape" => {
                self.popup = None;
                true
            }
            _ => false,
        };
        if handled {
            cx.stop_propagation();
            cx.notify();
        }
    }
}

impl Render for ScriptsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let has = |w: Which| match w {
            Which::Pre => !self.pre.read(cx).value().trim().is_empty(),
            Which::Post => !self.post.read(cx).value().trim().is_empty(),
        };
        let tab = |id: &'static str, text: &'static str, w: Which| {
            let on = self.which == w;
            let dot = has(w);
            div()
                .id(id)
                .h(s(26.))
                .px(s(10.))
                .flex()
                .items_center()
                .gap(s(6.))
                .rounded(s(6.))
                .cursor_pointer()
                .text_size(s(font::S))
                .border_1()
                .border_color(gpui::Hsla::transparent_black())
                .when(on, |d| d.bg(p.c(p.raised)).text_color(p.c(p.text)))
                .when(!on, |d| {
                    d.text_color(p.c(p.muted))
                        .hover(move |h| h.text_color(p.c(p.text)))
                })
                .focus(move |st| st.border_color(p.c(p.accent)))
                .tab_index(0)
                .on_click(cx.listener(move |this, _, _, cx| this.set_which(w, cx)))
                .child(text)
                .when(dot, |d| {
                    d.child(div().size(s(6.)).rounded_full().bg(p.c(p.accent)))
                })
        };
        let toggle = div()
            .id("snippets-toggle")
            .h(s(26.))
            .px(s(10.))
            .flex()
            .items_center()
            .rounded(s(6.))
            .cursor_pointer()
            .text_size(s(font::S))
            .text_color(p.c(p.muted))
            .hover(move |h| h.text_color(p.c(p.text)).bg(p.c(p.raised)))
            .focus(move |st| st.border_color(p.c(p.accent)))
            .tab_index(0)
            .on_click(cx.listener(|this, _, _, cx| {
                this.snippets_open = !this.snippets_open;
                cx.notify();
            }))
            .child(if self.snippets_open {
                "Hide snippets"
            } else {
                "Snippets"
            });
        let bar = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(4.))
            .child(tab("script-pre", "Pre-request", Which::Pre))
            .child(tab("script-post", "Post-response", Which::Post))
            .child(div().flex_1())
            .child(toggle);

        let editor = div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .rounded(s(radius::M))
            .bg(p.c(p.panel))
            .border_1()
            .border_color(p.c(p.border))
            .overflow_hidden()
            .font_family(font::MONO)
            .text_size(s(font::S + 0.5))
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                this.on_key(ev, window, cx);
            }))
            .child(
                Input::new(self.input(self.which))
                    .appearance(false)
                    .bordered(false)
                    .focus_bordered(false)
                    .h_full(),
            )
            .children(self.popup.as_ref().map(|popup| {
                let rows = popup.items.iter().enumerate().map(|(i, item)| {
                    let on = i == popup.selected;
                    div()
                        .id(("script-sug", i))
                        .flex()
                        .items_center()
                        .gap(s(10.))
                        .h(s(24.))
                        .px(s(8.))
                        .cursor_pointer()
                        .when(on, |d| d.bg(p.c(p.raised)))
                        .hover(move |h| h.bg(p.c(p.raised)))
                        .on_click(
                            cx.listener(move |this, _, window, cx| this.accept(i, window, cx)),
                        )
                        .child(div().text_color(p.c(p.text)).child(item.label.to_owned()))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_size(s(font::XS))
                                .text_color(p.c(p.faint))
                                .child(item.detail.to_owned()),
                        )
                });
                div()
                    .absolute()
                    .left(s(10.))
                    .bottom(s(10.))
                    .w(s(440.))
                    .rounded(s(radius::M))
                    .bg(p.c(p.chrome))
                    .border_1()
                    .border_color(p.c(p.border))
                    .shadow_md()
                    .py(s(3.))
                    .children(rows)
            }));

        let sidebar = self.snippets_open.then(|| {
            let items = snippets::for_phase(self.which.phase())
                .into_iter()
                .enumerate()
                .map(|(i, sn)| {
                    let code = sn.code;
                    div()
                        .id(("script-snip", i))
                        .px(s(8.))
                        .py(s(5.))
                        .rounded(s(6.))
                        .cursor_pointer()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .hover(move |h| h.bg(p.c(p.raised)).text_color(p.c(p.text)))
                        .focus(move |st| st.border_color(p.c(p.accent)))
                        .tab_index(0)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.insert_snippet(code, window, cx)
                        }))
                        .child(sn.title)
                });
            div()
                .flex()
                .flex_col()
                .flex_none()
                .w(s(210.))
                .gap(s(4.))
                .child(label("Snippets", p))
                .child(
                    div()
                        .id("script-snippets")
                        .flex()
                        .flex_col()
                        .min_h_0()
                        .overflow_y_scroll()
                        .children(items),
                )
                .child(
                    div()
                        .pt(s(6.))
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .font_weight(FontWeight::NORMAL)
                        .child("Type pm. for completions; Tab accepts."),
                )
        });

        div()
            .flex()
            .flex_col()
            .size_full()
            .p(s(14.))
            .gap(s(8.))
            .child(bar)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap(s(12.))
                    .child(editor)
                    .children(sidebar),
            )
    }
}
