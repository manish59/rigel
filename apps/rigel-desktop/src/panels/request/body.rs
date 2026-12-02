//! Body panel: mode picker (none, form-data, x-www-form-urlencoded, raw,
//! binary, GraphQL) over the shared draft. Raw and GraphQL use the
//! [`CodeEditor`]; the tables follow the Params panel. Switching modes keeps
//! every mode's content (`rigel_app_core::state::body`).

mod graphql;
mod graphql_plan;
mod plan;

use std::path::{Path, PathBuf};

use gpui::prelude::*;
use gpui::{
    AnyView, App, Context, ElementId, Entity, IntoElement, Stateful, Subscription, Window, div,
};
use gpui_component::input::{Input, InputEvent, InputState};
use rigel_app_core::state::body::{
    BodyMode, BodyStore, RawLanguage, set_raw_language, switch_mode,
};
use rigel_model::{Body, KeyValue, MultipartPart};

use self::plan::{
    Placed, RAW_LANGUAGES, can_beautify, editor_language, finish_outside, graphql_variables,
    language_label, place_file, set_part_kind, set_raw_text, unresolved_files,
};
use super::{PanelCtx, PanelDef};
use crate::model::{Draft, DraftEvent, human_size};
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{empty_state, icon_btn, label};
use crate::widgets::editor::{CodeEditor, Edited as EditorEdited};
use crate::widgets::file_pick::{Placement, file_size_label, pick_files};

/// Registration entry for this panel.
pub const DEF: PanelDef = PanelDef {
    id: "body",
    title: "Body",
    badge: |r| (!r.body.is_none()).then(|| "•".to_owned()),
    build,
};

fn build(ctx: &PanelCtx, window: &mut Window, cx: &mut App) -> AnyView {
    let draft = ctx.draft.clone();
    let root = ctx.root.clone();
    cx.new(|cx| BodyPanel::new(draft, root, window, cx)).into()
}

/// One row of a form or multipart table.
struct TRow {
    enabled: bool,
    key: Entity<InputState>,
    value: Entity<InputState>,
    /// `Some` for a multipart file part (possibly empty = not chosen yet).
    file: Option<String>,
    description: Option<String>,
    _subs: [Subscription; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileTarget {
    Part(usize),
    Binary,
}

/// The Body panel entity.
pub struct BodyPanel {
    draft: Entity<Draft>,
    root: Option<PathBuf>,
    store: BodyStore,
    mode: BodyMode,
    last_lang: RawLanguage,
    editor: Option<Entity<CodeEditor>>,
    gql: Option<(Entity<CodeEditor>, Entity<CodeEditor>)>,
    gql_view: Option<Entity<graphql::GraphqlView>>,
    rows: Vec<TRow>,
    /// A picked file outside the collection waiting for the user's choice.
    ask: Option<(FileTarget, PathBuf)>,
    note: Option<String>,
    summary: String,
    ed_subs: Vec<Subscription>,
    _sub: Subscription,
}

impl BodyPanel {
    fn new(
        draft: Entity<Draft>,
        root: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sub = cx.subscribe_in(
            &draft,
            window,
            |this: &mut Self, draft, _: &DraftEvent, window, cx| {
                // Something else changed the body kind (e.g. the tab was
                // reloaded): follow it.
                if BodyMode::of(&draft.read(cx).request.body) != this.mode {
                    this.rebuild(window, cx);
                }
            },
        );
        let mode = BodyMode::of(&draft.read(cx).request.body);
        let mut this = Self {
            draft,
            root,
            store: BodyStore::default(),
            mode,
            last_lang: RawLanguage::Json,
            editor: None,
            gql: None,
            gql_view: None,
            rows: Vec::new(),
            ask: None,
            note: None,
            summary: String::new(),
            ed_subs: Vec::new(),
            _sub: sub,
        };
        this.rebuild(window, cx);
        this
    }

    /// Recreate the widgets for the draft's current body.
    fn rebuild(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor = None;
        self.gql = None;
        self.gql_view = None;
        self.rows.clear();
        self.ed_subs.clear();
        self.ask = None;
        self.note = None;
        let body = self.draft.read(cx).request.body.clone();
        self.mode = BodyMode::of(&body);
        match body {
            Body::Json { text } | Body::Raw { text, .. } => {
                if let BodyMode::Raw(l) = self.mode {
                    self.last_lang = l;
                }
                let lang = editor_language(self.last_lang);
                let ed = cx.new(|cx| CodeEditor::new(&text, lang, cx));
                self.ed_subs.push(cx.subscribe(
                    &ed,
                    |this: &mut Self, ed, _: &EditorEdited, cx| {
                        let text = ed.read(cx).text();
                        this.write_body(cx, |b| {
                            set_raw_text(b, text);
                        });
                    },
                ));
                self.editor = Some(ed);
            }
            Body::Graphql { query, variables } => {
                let q = cx.new(|cx| {
                    CodeEditor::new(&query, rigel_app_core::editor::Language::GraphQl, cx)
                });
                let v = cx.new(|cx| {
                    CodeEditor::new(
                        variables.as_deref().unwrap_or(""),
                        rigel_app_core::editor::Language::Json,
                        cx,
                    )
                });
                for ed in [&q, &v] {
                    self.ed_subs.push(
                        cx.subscribe(ed, |this: &mut Self, _, _: &EditorEdited, cx| {
                            this.commit_graphql(cx)
                        }),
                    );
                }
                let draft = self.draft.clone();
                self.gql_view =
                    Some(cx.new(|cx| {
                        graphql::GraphqlView::new(draft, q.clone(), v.clone(), window, cx)
                    }));
                self.gql = Some((q, v));
            }
            Body::FormUrlencoded { fields } => {
                for f in &fields {
                    let row = self.make_row(
                        &f.key,
                        &f.value,
                        None,
                        f.enabled,
                        f.description.clone(),
                        window,
                        cx,
                    );
                    self.rows.push(row);
                }
            }
            Body::Multipart { parts } => {
                for p in &parts {
                    let row = self.make_row(
                        &p.key,
                        &p.value,
                        p.file.clone(),
                        p.enabled,
                        None,
                        window,
                        cx,
                    );
                    self.rows.push(row);
                }
            }
            Body::None | Body::Binary { .. } => {}
        }
        self.refresh_summary(cx);
        cx.notify();
    }

    fn refresh_summary(&mut self, cx: &mut Context<Self>) {
        let body = &self.draft.read(cx).request.body;
        self.summary = match body {
            Body::Multipart { .. } | Body::Binary { .. } => summarize(body, self.root.as_deref()),
            _ => String::new(),
        };
    }

    /// Mutate the draft's body and mark the tab dirty.
    fn write_body(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Body)) {
        self.draft.update(cx, |d, cx| {
            f(&mut d.request.body);
            d.dirty = true;
            cx.emit(DraftEvent::Edited);
            cx.notify();
        });
    }

    fn set_mode(&mut self, mode: BodyMode, window: &mut Window, cx: &mut Context<Self>) {
        if mode == self.mode {
            return;
        }
        let store = &mut self.store;
        let draft = self.draft.clone();
        draft.update(cx, |d, cx| {
            switch_mode(&mut d.request.body, store, mode);
            d.dirty = true;
            cx.emit(DraftEvent::Edited);
            cx.notify();
        });
        self.rebuild(window, cx);
    }

    fn set_language(&mut self, lang: RawLanguage, cx: &mut Context<Self>) {
        self.last_lang = lang;
        self.mode = BodyMode::Raw(lang);
        self.write_body(cx, |b| set_raw_language(b, lang));
        if let Some(ed) = &self.editor {
            ed.update(cx, |e, cx| e.set_language(editor_language(lang), cx));
        }
        cx.notify();
    }

    fn beautify(&mut self, cx: &mut Context<Self>) {
        if let Some(ed) = &self.editor {
            let _ = ed.update(cx, |e, cx| e.beautify(cx));
        }
    }

    fn commit_graphql(&mut self, cx: &mut Context<Self>) {
        let Some((q, v)) = &self.gql else { return };
        let query = q.read(cx).text();
        let variables = graphql_variables(&v.read(cx).text());
        self.write_body(cx, |b| {
            *b = Body::Graphql { query, variables };
        });
    }

    // ---- tables ----------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn make_row(
        &self,
        key: &str,
        value: &str,
        file: Option<String>,
        enabled: bool,
        description: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> TRow {
        let mk = |ph: &'static str, text: &str, window: &mut Window, cx: &mut Context<Self>| {
            let text = text.to_owned();
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(ph));
            input.update(cx, |s, cx| s.set_value(text, window, cx));
            let sub = cx.subscribe(&input, |this: &mut Self, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.commit_table(cx);
                }
            });
            (input, sub)
        };
        let (k, s1) = mk("Key", key, window, cx);
        let (v, s2) = mk("Value", value, window, cx);
        TRow {
            enabled,
            key: k,
            value: v,
            file,
            description,
            _subs: [s1, s2],
        }
    }

    /// Push the table's rows into the draft.
    fn commit_table(&mut self, cx: &mut Context<Self>) {
        let rows = &self.rows;
        let text = |i: &Entity<InputState>, cx: &App| i.read(cx).value().to_string();
        let body = match self.mode {
            BodyMode::FormUrlencoded => Body::FormUrlencoded {
                fields: rows
                    .iter()
                    .map(|r| {
                        let mut kv = KeyValue::new(text(&r.key, cx), text(&r.value, cx));
                        kv.enabled = r.enabled;
                        kv.description = r.description.clone();
                        kv
                    })
                    .collect(),
            },
            BodyMode::Multipart => Body::Multipart {
                parts: rows
                    .iter()
                    .map(|r| MultipartPart {
                        key: text(&r.key, cx),
                        value: text(&r.value, cx),
                        file: r.file.clone(),
                        enabled: r.enabled,
                        ..MultipartPart::text("", "")
                    })
                    .collect(),
            },
            _ => return,
        };
        if self.draft.read(cx).request.body != body {
            self.write_body(cx, |b| *b = body);
        }
        self.refresh_summary(cx);
        cx.notify();
    }

    fn add_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.make_row("", "", None, true, None, window, cx);
        let key = row.key.clone();
        self.rows.push(row);
        self.commit_table(cx);
        key.update(cx, |s, cx| s.focus(window, cx));
    }

    fn remove_row(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.rows.len() {
            self.rows.remove(ix);
            self.commit_table(cx);
        }
    }

    fn toggle_row(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(r) = self.rows.get_mut(ix) {
            r.enabled = !r.enabled;
            self.commit_table(cx);
        }
    }

    fn toggle_kind(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(r) = self.rows.get_mut(ix) {
            let mut part = MultipartPart {
                key: String::new(),
                value: String::new(),
                file: r.file.take(),
                enabled: true,
                ..MultipartPart::text("", "")
            };
            let was_file = part.file.is_some();
            set_part_kind(&mut part, !was_file);
            r.file = part.file;
            self.commit_table(cx);
        }
    }

    // ---- files -----------------------------------------------------------

    fn pick(&mut self, target: FileTarget, cx: &mut Context<Self>) {
        let fut = pick_files(cx, false, "Choose file");
        cx.spawn(async move |this, cx| {
            if let Some(path) = fut.await.and_then(|v| v.into_iter().next()) {
                this.update(cx, |this, cx| this.picked(target, path, cx))
                    .ok();
            }
        })
        .detach();
    }

    fn picked(&mut self, target: FileTarget, path: PathBuf, cx: &mut Context<Self>) {
        self.note = None;
        match place_file(self.root.as_deref(), &path) {
            Placed::Relative(rel) => self.assign_file(target, rel, cx),
            Placed::Ask(p) => self.ask = Some((target, p)),
            Placed::Absolute(abs) => {
                self.note = Some(OUTSIDE_NOTE.to_owned());
                self.assign_file(target, abs, cx);
            }
        }
        cx.notify();
    }

    fn choose_placement(&mut self, how: Placement, cx: &mut Context<Self>) {
        let Some((target, picked)) = self.ask.take() else {
            return;
        };
        let Some(root) = self.root.clone() else {
            return;
        };
        let task = cx.background_spawn(async move { finish_outside(&root, &picked, how) });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            this.update(cx, |this, cx| {
                match res {
                    Ok((stored, opt_in)) => {
                        this.note = opt_in.then(|| OUTSIDE_NOTE.to_owned());
                        this.assign_file(target, stored, cx);
                    }
                    Err(e) => this.note = Some(format!("Could not copy the file: {e}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn assign_file(&mut self, target: FileTarget, stored: String, cx: &mut Context<Self>) {
        match target {
            FileTarget::Part(i) => {
                if let Some(r) = self.rows.get_mut(i) {
                    r.file = Some(stored);
                    self.commit_table(cx);
                }
            }
            FileTarget::Binary => {
                self.write_body(cx, |b| *b = Body::Binary { path: stored });
                self.refresh_summary(cx);
            }
        }
    }

    // ---- render pieces ---------------------------------------------------

    fn mode_bar(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let raw = BodyMode::Raw(self.last_lang);
        let modes: [(&str, BodyMode); 6] = [
            ("none", BodyMode::None),
            ("form-data", BodyMode::Multipart),
            ("x-www-form-urlencoded", BodyMode::FormUrlencoded),
            ("raw", raw),
            ("binary", BodyMode::Binary),
            ("GraphQL", BodyMode::Graphql),
        ];
        let cur = self.mode;
        div().flex().items_center().flex_wrap().gap(s(4.)).children(
            modes.into_iter().enumerate().map(move |(i, (name, m))| {
                let on = std::mem::discriminant(&cur) == std::mem::discriminant(&m);
                chip(("body-mode", i), name, on, p)
                    .on_click(cx.listener(move |this, _, window, cx| this.set_mode(m, window, cx)))
            }),
        )
    }

    fn raw_bar(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let cur = self.last_lang;
        let chips: Vec<_> = RAW_LANGUAGES
            .into_iter()
            .enumerate()
            .map(|(i, l)| {
                chip(("body-lang", i), language_label(l), l == cur, p)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_language(l, cx)))
            })
            .collect();
        div()
            .flex()
            .items_center()
            .gap(s(4.))
            .children(chips)
            .child(div().flex_1())
            .when(can_beautify(cur), |d| {
                d.child(
                    icon_btn("body-beautify", "Beautify", "Beautify (⌥⇧F)", p)
                        .on_click(cx.listener(|this, _, _, cx| this.beautify(cx))),
                )
            })
            .child(
                icon_btn("body-find", "Find", "Find and replace (⌘F)", p).on_click(cx.listener(
                    |this, _, window, cx| {
                        if let Some(ed) = &this.editor {
                            ed.update(cx, |e, cx| e.open_find(window, cx));
                        }
                    },
                )),
            )
    }

    fn table(&self, multipart: bool, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows.iter().enumerate().map(|(i, r)| {
            let on = r.enabled;
            let is_file = r.file.is_some();
            let mut row = div()
                .flex()
                .items_center()
                .gap(s(8.))
                .h(s(34.))
                .child(
                    div()
                        .id(("body-on", i))
                        .size(s(16.))
                        .flex_none()
                        .rounded(s(4.))
                        .border_1()
                        .border_color(if on { p.c(p.accent) } else { p.c(p.faint) })
                        .when(on, |d| d.bg(p.c(p.accent)))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(s(10.))
                        .text_color(p.c(p.on_accent))
                        .tab_index(0)
                        .focus(move |st| st.border_color(p.c(p.text)))
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_row(i, cx)))
                        .child(if on { "✓" } else { "" }),
                )
                .child(cell(&r.key, on, p, true));
            if multipart {
                row = row.child(
                    icon_btn(
                        ("body-kind", i),
                        if is_file { "File" } else { "Text" },
                        "Switch between a text field and a file",
                        p,
                    )
                    .w(s(52.))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_kind(i, cx))),
                );
            }
            row = match &r.file {
                Some(f) => row
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h(s(30.))
                            .px(s(8.))
                            .flex()
                            .items_center()
                            .overflow_hidden()
                            .rounded(s(radius::M))
                            .border_1()
                            .border_color(p.c(p.border))
                            .font_family(font::MONO)
                            .text_size(s(font::S + 0.5))
                            .text_color(if f.is_empty() {
                                p.c(p.faint)
                            } else {
                                p.c(p.text)
                            })
                            .when(!on, |d| d.opacity(0.55))
                            .child(if f.is_empty() {
                                "No file chosen".to_owned()
                            } else {
                                f.clone()
                            }),
                    )
                    .child(
                        icon_btn(("body-choose", i), "Choose…", "Choose a file", p).on_click(
                            cx.listener(move |this, _, _, cx| this.pick(FileTarget::Part(i), cx)),
                        ),
                    ),
                None => row.child(cell(&r.value, on, p, false)),
            };
            row.child(
                icon_btn(("body-del", i), "✕", "Remove", p)
                    .on_click(cx.listener(move |this, _, _, cx| this.remove_row(i, cx))),
            )
        });
        div()
            .flex()
            .flex_col()
            .size_full()
            .gap(s(6.))
            .child(
                div()
                    .id("body-rows")
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows),
            )
            .child(
                div()
                    .id("body-add")
                    .flex()
                    .items_center()
                    .w(s(110.))
                    .h(s(28.))
                    .px(s(10.))
                    .rounded(s(radius::M))
                    .border_1()
                    .border_color(p.c(p.border))
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .cursor_pointer()
                    .hover(move |st| st.bg(p.c(p.raised)).text_color(p.c(p.text)))
                    .focus(move |st| st.border_color(p.c(p.accent)))
                    .tab_index(0)
                    .on_click(cx.listener(|this, _, window, cx| this.add_row(window, cx)))
                    .child(if multipart {
                        "+ Add part"
                    } else {
                        "+ Add field"
                    }),
            )
    }

    fn binary_view(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let path = match &self.draft.read(cx).request.body {
            Body::Binary { path } => path.clone(),
            _ => String::new(),
        };
        div()
            .flex()
            .flex_col()
            .gap(s(10.))
            .child(label("File sent as the request body", p))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h(s(30.))
                            .px(s(8.))
                            .flex()
                            .items_center()
                            .overflow_hidden()
                            .rounded(s(radius::M))
                            .border_1()
                            .border_color(p.c(p.border))
                            .font_family(font::MONO)
                            .text_size(s(font::S + 0.5))
                            .text_color(if path.is_empty() {
                                p.c(p.faint)
                            } else {
                                p.c(p.text)
                            })
                            .child(if path.is_empty() {
                                "No file chosen".to_owned()
                            } else {
                                path
                            }),
                    )
                    .child(
                        icon_btn("body-bin-choose", "Choose file…", "Choose a file", p).on_click(
                            cx.listener(|this, _, _, cx| this.pick(FileTarget::Binary, cx)),
                        ),
                    )
                    .child(
                        icon_btn("body-bin-clear", "Clear", "Remove the file", p).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.write_body(cx, |b| {
                                    *b = Body::Binary {
                                        path: String::new(),
                                    }
                                });
                                this.refresh_summary(cx);
                                cx.notify();
                            }),
                        ),
                    ),
            )
    }

    fn ask_bar(&self, p: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let (_, path) = self.ask.as_ref()?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Some(
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .p(s(8.))
                .rounded(s(radius::M))
                .border_1()
                .border_color(p.c(p.warn))
                .text_size(s(font::S))
                .text_color(p.c(p.text))
                .child(
                    div()
                        .flex_1()
                        .child(format!("{name} is outside the collection.")),
                )
                .child(
                    icon_btn(
                        "body-copy-in",
                        "Copy into collection (recommended)",
                        "Keeps the request portable",
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.choose_placement(Placement::CopyIntoCollection, cx)
                    })),
                )
                .child(
                    icon_btn(
                        "body-abs",
                        "Reference absolute path",
                        "Needs the outside-files opt-in",
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.choose_placement(Placement::AbsoluteReference, cx)
                    })),
                )
                .child(
                    icon_btn("body-ask-cancel", "✕", "Cancel", p).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.ask = None;
                            cx.notify();
                        },
                    )),
                ),
        )
    }
}

use gpui::Div;

const OUTSIDE_NOTE: &str = "References a file by absolute path: sending needs the outside-files opt-in. Copying it into the collection keeps the request portable.";

/// A selectable segment.
fn chip(id: impl Into<ElementId>, text: &str, on: bool, p: Palette) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .h(s(26.))
        .px(s(10.))
        .rounded(s(radius::M))
        .border_1()
        .border_color(if on { p.c(p.accent) } else { p.c(p.border) })
        .bg(if on {
            p.c(p.raised)
        } else {
            gpui::Hsla::transparent_black()
        })
        .text_size(s(font::S))
        .text_color(if on { p.c(p.text) } else { p.c(p.muted) })
        .cursor_pointer()
        .hover(move |st| st.bg(p.c(p.raised)).text_color(p.c(p.text)))
        .focus(move |st| st.border_color(p.c(p.accent)))
        .tab_index(0)
        .child(text.to_owned())
}

fn cell(input: &Entity<InputState>, on: bool, p: Palette, key: bool) -> impl IntoElement {
    crate::ui::kv_col(
        div(),
        if key {
            crate::ui::KvCol::Key
        } else {
            crate::ui::KvCol::Value
        },
    )
    .h(s(30.))
    .px(s(8.))
    .rounded(s(radius::M))
    .bg(p.c(p.panel))
    .border_1()
    .border_color(p.c(p.border))
    .font_family(font::MONO)
    .text_size(s(font::S + 0.5))
    .when(!on, |d| d.opacity(0.55))
    .child(
        Input::new(input)
            .appearance(false)
            .bordered(false)
            .focus_bordered(false),
    )
}

/// One-line description of a body, e.g.
/// `form-data · 3 fields · 1 file: avatar.png (24 KB)`.
pub fn summarize(body: &Body, root: Option<&Path>) -> String {
    let file_label = |p: &str| {
        if p.is_empty() {
            return "(none chosen)".to_owned();
        }
        let name = p.rsplit(['/', '\\']).next().unwrap_or(p);
        match file_size_label(root, p) {
            Some(sz) => format!("{name} ({sz})"),
            None => format!("{name} (missing)"),
        }
    };
    match body {
        Body::None => "No body".to_owned(),
        Body::Raw { text, content_type } => format!(
            "raw · {}{}",
            human_size(text.len() as u64),
            content_type
                .as_ref()
                .map(|c| format!(" · {c}"))
                .unwrap_or_default()
        ),
        Body::Json { text } => format!(
            "json · {} lines · {}",
            text.lines().count(),
            human_size(text.len() as u64)
        ),
        Body::FormUrlencoded { fields } => {
            format!("x-www-form-urlencoded · {} fields", fields.len())
        }
        Body::Multipart { parts } => {
            let files: Vec<&str> = parts.iter().filter_map(|p| p.file.as_deref()).collect();
            let fields = parts.len() - files.len();
            let mut s = format!(
                "form-data · {fields} field{}",
                if fields == 1 { "" } else { "s" }
            );
            if !files.is_empty() {
                s += &format!(
                    " · {} file{}: {}",
                    files.len(),
                    if files.len() == 1 { "" } else { "s" },
                    files
                        .iter()
                        .map(|f| file_label(f))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            let bad = unresolved_files(parts, root);
            if bad > 0 {
                s += &format!(" · {bad} missing");
            }
            s
        }
        Body::Graphql { query, .. } => format!("graphql · {} lines", query.lines().count()),
        Body::Binary { path } => format!("binary · file: {}", file_label(path)),
    }
}

impl Render for BodyPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let mode_bar = self.mode_bar(p, cx);
        let mut col = div()
            .flex()
            .flex_col()
            .size_full()
            .p(s(14.))
            .gap(s(10.))
            .child(mode_bar);
        let editor_box = |child: AnyView| {
            div()
                .flex_1()
                .min_h_0()
                .rounded(s(radius::M))
                .border_1()
                .border_color(p.c(p.border))
                .bg(p.c(p.bg))
                .overflow_hidden()
                .child(child)
        };
        match self.mode {
            BodyMode::None => {
                col = col.child(empty_state(
                    "No body",
                    "This request sends no body. Pick a type above to add one.",
                    p,
                ));
            }
            BodyMode::Raw(_) => {
                col = col.child(self.raw_bar(p, cx));
                if let Some(ed) = &self.editor {
                    col = col.child(editor_box(ed.clone().into()));
                }
            }
            BodyMode::Graphql => {
                if let Some(g) = &self.gql_view {
                    col = col.child(div().flex_1().min_h_0().child(g.clone()));
                }
            }
            BodyMode::FormUrlencoded => col = col.child(self.table(false, p, cx)),
            BodyMode::Multipart => col = col.child(self.table(true, p, cx)),
            BodyMode::Binary => col = col.child(self.binary_view(p, cx)),
        }
        if let Some(bar) = self.ask_bar(p, cx) {
            col = col.child(bar);
        }
        if let Some(n) = &self.note {
            col = col.child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.warn))
                    .child(n.clone()),
            );
        }
        if !self.summary.is_empty() {
            col = col.child(
                div()
                    .font_family(font::MONO)
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(self.summary.clone()),
            );
        }
        col
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_summary_with_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("avatar.png"), vec![0u8; 24 * 1024]).unwrap();
        let part = |k: &str, f: Option<&str>| MultipartPart {
            key: k.into(),
            value: String::new(),
            file: f.map(str::to_owned),
            enabled: true,
            ..MultipartPart::text("", "")
        };
        let b = Body::Multipart {
            parts: vec![
                part("a", None),
                part("b", None),
                part("avatar", Some("avatar.png")),
            ],
        };
        assert_eq!(
            summarize(&b, Some(dir.path())),
            "form-data · 2 fields · 1 file: avatar.png (24.0 KB)"
        );
        assert_eq!(summarize(&Body::None, None), "No body");
        assert!(
            summarize(
                &Body::Binary {
                    path: "x.bin".into()
                },
                Some(dir.path())
            )
            .contains("missing")
        );
    }

    #[test]
    fn summary_flags_unchosen_and_missing_files() {
        let part = |f: &str| MultipartPart {
            key: "f".into(),
            value: String::new(),
            file: Some(f.into()),
            enabled: true,
            ..MultipartPart::text("", "")
        };
        let b = Body::Multipart {
            parts: vec![part(""), part("gone.bin")],
        };
        let s = summarize(&b, None);
        assert!(
            s.contains("(none chosen)") && s.contains("2 missing"),
            "{s}"
        );
    }
}
