//! Scripts panel: Pre-request and Post-response editors with `pm.*`
//! completion and a snippets sidebar.
//!
//! The editor is the shared [`CodeEditor`] widget. Completion and snippet
//! logic is pure and lives in [`api`] and [`snippets`]; this file is the thin
//! view.

use gpui::prelude::*;
use gpui::{
    AnyView, App, Context, Entity, FontWeight, IntoElement, KeyDownEvent, Subscription, Window, div,
};
use rigel_app_core::editor::Language;
use rigel_model::{Request, Script, ScriptLang};

use super::{PanelCtx, PanelDef};
use crate::model::{Draft, DraftEvent};
use crate::theme::{font, pal, radius, s};
use crate::ui::label;
use crate::widgets::editor::{CodeEditor, Edited};

pub mod api;
pub mod assertions;
pub mod side;
pub mod snippets;
pub mod vars;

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

/// A scripts panel whose two editors are titled `labels` (collection and
/// folder settings edit setup/teardown through the same two slots).
pub fn build_labeled(
    ctx: &PanelCtx,
    labels: (&'static str, &'static str),
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    let draft = ctx.draft.clone();
    cx.new(|cx| {
        let mut p = ScriptsPanel::new(draft, window, cx);
        p.labels = labels;
        p.labeled = true;
        p
    })
    .into()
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
    labels: (&'static str, &'static str),
    pre: Entity<CodeEditor>,
    post: Entity<CodeEditor>,
    /// Language of the pre-request and post-response scripts.
    langs: (ScriptLang, ScriptLang),
    popup: Option<Popup>,
    snippets_open: bool,
    /// Sidebar mode (snippets, assertion builder, helpers).
    side: side::Side,
    assert: side::AssertForm,
    helpers: side::Helpers,
    /// The Variables (extraction rules) tab is showing.
    show_vars: bool,
    /// Input rows of the extraction rules.
    rows: Vec<vars::RuleRow>,
    /// Collection/folder settings editor: no Variables tab or builders.
    labeled: bool,
    _subs: [Subscription; 2],
}

impl ScriptsPanel {
    fn new(draft: Entity<Draft>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (pre_s, post_s) = {
            let sc = &draft.read(cx).request.scripts;
            (sc.pre_request.clone(), sc.tests.clone())
        };
        let langs = (
            pre_s.as_ref().map_or(ScriptLang::Js, |x| x.lang),
            post_s.as_ref().map_or(ScriptLang::Js, |x| x.lang),
        );
        let mk = |s: Option<Script>, cx: &mut App| {
            let lang = s.as_ref().map_or(ScriptLang::Js, |x| x.lang);
            let text = s.map(|x| x.code).unwrap_or_default();
            cx.new(|cx| CodeEditor::new(&text, editor_language(lang), cx))
        };
        let pre = mk(pre_s, cx);
        let post = mk(post_s, cx);
        let subscribe = |which: Which, input: &Entity<CodeEditor>, cx: &mut Context<Self>| {
            cx.subscribe_in(
                input,
                window,
                move |this: &mut Self, _, _: &Edited, _, cx| this.changed(which, cx),
            )
        };
        let subs = [
            subscribe(Which::Pre, &pre, cx),
            subscribe(Which::Post, &post, cx),
        ];
        let assert = side::AssertForm::new(window, cx);
        let helpers = side::Helpers::new(window, cx);
        // Screenshot runs: `RIGEL_DEMO_SCRIPTS=assert|helpers|vars|post`.
        let demo = std::env::var("RIGEL_DEMO_SCRIPTS").unwrap_or_default();
        Self {
            draft,
            which: if demo == "assert" || demo == "post" {
                Which::Post
            } else {
                Which::Pre
            },
            labels: ("Pre-request", "Post-response"),
            pre,
            post,
            langs,
            popup: None,
            snippets_open: true,
            side: match demo.as_str() {
                "assert" => side::Side::Assert,
                "helpers" => side::Side::Helpers,
                _ => side::Side::Snippets,
            },
            assert,
            helpers,
            show_vars: demo == "vars",
            rows: Vec::new(),
            labeled: false,
            _subs: subs,
        }
    }

    fn input(&self, which: Which) -> &Entity<CodeEditor> {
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
        let pre = self.pre.read(cx).text();
        let post = self.post.read(cx).text();
        let (pre_lang, post_lang) = self.langs;
        let to_script = |code: String, lang: ScriptLang| {
            (!code.trim().is_empty()).then_some(Script { lang, code })
        };
        let (pre, post) = (to_script(pre, pre_lang), to_script(post, post_lang));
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
        let ed = self.input(self.which).read(cx);
        let text = ed.text();
        let cursor = ed.caret_byte().min(text.len());
        let (start, word) = api::word_at(&text, cursor);
        // `pm.*` completions list JavaScript names only.
        let items = if self.lang(self.which) == ScriptLang::Js {
            api::suggest(word, MAX_SUGGESTIONS)
        } else {
            Vec::new()
        };
        self.popup = (!items.is_empty()).then_some(Popup {
            start,
            cursor,
            items,
            selected: 0,
        });
        cx.notify();
    }

    fn lang(&self, which: Which) -> ScriptLang {
        match which {
            Which::Pre => self.langs.0,
            Which::Post => self.langs.1,
        }
    }

    /// Switch the language of the script being edited and re-save it.
    fn set_lang(&mut self, lang: ScriptLang, cx: &mut Context<Self>) {
        if self.lang(self.which) == lang {
            return;
        }
        match self.which {
            Which::Pre => self.langs.0 = lang,
            Which::Post => self.langs.1 = lang,
        }
        let input = self.input(self.which).clone();
        input.update(cx, |ed, cx| ed.set_language(editor_language(lang), cx));
        self.popup = None;
        self.commit(cx);
        cx.notify();
    }

    fn set_which(&mut self, which: Which, cx: &mut Context<Self>) {
        self.which = which;
        self.show_vars = false;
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
        input.update(cx, |ed, cx| {
            ed.replace_bytes(popup.start..popup.cursor, item.insert, cx);
            ed.focus(window);
        });
        cx.notify();
    }

    fn insert_snippet(&mut self, code: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.input(self.which).clone();
        input.update(cx, |ed, cx| {
            let text = ed.text();
            let caret = ed.caret_byte().min(text.len());
            let ins = snippet_insert(&text, caret, code);
            ed.replace_bytes(caret..caret, &ins, cx);
            ed.focus(window);
        });
        self.popup = None;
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let has = |w: Which| match w {
            Which::Pre => !self.pre.read(cx).text().trim().is_empty(),
            Which::Post => !self.post.read(cx).text().trim().is_empty(),
        };
        let tab = |id: &'static str, text: &'static str, w: Which| {
            let on = self.which == w && !self.show_vars;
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
        let cur_lang = self.lang(self.which);
        let lang_pill = |id: &'static str, text: &'static str, l: ScriptLang| {
            let on = cur_lang == l;
            div()
                .id(id)
                .h(s(22.))
                .px(s(8.))
                .flex()
                .items_center()
                .rounded(s(5.))
                .cursor_pointer()
                .text_size(s(font::XS))
                .when(on, |d| d.bg(p.c(p.accent)).text_color(p.c(p.on_accent)))
                .when(!on, |d| {
                    d.text_color(p.c(p.muted))
                        .hover(move |h| h.text_color(p.c(p.text)).bg(p.c(p.raised)))
                })
                .focus(move |st| st.border_1().border_color(p.c(p.accent)))
                .tab_index(0)
                .on_click(cx.listener(move |this, _, _, cx| this.set_lang(l, cx)))
                .child(text)
        };
        let bar = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(4.))
            .child(tab("script-pre", self.labels.0, Which::Pre))
            .child(tab("script-post", self.labels.1, Which::Post))
            .children((!self.labeled).then(|| {
                let on = self.show_vars;
                let n = self.draft.read(cx).request.extract.len();
                div()
                    .id("script-vars")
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
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_vars = true;
                        cx.notify();
                    }))
                    .child("Variables")
                    .when(n > 0, |d| {
                        d.child(div().size(s(6.)).rounded_full().bg(p.c(p.accent)))
                    })
            }))
            .child(div().flex_1())
            .child(label("Language", p))
            .child(lang_pill("lang-js", "JavaScript", ScriptLang::Js))
            .child(lang_pill("lang-py", "Python", ScriptLang::Python))
            .child(
                crate::ui::icon_btn(
                    "script-find",
                    "Find / replace",
                    "Find and replace in this script (Cmd+F, Cmd+Opt+F)",
                    p,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    let ed = this.input(this.which).clone();
                    ed.update(cx, |e, cx| e.open_replace(window, cx));
                })),
            )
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
            .child(self.input(self.which).clone())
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
            let items = snippets::for_phase(self.which.phase(), cur_lang)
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
                        .child(format!("+  {}", sn.title))
                });
            let snippets_col = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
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
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .font_weight(FontWeight::NORMAL)
                        .child(if cur_lang == ScriptLang::Js {
                            "Type pm. for completions; Tab accepts."
                        } else {
                            "Python runs in a sandbox (no imports of files or network); no highlighting yet."
                        }),
                );
            let body = match self.side {
                side::Side::Snippets => snippets_col,
                side::Side::Assert => self.assert_side(p, cx),
                side::Side::Helpers => self.helpers_side(p, cx),
            };
            div()
                .flex()
                .flex_col()
                .flex_none()
                .w(s(268.))
                .min_h_0()
                .gap(s(8.))
                .child(self.side_tabs(p, cx))
                .child(
                    div()
                        .id("side-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(body),
                )
        });

        let main = if self.show_vars {
            self.vars_tab(p, window, cx)
        } else {
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .gap(s(12.))
                .child(editor)
                .children(sidebar)
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .p(s(14.))
            .gap(s(8.))
            .child(bar)
            .child(main)
    }
}

/// Editor highlighting for a script language. The editor has no Python
/// grammar yet, so Python is shown as plain text.
fn editor_language(lang: ScriptLang) -> Language {
    match lang {
        ScriptLang::Js => Language::JavaScript,
        ScriptLang::Python => Language::Text,
    }
}

/// Text to insert for a snippet at byte offset `caret` of `text`.
fn snippet_insert(text: &str, caret: usize, code: &str) -> String {
    let caret = caret.min(text.len());
    let caret = (0..=caret)
        .rev()
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(0);
    snippets::prepare(&text[..caret], code)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Apply a byte-range replacement the way `CodeEditor::replace_bytes` does.
    fn splice(text: &str, range: std::ops::Range<usize>, new: &str) -> String {
        format!("{}{}{}", &text[..range.start], new, &text[range.end..])
    }

    #[test]
    fn completion_replaces_the_word_before_the_caret() {
        let text = "let x = pm.environment.se";
        let cursor = text.len();
        let (start, word) = api::word_at(text, cursor);
        let items = api::suggest(word, 8);
        let item = items
            .iter()
            .find(|i| i.insert.ends_with("set("))
            .or(items.first());
        let item = item.expect("a suggestion for pm.environment.se");
        let out = splice(text, start..cursor, item.insert);
        assert!(out.starts_with("let x = "));
        assert!(out.ends_with(item.insert));
        assert!(!out.contains("se pm"));
    }

    #[test]
    fn completion_in_the_middle_keeps_the_tail() {
        let text = "pm.res\nfoo();";
        let cursor = 6;
        let (start, _) = api::word_at(text, cursor);
        let out = splice(text, start..cursor, "pm.response.json()");
        assert_eq!(out, "pm.response.json()\nfoo();");
    }

    #[test]
    fn snippet_insert_is_separated_from_existing_code() {
        let ins = snippet_insert(
            "const a = 1;",
            "const a = 1;".len(),
            "pm.test('x', () => {});",
        );
        assert!(ins.starts_with('\n'));
        assert!(ins.contains("pm.test"));
        assert_eq!(
            snippet_insert("", 0, "pm.test('x', () => {});").trim(),
            "pm.test('x', () => {});"
        );
        // A caret inside a multi-byte character falls back to a boundary.
        let _ = snippet_insert("é", 1, "x");
    }
}
