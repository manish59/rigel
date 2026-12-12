//! Scripts panel: Pre-request and Post-response editors with `rigel.*` (alias `pm.*`)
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
use crate::widgets::editor::{CodeEditor, Edited};

pub mod api;
pub mod assertions;
pub mod side;
pub mod snippets;
pub mod vars;

use snippets::Phase;

/// Shown above the snippets: where script-set variables live.
pub(crate) const SCRIPT_VARS_NOTE: &str = "Values scripts set are passed to the next steps until you close Rigel; they are never saved to files.";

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

/// Settings > Scripting chose JavaScript as the language of new scripts.
static DEFAULT_JS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The language new scripts start in (Settings > Scripting; Python unless changed).
pub fn default_lang() -> ScriptLang {
    if !cfg!(feature = "python") || DEFAULT_JS.load(std::sync::atomic::Ordering::Relaxed) {
        ScriptLang::Js
    } else {
        ScriptLang::Python
    }
}

/// Set the language new scripts start in.
pub fn set_default_lang(lang: ScriptLang) {
    DEFAULT_JS.store(lang == ScriptLang::Js, std::sync::atomic::Ordering::Relaxed);
}

/// The editor language of a script slot: an existing script keeps its own,
/// an empty slot starts in `default` (the app setting).
fn initial_lang(script: Option<&Script>, default: ScriptLang) -> ScriptLang {
    script.map_or(default, |s| s.lang)
}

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
    /// Side panel choice made with the toggle; `None` follows the width.
    side_pref: Option<bool>,
    /// Last measured container width (px).
    avail: Option<f32>,
    /// The language dropdown is open.
    lang_menu_open: bool,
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
        let default = default_lang();
        let langs = (
            initial_lang(pre_s.as_ref(), default),
            initial_lang(post_s.as_ref(), default),
        );
        let mk = |s: Option<Script>, cx: &mut App| {
            let lang = initial_lang(s.as_ref(), default);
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
            side_pref: None,
            avail: None,
            lang_menu_open: false,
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
        // `rigel.*` / `pm.*` completions list JavaScript names only.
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
        let this = cx.entity();
        let avail = self
            .avail
            .unwrap_or_else(|| f32::from(window.viewport_size().width));
        let layout = side_layout(avail, self.side_pref);
        let cur_lang = self.lang(self.which);

        // Row 1: phase tabs (may clip) and the compact tool group (never shrinks).
        let phase_tab = |id: &'static str, text: &'static str, w: Which| {
            let on = self.which == w && !self.show_vars;
            let dot = !match w {
                Which::Pre => self.pre.read(cx).text(),
                Which::Post => self.post.read(cx).text(),
            }
            .trim()
            .is_empty();
            crate::ui::tab(id, text, on, None, p)
                .flex_none()
                .on_click(cx.listener(move |this, _, _, cx| this.set_which(w, cx)))
                .when(dot, |d| {
                    d.child(div().size(s(6.)).rounded_full().bg(p.c(p.accent)))
                })
        };
        let tabs = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .overflow_hidden()
            .child(phase_tab("script-pre", self.labels.0, Which::Pre))
            .child(phase_tab("script-post", self.labels.1, Which::Post))
            .children((!self.labeled).then(|| {
                let n = self.draft.read(cx).request.extract.len();
                crate::ui::tab("script-vars", "Variables", self.show_vars, Some(n), p)
                    .flex_none()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_vars = true;
                        cx.notify();
                    }))
            }));

        let lang_open = self.lang_menu_open;
        let lang_pill = crate::qa::idiv("script-lang")
            .debug_selector(|| "script-lang".into())
            .flex()
            .flex_none()
            .items_center()
            .gap(s(4.))
            .h(s(26.))
            .px(s(8.))
            .rounded(s(radius::M))
            .border_1()
            .border_color(if lang_open {
                p.c(p.accent)
            } else {
                p.c(p.border)
            })
            .bg(p.c(p.panel))
            .cursor_pointer()
            .text_size(s(font::S))
            .font_weight(FontWeight::MEDIUM)
            .text_color(p.c(p.text))
            .hover(move |h| h.border_color(p.c(p.accent)))
            .focus(move |st| st.border_color(p.c(p.accent)))
            .tab_index(0)
            .tooltip(crate::ui::tip("Script language"))
            .on_click(cx.listener(|this, _, _, cx| {
                this.lang_menu_open = !this.lang_menu_open;
                cx.notify();
            }))
            .child(lang_short(cur_lang))
            .child(crate::ui::icon("chevron-down", 13.0, p.c(p.muted)));
        let lang_menu = lang_open.then(|| {
            let mut list = div()
                .absolute()
                .top(s(30.))
                .right(gpui::px(0.))
                .w(s(160.))
                .p(s(4.))
                .rounded(s(radius::L))
                .bg(p.c(p.panel))
                .border_1()
                .border_color(p.c(p.border))
                .shadow_lg()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.lang_menu_open = false;
                    cx.notify();
                }));
            for (i, l) in [ScriptLang::Python, ScriptLang::Js].into_iter().enumerate() {
                let check = (l == cur_lang).then_some("check");
                list = list.child(
                    crate::ui::menu_item(
                        ("script-lang-item", i),
                        check,
                        lang_long(l),
                        None,
                        false,
                        p,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.lang_menu_open = false;
                        this.set_lang(l, cx);
                    })),
                );
            }
            gpui_component::layer::deferred(list).with_priority(10)
        });
        let side_on = layout != SideLayout::Hidden;
        let tools = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(s(4.))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .child(lang_pill)
                    .children(lang_menu),
            )
            .child(
                crate::ui::icon_btn(
                    "script-find",
                    "@search",
                    format!(
                        "Find and replace in this script ({}F)",
                        crate::ui::mod_key()
                    ),
                    p,
                )
                .debug_selector(|| "script-find".into())
                .flex_none()
                .on_click(cx.listener(|this, _, window, cx| {
                    let ed = this.input(this.which).clone();
                    ed.update(cx, |e, cx| e.open_replace(window, cx));
                })),
            )
            .child(
                crate::ui::icon_btn(
                    "snippets-toggle",
                    if side_on {
                        "@panel-right-close"
                    } else {
                        "@panel-right-open"
                    },
                    if side_on {
                        "Hide the side panel"
                    } else {
                        "Show snippets, assertions and helpers"
                    },
                    p,
                )
                .debug_selector(|| "snippets-toggle".into())
                .flex_none()
                .when(side_on, |d| d.bg(p.c(p.raised)).text_color(p.c(p.text)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.side_pref = Some(!side_on);
                    cx.notify();
                })),
            );
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(s(8.))
            .h(s(34.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .child(tabs)
            .child(tools);

        let editor = div()
            .relative()
            .flex_1()
            .min_w(s(EDITOR_MIN_W))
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
                    crate::qa::idiv(("script-sug", i))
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

        let sidebar = side_on.then(|| {
            let items = snippets::for_phase(self.which.phase(), cur_lang)
                .into_iter()
                .enumerate()
                .map(|(i, sn)| {
                    let code = sn.code;
                    crate::qa::idiv(("script-snip", i))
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
                .gap(s(4.))
                // First, so a long snippet list never pushes it out of sight.
                .child(
                    crate::qa::idiv("script-vars-note")
                        .pb(s(4.))
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .font_weight(FontWeight::NORMAL)
                        .child(SCRIPT_VARS_NOTE),
                )
                .child(crate::qa::idiv("script-snippets").flex().flex_col().children(items))
                .child(
                    div()
                        .pt(s(6.))
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .font_weight(FontWeight::NORMAL)
                        .child(if cur_lang == ScriptLang::Js {
                            "Type rigel. (or pm.) for completions; Tab accepts."
                        } else {
                            "Python runs in a sandbox (no imports of files or network); no highlighting yet."
                        }),
                );
            let body = match self.side {
                side::Side::Snippets => snippets_col,
                side::Side::Assert => self.assert_side(p, cx),
                side::Side::Helpers => self.helpers_side(p, cx),
            };
            let side_ix = match self.side {
                side::Side::Snippets => 0,
                side::Side::Assert => 1,
                side::Side::Helpers => 2,
            };
            let seg_this = this.clone();
            let panel = div()
                .flex()
                .flex_col()
                .flex_none()
                .w(s(SIDE_W))
                .min_h_0()
                .gap(s(8.))
                .p(s(10.))
                .rounded(s(radius::M))
                .bg(p.c(p.panel))
                .border_1()
                .border_color(p.c(p.border))
                .child(
                    div().flex().flex_none().child(crate::ui::segmented(
                        "side-seg",
                        &["Snippets", "Assert", "Helpers"],
                        side_ix,
                        p,
                        move |i, _, cx| {
                            let m = [
                                side::Side::Snippets,
                                side::Side::Assert,
                                side::Side::Helpers,
                            ][i.min(2)];
                            seg_this.update(cx, |t, cx| t.set_side(m, cx));
                        },
                    )),
                )
                .child(
                    div().flex_1().min_h_0().child(crate::ui::vscroll(
                        "side-scroll",
                        window,
                        cx,
                        div().flex().flex_col().pr(s(6.)).pb(s(4.)).child(body),
                    )),
                );
            if layout == SideLayout::Overlay {
                div()
                    .absolute()
                    .top_0()
                    .right_0()
                    .bottom_0()
                    .flex()
                    .occlude()
                    .shadow_lg()
                    .child(panel)
            } else {
                panel
            }
        });

        let measure = {
            let entity = this.clone();
            gpui::canvas(
                move |bounds, window, cx| {
                    let w = f32::from(bounds.size.width);
                    if side_collapsed(w) != side_collapsed(avail) {
                        let entity = entity.clone();
                        window.defer(cx, move |_, cx| {
                            entity.update(cx, |t, cx| {
                                t.avail = Some(w);
                                cx.notify();
                            });
                        });
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full()
        };
        let main = if self.show_vars {
            self.vars_tab(p, window, cx)
        } else {
            div()
                .relative()
                .flex()
                .flex_1()
                .min_h_0()
                .gap(s(12.))
                .child(editor)
                .children(sidebar)
                .into_any_element()
        };
        div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .p(s(14.))
            .gap(s(10.))
            .child(measure)
            .child(bar)
            .child(main)
    }
}

/// Width of the side panel (Snippets / Assert / Helpers).
const SIDE_W: f32 = 296.;
/// Minimum width of the editor card.
const EDITOR_MIN_W: f32 = 320.;
/// Below this panel width the side panel starts hidden and opens as an overlay.
const SIDE_COLLAPSE_W: f32 = 760.;

/// How the side panel is shown.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SideLayout {
    /// Not shown.
    Hidden,
    /// Docked beside the editor.
    Docked,
    /// Floating over the editor (narrow containers).
    Overlay,
}

/// Whether a container `avail` px wide is too narrow to dock the side panel.
fn side_collapsed(avail: f32) -> bool {
    avail < SIDE_COLLAPSE_W
}

/// Side panel placement: `pref` is the user's toggle choice, if any; without
/// one the panel is docked on wide containers and hidden on narrow ones.
fn side_layout(avail: f32, pref: Option<bool>) -> SideLayout {
    match (
        pref.unwrap_or(!side_collapsed(avail)),
        side_collapsed(avail),
    ) {
        (false, _) => SideLayout::Hidden,
        (true, false) => SideLayout::Docked,
        (true, true) => SideLayout::Overlay,
    }
}

fn lang_short(l: ScriptLang) -> &'static str {
    match l {
        ScriptLang::Js => "JS",
        ScriptLang::Python => "Py",
    }
}

fn lang_long(l: ScriptLang) -> &'static str {
    match l {
        ScriptLang::Js => "JavaScript",
        ScriptLang::Python => "Python",
    }
}

/// Editor highlighting for a script language.
fn editor_language(lang: ScriptLang) -> Language {
    match lang {
        ScriptLang::Js => Language::JavaScript,
        ScriptLang::Python => Language::Python,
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

    #[test]
    fn side_panel_collapses_below_the_threshold() {
        assert_eq!(side_layout(1000., None), SideLayout::Docked);
        assert_eq!(side_layout(759., None), SideLayout::Hidden);
        // The toggle opens it as an overlay when narrow, and hides it when wide.
        assert_eq!(side_layout(700., Some(true)), SideLayout::Overlay);
        assert_eq!(side_layout(1000., Some(false)), SideLayout::Hidden);
        assert_eq!(side_layout(1000., Some(true)), SideLayout::Docked);
    }

    struct Host(Entity<ScriptsPanel>, f32);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(gpui::px(self.1))
                .h(gpui::px(520.))
                .child(self.0.clone())
        }
    }

    fn open_panel(
        cx: &mut gpui::TestAppContext,
        width: f32,
    ) -> (Entity<ScriptsPanel>, &mut gpui::VisualTestContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::set_dark(cx, true);
        });
        let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<ScriptsPanel>>>> =
            Default::default();
        let s2 = slot.clone();
        let window = cx.add_window(move |window, cx| {
            let draft = cx.new(|_| Draft::new(Request::default(), false));
            let panel = cx.new(|cx| ScriptsPanel::new(draft, window, cx));
            *s2.borrow_mut() = Some(panel.clone());
            Host(panel, width)
        });
        let panel = slot.borrow().clone().unwrap();
        let vcx = gpui::VisualTestContext::from_window(window.into(), cx).into_mut();
        vcx.run_until_parked();
        (panel, vcx)
    }

    fn header_boxes(cx: &mut gpui::VisualTestContext) -> Vec<gpui::Bounds<gpui::Pixels>> {
        ["script-lang", "script-find", "snippets-toggle"]
            .into_iter()
            .map(|id| {
                cx.debug_bounds(id)
                    .unwrap_or_else(|| panic!("{id} not laid out"))
            })
            .collect()
    }

    #[gpui::test]
    async fn header_controls_do_not_overlap_at_700_and_1000(cx: &mut gpui::TestAppContext) {
        for width in [700., 1000.] {
            let (_panel, vcx) = open_panel(cx, width);
            vcx.run_until_parked();
            let boxes = header_boxes(vcx);
            for (i, a) in boxes.iter().enumerate() {
                assert!(a.size.width > gpui::px(0.) && a.size.height > gpui::px(0.));
                assert!(
                    a.right() <= gpui::px(width) && a.left() >= gpui::px(0.),
                    "control {i} leaves the {width}px header"
                );
                for b in boxes.iter().skip(i + 1) {
                    assert!(!a.intersects(b), "header controls overlap at {width}px");
                }
            }
        }
    }

    #[test]
    fn new_scripts_start_in_the_default_language_and_existing_keep_theirs() {
        let js = Script {
            lang: ScriptLang::Js,
            code: "pm.test('x', () => {});".into(),
        };
        // An empty slot takes the setting; switching the setting switches it.
        assert_eq!(initial_lang(None, ScriptLang::Python), ScriptLang::Python);
        assert_eq!(initial_lang(None, ScriptLang::Js), ScriptLang::Js);
        // An existing script keeps its language whatever the setting says.
        assert_eq!(initial_lang(Some(&js), ScriptLang::Python), ScriptLang::Js);
        // A script file without `lang` still reads as JavaScript.
        let old: Script = toml::from_str("code = \"pm.test()\"").unwrap();
        assert_eq!(initial_lang(Some(&old), ScriptLang::Python), ScriptLang::Js);
        // The app default is Python in a build with Python.
        if cfg!(feature = "python") {
            assert_eq!(ScriptLang::Python, {
                let s = crate::model::Settings::default();
                s.default_script_lang
            });
        }
    }

    #[gpui::test]
    async fn language_dropdown_switches_the_script_language(cx: &mut gpui::TestAppContext) {
        let (panel, vcx) = open_panel(cx, 1000.);
        assert_eq!(
            panel.read_with(vcx, |p, _| p.lang(Which::Pre)),
            default_lang()
        );
        let pill = vcx.debug_bounds("script-lang").unwrap();
        vcx.simulate_click(pill.center(), gpui::Modifiers::default());
        assert!(panel.read_with(vcx, |p, _| p.lang_menu_open));
        // The second menu row is JavaScript.
        let item = pill.center() + gpui::point(gpui::px(-40.), gpui::px(30. + 4. + 28. + 14.));
        vcx.simulate_click(item, gpui::Modifiers::default());
        assert_eq!(
            panel.read_with(vcx, |p, _| p.lang(Which::Pre)),
            ScriptLang::Js
        );
        assert!(!panel.read_with(vcx, |p, _| p.lang_menu_open));
    }
}
