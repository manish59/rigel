//! Body panel: mode picker (none, form-data, x-www-form-urlencoded, raw,
//! binary, GraphQL) over the shared draft. Raw and GraphQL use the
//! [`CodeEditor`]; form-data is a table with per-part type (text or file),
//! content type, multiple files and filename override; url-encoded follows the
//! Params panel. Switching modes keeps every mode's content
//! (`rigel_app_core::state::body`).

pub(crate) mod graphql;
mod graphql_plan;
#[cfg(test)]
mod panel_tests;
pub(crate) mod plan;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use gpui::prelude::*;
use gpui::{
    AnyView, App, Context, Div, ElementId, Entity, ExternalPaths, IntoElement, Stateful,
    Subscription, Window, div,
};
use gpui_component::input::{Input, InputEvent, InputState};
use rigel_app_core::state::body::{
    BodyMode, BodyStore, RawLanguage, set_raw_language, switch_mode,
};
use rigel_app_core::state::bulk::{
    CONTENT_TYPES, encoded_preview, from_bulk, parts_from_bulk, parts_to_bulk, to_bulk,
};
use rigel_model::{Body, KeyValue, MultipartPart};

use self::plan::{
    Placed, RAW_LANGUAGES, add_file, base_name, blocked_file, can_beautify, editor_language,
    finish_outside, graphql_variables, language_label, part_files, place_file, set_raw_text,
    split_files, unresolved_files, validate_raw,
};
use super::{PanelCtx, PanelDef};
use crate::model::{Draft, DraftEvent, OutsideFiles, human_size};
use crate::outside_files::OutsideFilesPref;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, KvCol, button, empty_state, icon_btn, kv_col, label, switch};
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

/// Initial content of a table row.
#[derive(Default)]
struct RowInit {
    key: String,
    value: String,
    is_file: bool,
    files: Vec<String>,
    enabled: bool,
    content_type: String,
    file_name: String,
    description: String,
    headers: Vec<KeyValue>,
}

/// One row of a form or multipart table.
struct TRow {
    enabled: bool,
    /// A multipart file part (possibly with no file chosen yet).
    is_file: bool,
    files: Vec<String>,
    key: Entity<InputState>,
    value: Entity<InputState>,
    ctype: Entity<InputState>,
    fname: Entity<InputState>,
    desc: Entity<InputState>,
    /// Per-part headers: kept as they are, edited in the file.
    headers: Vec<KeyValue>,
    /// The detail line (filename, description) is open.
    more: bool,
    /// The content-type suggestions are open.
    suggest: bool,
    _subs: Vec<Subscription>,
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
    /// Custom raw content type input.
    raw_ct: Option<Entity<InputState>>,
    /// Validity line under a JSON/XML/HTML editor.
    raw_status: Option<(bool, String)>,
    gql: Option<(Entity<CodeEditor>, Entity<CodeEditor>)>,
    gql_view: Option<Entity<graphql::GraphqlView>>,
    rows: Vec<TRow>,
    /// Bulk-edit text box (form tables).
    bulk: Option<Entity<InputState>>,
    bulk_sub: Option<Subscription>,
    /// Binary body content type input.
    bin_ct: Option<Entity<InputState>>,
    bin_suggest: bool,
    /// A picked file outside the collection waiting for the user's choice,
    /// with the files still to place after it.
    ask: Option<(FileTarget, PathBuf)>,
    ask_rest: VecDeque<PathBuf>,
    /// "Remember my choice" is ticked in the prompt.
    remember: bool,
    /// A file the body reads outside the collection that this user has not
    /// allowed (a cloned collection's path): sending it is refused until allowed.
    blocked: Option<PathBuf>,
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
            raw_ct: None,
            raw_status: None,
            gql: None,
            gql_view: None,
            rows: Vec::new(),
            bulk: None,
            bulk_sub: None,
            bin_ct: None,
            bin_suggest: false,
            ask: None,
            ask_rest: VecDeque::new(),
            remember: false,
            blocked: None,
            note: None,
            summary: String::new(),
            ed_subs: Vec::new(),
            _sub: sub,
        };
        this.rebuild(window, cx);
        this
    }

    /// A single-line input that commits the table on every change.
    fn table_input(
        &self,
        placeholder: &'static str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<InputState>, Subscription) {
        let text = text.to_owned();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        input.update(cx, |s, cx| s.set_value(text, window, cx));
        let sub = cx.subscribe(&input, |this: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.commit_table(cx);
            }
        });
        (input, sub)
    }

    /// Recreate the widgets for the draft's current body.
    fn rebuild(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor = None;
        self.raw_ct = None;
        self.raw_status = None;
        self.gql = None;
        self.gql_view = None;
        self.rows.clear();
        self.bulk = None;
        self.bulk_sub = None;
        self.bin_ct = None;
        self.bin_suggest = false;
        self.ed_subs.clear();
        self.ask = None;
        self.ask_rest.clear();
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
                crate::widgets::var_complete::attach_editor(&ed, window, cx);
                self.ed_subs.push(cx.subscribe(
                    &ed,
                    |this: &mut Self, ed, _: &EditorEdited, cx| {
                        let text = ed.read(cx).text();
                        this.raw_status = validate_raw(this.last_lang, &text);
                        this.write_body(cx, |b| {
                            set_raw_text(b, text);
                        });
                        cx.notify();
                    },
                ));
                self.raw_status = validate_raw(self.last_lang, &text);
                self.editor = Some(ed);
                if self.last_lang == RawLanguage::Custom {
                    self.make_raw_ct(window, cx);
                }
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
                crate::widgets::var_complete::attach_editor(&v, window, cx);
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
                        RowInit {
                            key: f.key.clone(),
                            value: f.value.clone(),
                            enabled: f.enabled,
                            description: f.description.clone().unwrap_or_default(),
                            ..RowInit::default()
                        },
                        window,
                        cx,
                    );
                    self.rows.push(row);
                }
            }
            Body::Multipart { parts } => {
                for p in &parts {
                    let row = self.make_row(
                        RowInit {
                            key: p.key.clone(),
                            value: p.value.clone(),
                            is_file: p.file.is_some(),
                            files: part_files(p),
                            enabled: p.enabled,
                            content_type: p.content_type.clone().unwrap_or_default(),
                            file_name: p.file_name.clone().unwrap_or_default(),
                            description: p.description.clone().unwrap_or_default(),
                            headers: p.headers.clone(),
                        },
                        window,
                        cx,
                    );
                    self.rows.push(row);
                }
            }
            Body::Binary { content_type, .. } => {
                let input = cx
                    .new(|cx| InputState::new(window, cx).placeholder("application/octet-stream"));
                let ct = content_type.unwrap_or_default();
                input.update(cx, |s, cx| s.set_value(ct, window, cx));
                self.ed_subs.push(cx.subscribe(
                    &input,
                    |this: &mut Self, input, ev: &InputEvent, cx| {
                        if matches!(ev, InputEvent::Change) {
                            let v = input.read(cx).value().to_string();
                            this.write_body(cx, |b| {
                                if let Body::Binary { content_type, .. } = b {
                                    *content_type = (!v.trim().is_empty()).then_some(v);
                                }
                            });
                            this.refresh_summary(cx);
                            cx.notify();
                        }
                    },
                ));
                self.bin_ct = Some(input);
            }
            Body::None => {}
        }
        self.refresh_summary(cx);
        cx.notify();
    }

    /// The custom content type input of a raw body.
    fn make_raw_ct(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ct = match &self.draft.read(cx).request.body {
            Body::Raw { content_type, .. } => content_type.clone().unwrap_or_default(),
            _ => String::new(),
        };
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("e.g. application/ld+json"));
        input.update(cx, |s, cx| s.set_value(ct, window, cx));
        self.ed_subs.push(
            cx.subscribe(&input, |this: &mut Self, input, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    let v = input.read(cx).value().to_string();
                    this.write_body(cx, |b| {
                        if let Body::Raw { content_type, .. } = b {
                            *content_type = Some(v);
                        }
                    });
                    this.refresh_summary(cx);
                    cx.notify();
                }
            }),
        );
        self.raw_ct = Some(input);
    }

    fn refresh_summary(&mut self, cx: &mut Context<Self>) {
        let body = &self.draft.read(cx).request.body;
        self.summary = match body {
            Body::Multipart { .. } | Body::Binary { .. } | Body::FormUrlencoded { .. } => {
                summarize(body, self.root.as_deref())
            }
            _ => String::new(),
        };
        self.blocked = blocked_file(body, &self.base());
    }

    /// The folder sends resolve files against: the collection root, or the
    /// scratch folder when no collection is open (as `model::base_dir_for`).
    fn base(&self) -> PathBuf {
        self.root
            .clone()
            .unwrap_or_else(|| crate::model::base_dir_for(None, &crate::paths::cache_dir()))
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

    fn set_language(&mut self, lang: RawLanguage, window: &mut Window, cx: &mut Context<Self>) {
        self.last_lang = lang;
        self.mode = BodyMode::Raw(lang);
        self.write_body(cx, |b| set_raw_language(b, lang));
        self.raw_ct = None;
        if lang == RawLanguage::Custom {
            self.make_raw_ct(window, cx);
        }
        if let Some(ed) = &self.editor {
            let text = ed.read(cx).text();
            self.raw_status = validate_raw(lang, &text);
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

    fn make_row(&self, init: RowInit, window: &mut Window, cx: &mut Context<Self>) -> TRow {
        let (key, s1) = self.table_input("Key", &init.key, window, cx);
        let (value, s2) = self.table_input("Value", &init.value, window, cx);
        crate::widgets::var_complete::attach_input(&value, window, cx);
        let (ctype, s3) = self.table_input(
            if init.is_file { "auto" } else { "none" },
            &init.content_type,
            window,
            cx,
        );
        let (fname, s4) = self.table_input(
            "Filename (default: the file's name)",
            &init.file_name,
            window,
            cx,
        );
        let (desc, s5) = self.table_input("Description", &init.description, window, cx);
        TRow {
            enabled: init.enabled,
            is_file: init.is_file,
            files: init.files,
            key,
            value,
            ctype,
            fname,
            desc,
            headers: init.headers,
            more: !init.file_name.is_empty()
                || (self.mode == BodyMode::Multipart && !init.description.is_empty()),
            suggest: false,
            _subs: vec![s1, s2, s3, s4, s5],
        }
    }

    /// Push the table's rows into the draft.
    fn commit_table(&mut self, cx: &mut Context<Self>) {
        let body = match self.mode {
            BodyMode::FormUrlencoded => Body::FormUrlencoded {
                fields: self.rows.iter().map(|r| r.to_field(cx)).collect(),
            },
            BodyMode::Multipart => Body::Multipart {
                parts: self.rows.iter().map(|r| r.to_part(cx)).collect(),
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
        let row = self.make_row(
            RowInit {
                enabled: true,
                ..RowInit::default()
            },
            window,
            cx,
        );
        let key = row.key.clone();
        self.rows.push(row);
        self.commit_table(cx);
        key.update(cx, |s, cx| s.focus(window, cx));
    }

    fn add_file_row(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> usize {
        let row = self.make_row(
            RowInit {
                key: key.to_owned(),
                is_file: true,
                enabled: true,
                ..RowInit::default()
            },
            window,
            cx,
        );
        self.rows.push(row);
        self.commit_table(cx);
        self.rows.len() - 1
    }

    fn remove_row(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.rows.len() {
            self.rows.remove(ix);
            self.ask = None;
            self.ask_rest.clear();
            self.commit_table(cx);
        }
    }

    fn toggle_row(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(r) = self.rows.get_mut(ix) {
            r.enabled = !r.enabled;
            self.commit_table(cx);
        }
    }

    fn set_kind(&mut self, ix: usize, file: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(r) = self.rows.get_mut(ix)
            && r.is_file != file
        {
            r.is_file = file;
            let ph = if file { "auto" } else { "none" };
            r.ctype
                .update(cx, |s, cx| s.set_placeholder(ph, window, cx));
            self.commit_table(cx);
        }
    }

    fn toggle_more(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(r) = self.rows.get_mut(ix) {
            r.more = !r.more;
            cx.notify();
        }
    }

    fn toggle_suggest(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(r) = self.rows.get_mut(ix) {
            r.suggest = !r.suggest;
            cx.notify();
        }
    }

    fn remove_file(&mut self, ix: usize, file: usize, cx: &mut Context<Self>) {
        if let Some(r) = self.rows.get_mut(ix)
            && file < r.files.len()
        {
            r.files.remove(file);
            self.commit_table(cx);
        }
    }

    fn set_part_type(&mut self, ix: usize, ct: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(r) = self.rows.get_mut(ix) {
            r.suggest = false;
            let ct = ct.to_owned();
            r.ctype.update(cx, |s, cx| s.set_value(ct, window, cx));
            cx.notify();
        }
    }

    fn set_binary_type(&mut self, ct: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.bin_suggest = false;
        if let Some(i) = &self.bin_ct {
            let ct = ct.to_owned();
            i.update(cx, |s, cx| s.set_value(ct, window, cx));
        }
        cx.notify();
    }

    // ---- bulk edit -------------------------------------------------------

    fn toggle_bulk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.bulk.take().is_some() {
            self.bulk_sub = None;
            self.rebuild(window, cx);
            return;
        }
        let (text, hint) = match &self.draft.read(cx).request.body {
            Body::Multipart { parts } => (
                parts_to_bulk(parts),
                "key=value;type=application/json   key=@a.png,b.png;type=image/png;filename=x.png   (prefix a line with // to disable it)",
            ),
            Body::FormUrlencoded { fields } => (
                to_bulk(fields),
                "key: value   (prefix a line with // to disable it)",
            ),
            _ => return,
        };
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .placeholder(hint)
        });
        input.update(cx, |st, cx| st.set_value(text, window, cx));
        crate::widgets::var_complete::attach_input(&input, window, cx);
        self.bulk_sub = Some(cx.subscribe(
            &input,
            |this: &mut Self, input, ev: &InputEvent, cx| {
                if !matches!(ev, InputEvent::Change) {
                    return;
                }
                let text = input.read(cx).value().to_string();
                let mode = this.mode;
                this.write_body(cx, |b| match (mode, b) {
                    (BodyMode::Multipart, Body::Multipart { parts }) => {
                        *parts = parts_from_bulk(&text, parts);
                    }
                    (BodyMode::FormUrlencoded, Body::FormUrlencoded { fields }) => {
                        *fields = from_bulk(&text, fields);
                    }
                    _ => {}
                });
                this.refresh_summary(cx);
                cx.notify();
            },
        ));
        self.bulk = Some(input);
        cx.notify();
    }

    // ---- files -----------------------------------------------------------

    fn pick(&mut self, target: FileTarget, cx: &mut Context<Self>) {
        let multiple = matches!(target, FileTarget::Part(_));
        let fut = pick_files(cx, multiple, "Choose file");
        cx.spawn(async move |this, cx| {
            if let Some(paths) = fut.await.filter(|p| !p.is_empty()) {
                this.update(cx, |this, cx| this.place_all(target, paths, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// Files dropped on a row: the row becomes a file part.
    fn drop_on_row(&mut self, ix: usize, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(r) = self.rows.get_mut(ix) else {
            return;
        };
        if self.mode != BodyMode::Multipart {
            return;
        }
        r.is_file = true;
        self.place_all(FileTarget::Part(ix), paths, cx);
    }

    /// Files dropped on the table: one new file part holds them all.
    fn drop_on_table(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != BodyMode::Multipart || paths.is_empty() {
            return;
        }
        let key = if paths.len() > 1 { "files" } else { "file" };
        let ix = self.add_file_row(key, window, cx);
        self.place_all(FileTarget::Part(ix), paths, cx);
    }

    fn drop_on_binary(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.mode == BodyMode::Binary
            && let Some(p) = paths.into_iter().next()
        {
            self.place_all(FileTarget::Binary, vec![p], cx);
        }
    }

    fn place_all(&mut self, target: FileTarget, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.note = None;
        self.place_queue(target, paths.into(), cx);
        cx.notify();
    }

    /// Store each file; the first one outside the collection waits for the
    /// user's choice and the rest follow it.
    fn place_queue(
        &mut self,
        target: FileTarget,
        mut rest: VecDeque<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        while let Some(path) = rest.pop_front() {
            match place_file(self.root.as_deref(), &path) {
                Placed::Relative(rel) => self.assign_file(target, rel, cx),
                // No collection: the user picked it, so use it where it is.
                Placed::Absolute(p) => {
                    return self.place_outside(target, p, Placement::AbsoluteReference, rest, cx);
                }
                // The setting answers for the user, or the prompt asks.
                Placed::Ask(p) => {
                    let mode = cx.try_global::<OutsideFilesPref>().map(|g| g.0);
                    match mode.unwrap_or_default() {
                        OutsideFiles::Ask => {
                            self.ask = Some((target, p));
                            self.ask_rest = rest;
                        }
                        OutsideFiles::Copy => {
                            self.place_outside(target, p, Placement::CopyIntoCollection, rest, cx)
                        }
                        OutsideFiles::InPlace => {
                            self.place_outside(target, p, Placement::AbsoluteReference, rest, cx)
                        }
                    }
                    return;
                }
            }
        }
    }

    /// The prompt's answer: place the waiting file, and remember the choice when asked.
    fn choose_placement(&mut self, how: Placement, cx: &mut Context<Self>) {
        let Some((target, picked)) = self.ask.take() else {
            return;
        };
        let rest = std::mem::take(&mut self.ask_rest);
        if std::mem::take(&mut self.remember) {
            let mode = match how {
                Placement::CopyIntoCollection => OutsideFiles::Copy,
                Placement::AbsoluteReference => OutsideFiles::InPlace,
            };
            // The app persists it (Rigel settings > Requests).
            cx.set_global(OutsideFilesPref(mode));
        }
        self.place_outside(target, picked, how, rest, cx);
    }

    /// Copy `picked` into the collection or allow it in place (off the UI thread),
    /// store the path, then place the files after it.
    fn place_outside(
        &mut self,
        target: FileTarget,
        picked: PathBuf,
        how: Placement,
        rest: VecDeque<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let root = self.root.clone();
        let base = self.base();
        let task = cx.background_spawn(async move {
            match &root {
                Some(root) => finish_outside(root, &picked, how),
                None => {
                    // The scratch folder sends resolve against (created by the send too).
                    let _ = std::fs::create_dir_all(&base);
                    crate::outside_files::allow(&base, &picked)
                        .map(|_| (picked.to_string_lossy().into_owned(), true))
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            this.update(cx, |this, cx| {
                match res {
                    Ok((stored, in_place)) => {
                        this.note = in_place.then(|| OUTSIDE_NOTE.to_owned());
                        this.assign_file(target, stored, cx);
                    }
                    Err(e) => this.note = Some(format!("Could not use the file: {e}")),
                }
                this.place_queue(target, rest, cx);
                this.refresh_summary(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// "Allow this file": let this collection send the blocked file from where it is.
    fn allow_blocked(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.blocked.clone() else {
            return;
        };
        let base = self.base();
        let task = cx.background_spawn(async move { crate::outside_files::allow(&base, &file) });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            this.update(cx, |this, cx| {
                this.note = match res {
                    Ok(_) => Some(OUTSIDE_NOTE.to_owned()),
                    Err(e) => Some(format!("Could not allow the file: {e}")),
                };
                this.refresh_summary(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn assign_file(&mut self, target: FileTarget, stored: String, cx: &mut Context<Self>) {
        match target {
            FileTarget::Part(i) => {
                if let Some(r) = self.rows.get_mut(i) {
                    r.is_file = true;
                    add_file(&mut r.files, stored);
                    self.commit_table(cx);
                }
            }
            FileTarget::Binary => {
                self.write_body(cx, |b| {
                    let ct = match b {
                        Body::Binary { content_type, .. } => content_type.take(),
                        _ => None,
                    };
                    *b = Body::Binary {
                        path: stored,
                        content_type: ct,
                    };
                });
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
                chip(("body-lang", i), language_label(l), l == cur, p).on_click(
                    cx.listener(move |this, _, window, cx| this.set_language(l, window, cx)),
                )
            })
            .collect();
        div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(s(4.))
            .children(chips)
            .child(div().flex_1())
            .child(
                div()
                    .font_family(font::MONO)
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(if cur == RawLanguage::Custom {
                        String::new()
                    } else {
                        format!("Content-Type: {}", cur.content_type())
                    }),
            )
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

    /// The "Add" button, bulk toggle and column titles above a table.
    fn table_head(&self, multipart: bool, p: Palette, cx: &mut Context<Self>) -> Div {
        let bulk_on = self.bulk.is_some();
        let title = |t: &'static str| {
            div()
                .px(s(8.))
                .text_size(s(font::XS))
                .text_color(p.c(p.faint))
                .child(t)
        };
        let mut head = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .child(div().w(s(16.)).flex_none())
            .child(kv_col(title("Key"), KvCol::Key));
        if multipart {
            head = head
                .child(div().w(s(TYPE_W)).flex_none().child(title("Type")))
                .child(div().flex_1().min_w(s(120.)).child(title("Value")))
                .child(div().w(s(CT_W)).flex_none().child(title("Content-Type")));
        } else {
            head = head
                .child(kv_col(title("Value"), KvCol::Value))
                .child(kv_col(title("Description"), KvCol::Desc));
        }
        div()
            .flex()
            .items_center()
            .gap(s(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when(!bulk_on, |d| d.child(head))
                    .when(bulk_on, |d| {
                        d.child(
                            div()
                                .px(s(8.))
                                .text_size(s(font::XS))
                                .text_color(p.c(p.faint))
                                .child("One entry per line"),
                        )
                    }),
            )
            .child(
                chip(
                    "body-bulk",
                    if bulk_on {
                        "Key-value edit"
                    } else {
                        "Bulk edit"
                    },
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _, window, cx| this.toggle_bulk(window, cx))),
            )
    }

    fn file_chips(&self, ix: usize, r: &TRow, p: Palette, cx: &mut Context<Self>) -> Div {
        let on = r.enabled;
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(s(6.))
            .pl(s(24.))
            .children(r.files.iter().enumerate().map(|(n, f)| {
                let size = file_size_label(self.root.as_deref(), f);
                let missing = size.is_none();
                crate::qa::idiv(("body-file", ix * 1000 + n))
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .h(s(24.))
                    .pl(s(8.))
                    .pr(s(2.))
                    .rounded(s(radius::M))
                    .border_1()
                    .border_color(if missing { p.c(p.warn) } else { p.c(p.border) })
                    .bg(p.c(p.panel))
                    .text_size(s(font::S))
                    .when(!on, |d| d.opacity(0.55))
                    .child(
                        div()
                            .font_family(font::MONO)
                            .text_color(p.c(p.text))
                            .child(base_name(f).to_owned()),
                    )
                    .child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(if missing { p.c(p.warn) } else { p.c(p.muted) })
                            .child(size.unwrap_or_else(|| "missing".to_owned())),
                    )
                    .child(
                        icon_btn(("body-file-x", ix * 1000 + n), "✕", "Remove this file", p)
                            .min_w(s(18.))
                            .h(s(18.))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.remove_file(ix, n, cx)),
                            ),
                    )
            }))
    }

    fn multipart_row(
        &self,
        i: usize,
        r: &TRow,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let on = r.enabled;
        let is_file = r.is_file;
        let toggle = check(("body-on", i), on, p)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_row(i, cx)));
        let kind = div()
            .w(s(TYPE_W))
            .flex_none()
            .flex()
            .items_center()
            .rounded(s(radius::M))
            .border_1()
            .border_color(p.c(p.border))
            .overflow_hidden()
            .child(
                seg(("body-kind-text", i), "Text", !is_file, p)
                    .on_click(cx.listener(move |this, _, w, cx| this.set_kind(i, false, w, cx))),
            )
            .child(
                seg(("body-kind-file", i), "File", is_file, p)
                    .on_click(cx.listener(move |this, _, w, cx| this.set_kind(i, true, w, cx))),
            );
        let value = if is_file {
            div()
                .flex_1()
                .min_w(s(120.))
                .flex()
                .items_center()
                .gap(s(8.))
                .child(
                    icon_btn(
                        ("body-choose", i),
                        if r.files.is_empty() {
                            "Choose files…"
                        } else {
                            "Add files…"
                        },
                        "Choose one or more files (or drop them on this row)",
                        p,
                    )
                    .border_color(p.c(p.border))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.pick(FileTarget::Part(i), cx)),
                    ),
                )
                .when(r.files.is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.faint))
                            .child("or drop files here"),
                    )
                })
        } else {
            div()
                .flex_1()
                .min_w(s(120.))
                .child(cell(&r.value, on, p).w_full())
        };
        let ct = div()
            .w(s(CT_W))
            .flex_none()
            .flex()
            .items_center()
            .gap(s(2.))
            .child(cell(&r.ctype, on, p).flex_1().min_w_0())
            .child(
                icon_btn(("body-ct-sug", i), "▾", "Content-Type suggestions", p)
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_suggest(i, cx))),
            );
        let mut line = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .min_h(s(34.))
            .child(toggle)
            .child(kv_col(cell(&r.key, on, p), KvCol::Key).flex_none())
            .child(kind)
            .child(value)
            .child(ct)
            .child(
                icon_btn(("body-more", i), "⋯", "Filename and description", p)
                    .when(r.more, |d| d.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_more(i, cx))),
            )
            .child(
                icon_btn(("body-del", i), "✕", "Remove", p)
                    .on_click(cx.listener(move |this, _, _, cx| this.remove_row(i, cx))),
            );
        line = line.when(!on, |d| d);
        let mut col = crate::qa::idiv(("body-row", i))
            .flex()
            .flex_col()
            .gap(s(4.))
            .py(s(3.))
            .rounded(s(radius::M))
            .border_1()
            .border_color(gpui::Hsla::transparent_black())
            .can_drop(|v, _, _| v.is::<ExternalPaths>())
            .drag_over::<ExternalPaths>(move |st, _, _, _| {
                st.bg(p.c(p.raised)).border_color(p.c(p.accent))
            })
            .on_drop(cx.listener(move |this, e: &ExternalPaths, _, cx| {
                this.drop_on_row(i, e.paths().to_vec(), cx)
            }))
            .child(line);
        if is_file && !r.files.is_empty() {
            col = col.child(self.file_chips(i, r, p, cx));
        }
        if r.suggest {
            col = col.child(div().flex().flex_wrap().gap(s(4.)).pl(s(24.)).children(
                CONTENT_TYPES.iter().enumerate().map(|(n, ct)| {
                    chip(("body-ct-opt", i * 100 + n), ct, false, p).on_click(
                        cx.listener(move |this, _, w, cx| this.set_part_type(i, ct, w, cx)),
                    )
                }),
            ));
        }
        if r.more {
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .pl(s(24.))
                    .when(is_file, |d| {
                        d.child(div().w(s(300.)).flex_none().child(cell(&r.fname, on, p)))
                    })
                    .child(div().flex_1().min_w(s(120.)).child(cell(&r.desc, on, p))),
            );
        }
        col
    }

    fn urlencoded_row(&self, i: usize, r: &TRow, p: Palette, cx: &mut Context<Self>) -> Div {
        let on = r.enabled;
        let (k, v) = (
            r.key.read(cx).value().to_string(),
            r.value.read(cx).value().to_string(),
        );
        let preview = encoded_preview(&k, &v);
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .min_h(s(34.))
                    .child(
                        check(("body-on", i), on, p)
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle_row(i, cx))),
                    )
                    .child(kv_col(cell(&r.key, on, p), KvCol::Key))
                    .child(kv_col(cell(&r.value, on, p), KvCol::Value))
                    .child(kv_col(cell(&r.desc, on, p), KvCol::Desc))
                    .child(
                        icon_btn(("body-del", i), "✕", "Remove", p)
                            .on_click(cx.listener(move |this, _, _, cx| this.remove_row(i, cx))),
                    ),
            )
            .when_some(preview, |d, enc| {
                d.child(
                    div()
                        .pl(s(24.))
                        .pb(s(2.))
                        .font_family(font::MONO)
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(format!("sent as {enc}")),
                )
            })
    }

    fn table(&self, multipart: bool, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let head = self.table_head(multipart, p, cx);
        let body: gpui::AnyElement = if let Some(bulk) = &self.bulk {
            div()
                .flex_1()
                .min_h(s(160.))
                .p(s(8.))
                .rounded(s(radius::M))
                .bg(p.c(p.panel))
                .border_1()
                .border_color(p.c(p.border))
                .font_family(font::MONO)
                .text_size(s(font::S + 0.5))
                .child(
                    Input::new(bulk)
                        .h_full()
                        .appearance(false)
                        .bordered(false)
                        .focus_bordered(false),
                )
                .into_any_element()
        } else {
            let rows: Vec<gpui::AnyElement> = self
                .rows
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    if multipart {
                        self.multipart_row(i, r, p, cx).into_any_element()
                    } else {
                        self.urlencoded_row(i, r, p, cx).into_any_element()
                    }
                })
                .collect();
            let add = crate::qa::idiv("body-add")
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
                });
            crate::qa::idiv("body-rows")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap(s(4.))
                .overflow_y_scroll()
                .children(rows)
                .child(add)
                .when(multipart && self.rows.is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.faint))
                            .child("Add a part, or drop files here to create file parts."),
                    )
                })
                .into_any_element()
        };
        crate::qa::idiv("body-table")
            .flex()
            .flex_col()
            .size_full()
            .gap(s(6.))
            .can_drop(|v, _, _| v.is::<ExternalPaths>())
            .on_drop(cx.listener(|this, e: &ExternalPaths, window, cx| {
                this.drop_on_table(e.paths().to_vec(), window, cx)
            }))
            .child(head)
            .child(body)
    }

    fn binary_view(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let path = match &self.draft.read(cx).request.body {
            Body::Binary { path, .. } => path.clone(),
            _ => String::new(),
        };
        let size = (!path.is_empty())
            .then(|| file_size_label(self.root.as_deref(), &path))
            .flatten();
        let missing = !path.is_empty() && size.is_none();
        let card = crate::qa::idiv("body-bin-card")
            .flex()
            .items_center()
            .gap(s(8.))
            .p(s(8.))
            .rounded(s(radius::M))
            .border_1()
            .border_color(if missing { p.c(p.warn) } else { p.c(p.border) })
            .can_drop(|v, _, _| v.is::<ExternalPaths>())
            .drag_over::<ExternalPaths>(move |st, _, _, _| {
                st.bg(p.c(p.raised)).border_color(p.c(p.accent))
            })
            .on_drop(cx.listener(|this, e: &ExternalPaths, _, cx| {
                this.drop_on_binary(e.paths().to_vec(), cx)
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .font_family(font::MONO)
                    .text_size(s(font::S + 0.5))
                    .text_color(if path.is_empty() {
                        p.c(p.faint)
                    } else {
                        p.c(p.text)
                    })
                    .child(if path.is_empty() {
                        "No file chosen. Drop a file here or choose one.".to_owned()
                    } else {
                        path.clone()
                    }),
            )
            .when(!path.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(s(font::S))
                        .text_color(if missing { p.c(p.warn) } else { p.c(p.muted) })
                        .child(size.clone().unwrap_or_else(|| "missing".to_owned())),
                )
            })
            .child(
                icon_btn("body-bin-choose", "Choose file…", "Choose a file", p)
                    .border_color(p.c(p.border))
                    .on_click(cx.listener(|this, _, _, cx| this.pick(FileTarget::Binary, cx))),
            )
            .child(
                icon_btn("body-bin-clear", "Clear", "Remove the file", p).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.write_body(cx, |b| {
                            if let Body::Binary { path, .. } = b {
                                path.clear();
                            }
                        });
                        this.refresh_summary(cx);
                        cx.notify();
                    },
                )),
            );
        div()
            .flex()
            .flex_col()
            .gap(s(10.))
            .child(label("File sent as the request body", p))
            .child(card)
            .child(label("Content-Type", p))
            .children(self.bin_ct.as_ref().map(|ct| {
                div()
                    .flex()
                    .items_center()
                    .gap(s(2.))
                    .w(s(360.))
                    .child(cell(ct, true, p).flex_1().min_w_0())
                    .child(
                        icon_btn("body-bin-sug", "▾", "Content-Type suggestions", p).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.bin_suggest = !this.bin_suggest;
                                cx.notify();
                            }),
                        ),
                    )
            }))
            .when(self.bin_suggest, |d| {
                d.child(div().flex().flex_wrap().gap(s(4.)).children(
                    CONTENT_TYPES.iter().enumerate().map(|(n, ct)| {
                        chip(("body-bin-opt", n), ct, false, p).on_click(
                            cx.listener(move |this, _, w, cx| this.set_binary_type(ct, w, cx)),
                        )
                    }),
                ))
            })
    }

    fn ask_bar(&self, p: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let (_, path) = self.ask.as_ref()?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let hint = |t: &str| {
            div()
                .text_size(s(font::S))
                .text_color(p.c(p.faint))
                .child(t.to_owned())
        };
        let remember = self.remember;
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(s(8.))
                .p(s(8.))
                .rounded(s(radius::M))
                .border_1()
                .border_color(p.c(p.warn))
                .text_size(s(font::S))
                .text_color(p.c(p.text))
                .child(div().child(format!("{name} is outside the project.")))
                .child(
                    button(
                        "body-copy-in",
                        "Copy into the project",
                        None,
                        BtnKind::Primary,
                        BtnSize::Sm,
                        false,
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.choose_placement(Placement::CopyIntoCollection, cx)
                    })),
                )
                .child(hint("recommended: teammates and CI get it"))
                .child(hint("·"))
                .child(
                    button(
                        "body-in-place",
                        "Use from where it is",
                        None,
                        BtnKind::Secondary,
                        BtnSize::Sm,
                        false,
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.choose_placement(Placement::AbsoluteReference, cx)
                    })),
                )
                .child(hint("this computer only"))
                .child(
                    crate::qa::idiv("body-remember")
                        .flex()
                        .items_center()
                        .gap(s(6.))
                        .cursor_pointer()
                        .child(switch("body-remember-switch", remember, p))
                        .child("Remember my choice")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.remember = !this.remember;
                            cx.notify();
                        })),
                )
                .child(
                    icon_btn("body-ask-cancel", "✕", "Cancel", p).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.ask = None;
                            this.ask_rest.clear();
                            this.remember = false;
                            cx.notify();
                        },
                    )),
                ),
        )
    }

    /// A file outside the collection this user never allowed (e.g. from a cloned
    /// collection): sending it is refused until "Allow this file".
    fn blocked_bar(&self, p: Palette, cx: &mut Context<Self>) -> Option<Div> {
        if self.ask.is_some() {
            return None;
        }
        let path = self.blocked.as_ref()?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(s(8.))
                .p(s(8.))
                .rounded(s(radius::M))
                .border_1()
                .border_color(p.c(p.warn))
                .text_size(s(font::S))
                .text_color(p.c(p.text))
                .child(div().flex_1().child(format!(
                    "{name} is outside the project and not allowed on this computer, \
                     so sending it is refused. Allow it only if you trust this project."
                )))
                .child(
                    button(
                        "body-allow-file",
                        "Allow this file",
                        None,
                        BtnKind::Secondary,
                        BtnSize::Sm,
                        false,
                        p,
                    )
                    .tooltip(crate::ui::tip(path.display().to_string()))
                    .on_click(cx.listener(|this, _, _, cx| this.allow_blocked(cx))),
                ),
        )
    }
}

impl TRow {
    fn text(i: &Entity<InputState>, cx: &App) -> String {
        i.read(cx).value().to_string()
    }

    /// This row as a url-encoded field.
    fn to_field(&self, cx: &App) -> KeyValue {
        let mut kv = KeyValue::new(Self::text(&self.key, cx), Self::text(&self.value, cx));
        kv.enabled = self.enabled;
        let d = Self::text(&self.desc, cx);
        kv.description = (!d.is_empty()).then_some(d);
        kv
    }

    /// This row as a multipart part.
    fn to_part(&self, cx: &App) -> MultipartPart {
        let files: &[String] = if self.is_file { &self.files } else { &[] };
        let (file, more_files) = split_files(self.is_file, files);
        let non_empty = |i: &Entity<InputState>| {
            let t = Self::text(i, cx);
            (!t.trim().is_empty()).then_some(t)
        };
        MultipartPart {
            key: Self::text(&self.key, cx),
            value: if self.is_file {
                String::new()
            } else {
                Self::text(&self.value, cx)
            },
            file,
            enabled: self.enabled,
            content_type: non_empty(&self.ctype),
            more_files,
            file_name: if self.is_file {
                non_empty(&self.fname)
            } else {
                None
            },
            headers: self.headers.clone(),
            description: non_empty(&self.desc),
        }
    }
}

/// Width of the Text/File switch and of the Content-Type column.
const TYPE_W: f32 = 92.0;
const CT_W: f32 = 210.0;

const OUTSIDE_NOTE: &str = "Uses the file from where it is: it sends from this computer only. Copy it into the project so teammates and CI get it.";

/// A selectable segment.
fn chip(id: impl Into<ElementId>, text: &str, on: bool, p: Palette) -> Stateful<Div> {
    crate::qa::idiv(id)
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

/// Half of a two-way switch.
fn seg(id: impl Into<ElementId>, text: &str, on: bool, p: Palette) -> Stateful<Div> {
    crate::qa::idiv(id)
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .h(s(28.))
        .text_size(s(font::S))
        .bg(if on {
            p.c(p.raised)
        } else {
            gpui::Hsla::transparent_black()
        })
        .text_color(if on { p.c(p.text) } else { p.c(p.muted) })
        .cursor_pointer()
        .hover(move |st| st.text_color(p.c(p.text)))
        .focus(move |st| st.bg(p.c(p.raised)))
        .tab_index(0)
        .child(text.to_owned())
}

/// The row enable checkbox.
fn check(id: impl Into<ElementId>, on: bool, p: Palette) -> Stateful<Div> {
    crate::qa::idiv(id)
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
        .child(if on { "✓" } else { "" })
}

/// A bordered single-line input cell.
fn cell(input: &Entity<InputState>, on: bool, p: Palette) -> Div {
    div()
        .h(s(30.))
        .px(s(8.))
        .flex()
        .items_center()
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

/// Most bytes scanned for a line count: `summarize` runs every frame, so it must not
/// walk a multi-megabyte body each time.
const LINE_SCAN_CAP: usize = 256 * 1024;

/// Line count of `text` as a label; counts at most [`LINE_SCAN_CAP`] bytes and
/// shows `N+` when the body is longer.
fn line_count_label(text: &str) -> String {
    let head = &text.as_bytes()[..text.len().min(LINE_SCAN_CAP)];
    let mut n = head.iter().filter(|&&b| b == b'\n').count();
    let tail_line = head.last().is_some_and(|&b| b != b'\n');
    n += usize::from(tail_line);
    if text.len() > LINE_SCAN_CAP {
        format!("{n}+")
    } else {
        n.to_string()
    }
}

/// One-line description of a body, e.g.
/// `form-data · 3 fields · 1 file: avatar.png (24 KB)`.
pub fn summarize(body: &Body, root: Option<&Path>) -> String {
    let file_label = |p: &str| {
        if p.is_empty() {
            return "(none chosen)".to_owned();
        }
        let name = base_name(p);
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
                .filter(|c| !c.is_empty())
                .map(|c| format!(" · {c}"))
                .unwrap_or_default()
        ),
        Body::Json { text } => format!(
            "json · {} lines · {}",
            line_count_label(text),
            human_size(text.len() as u64)
        ),
        Body::FormUrlencoded { fields } => {
            format!("x-www-form-urlencoded · {} fields", fields.len())
        }
        Body::Multipart { parts } => {
            let files: Vec<&str> = parts
                .iter()
                .flat_map(|p| p.all_files())
                .map(String::as_str)
                .collect();
            let fields = parts.iter().filter(|p| p.file.is_none()).count();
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
        Body::Graphql { query, .. } => format!("graphql · {} lines", line_count_label(query)),
        Body::Binary { path, content_type } => format!(
            "binary · file: {}{}",
            file_label(path),
            content_type
                .as_ref()
                .filter(|c| !c.is_empty())
                .map(|c| format!(" · {c}"))
                .unwrap_or_default()
        ),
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
                if let Some(ct) = &self.raw_ct {
                    col = col.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(8.))
                            .child(label("Content-Type", p))
                            .child(cell(ct, true, p).w(s(320.))),
                    );
                }
                if let Some(ed) = &self.editor {
                    col = col.child(editor_box(ed.clone().into()));
                }
                if let Some((ok, msg)) = &self.raw_status {
                    col = col.child(
                        div()
                            .text_size(s(font::S))
                            .text_color(if *ok { p.c(p.muted) } else { p.c(p.warn) })
                            .child(format!("{} {msg}", if *ok { "✓" } else { "✗" })),
                    );
                }
            }
            BodyMode::Graphql => {
                if let Some(g) = &self.gql_view {
                    col = col.child(div().flex_1().min_h_0().child(g.clone()));
                }
            }
            BodyMode::FormUrlencoded => {
                col = col.child(div().flex_1().min_h_0().child(self.table(false, p, cx)))
            }
            BodyMode::Multipart => {
                col = col.child(div().flex_1().min_h_0().child(self.table(true, p, cx)))
            }
            BodyMode::Binary => col = col.child(self.binary_view(p, cx)),
        }
        if let Some(bar) = self.ask_bar(p, cx) {
            col = col.child(bar);
        }
        if let Some(bar) = self.blocked_bar(p, cx) {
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
    #[test]
    fn line_count_is_bounded_and_matches_lines_for_small_bodies() {
        use super::{LINE_SCAN_CAP, line_count_label};
        for t in ["", "a", "a\n", "a\nb", "a\nb\n\nc"] {
            assert_eq!(line_count_label(t), t.lines().count().to_string(), "{t:?}");
        }
        let big = "x\n".repeat(LINE_SCAN_CAP);
        let label = line_count_label(&big);
        assert!(label.ends_with('+'), "{label}");
        assert!(label.trim_end_matches('+').parse::<usize>().unwrap() <= LINE_SCAN_CAP);
    }
    use super::*;

    #[test]
    fn multipart_summary_with_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("avatar.png"), vec![0u8; 24 * 1024]).unwrap();
        std::fs::write(dir.path().join("b.png"), vec![0u8; 10]).unwrap();
        let mut avatar = MultipartPart::file("avatar", "avatar.png");
        avatar.more_files = vec!["b.png".into()];
        let b = Body::Multipart {
            parts: vec![
                MultipartPart::text("a", ""),
                MultipartPart::text("b", ""),
                avatar,
            ],
        };
        assert_eq!(
            summarize(&b, Some(dir.path())),
            "form-data · 2 fields · 2 files: avatar.png (24.0 KB), b.png (10 B)"
        );
        assert_eq!(summarize(&Body::None, None), "No body");
        let bin = summarize(
            &Body::Binary {
                path: "x.bin".into(),
                content_type: Some("application/x-thing".into()),
            },
            Some(dir.path()),
        );
        assert!(bin.contains("missing") && bin.contains("application/x-thing"));
    }

    #[test]
    fn summary_flags_unchosen_and_missing_files() {
        let b = Body::Multipart {
            parts: vec![
                MultipartPart::file("f", ""),
                MultipartPart::file("f", "gone.bin"),
            ],
        };
        let s = summarize(&b, None);
        assert!(
            s.contains("(none chosen)") && s.contains("2 missing"),
            "{s}"
        );
    }
}
