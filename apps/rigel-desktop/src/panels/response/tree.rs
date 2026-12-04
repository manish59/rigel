//! Tree view of a JSON response: collapsible nodes, copy path / copy value
//! per row, and a JSONPath filter box. Parsing and filtering run off the UI
//! thread; the list is virtualized.

use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    ClipboardItem, Context, Entity, IntoElement, Subscription, UniformListScrollHandle, Window,
    div, px, uniform_list,
};
use gpui_component::input::{Input, InputEvent, InputState};
use serde_json::Value;

use super::tree_model::{Kind, Row, Seg, TreeModel, path_string};
use crate::exec::runtime;
use crate::theme::{font, pal, s};
use crate::ui::{empty_state, icon_btn};

/// Bodies above this size are not offered as a tree (use Pretty / Raw).
pub const MAX_TREE_BYTES: usize = 24 << 20;
const ROW_H: f32 = 22.0;

enum Load {
    Parsing,
    Failed(String),
    TooBig(usize),
    Ready,
}

/// What the tree tells its host.
pub enum TreeEvent {
    /// "Set variable" was pressed on a node.
    SetVariable {
        /// JSONPath of the node.
        path: String,
        /// Its value as text.
        value: String,
    },
}

impl gpui::EventEmitter<TreeEvent> for TreeView {}

/// The tree view entity.
pub struct TreeView {
    /// Pretty JSON text (also the JSONPath filter input).
    text: Arc<str>,
    load: Load,
    full: Option<Arc<Value>>,
    model: Option<TreeModel>,
    filter: Entity<InputState>,
    /// Active filter text and its outcome message.
    filter_note: Option<(bool, String)>,
    filtered: bool,
    generation: u64,
    scroll: UniformListScrollHandle,
    note: Option<String>,
    _sub: Subscription,
}

impl TreeView {
    /// Build a tree over `text` (JSON). Parsing happens in the background.
    pub fn new(text: Arc<str>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Filter with JSONPath, e.g. $.items[?(@.id > 3)].name")
        });
        let sub = cx.subscribe(&filter, |this: &mut Self, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let q = input.read(cx).value().to_string();
                this.run_filter(q, cx);
            }
        });
        let mut me = Self {
            text: text.clone(),
            load: Load::Parsing,
            full: None,
            model: None,
            filter,
            filter_note: None,
            filtered: false,
            generation: 0,
            scroll: UniformListScrollHandle::new(),
            note: None,
            _sub: sub,
        };
        if text.len() > MAX_TREE_BYTES {
            me.load = Load::TooBig(text.len());
            // Keep no copy of a document the tree will never show.
            me.text = Arc::from("");
            return me;
        }
        let job = runtime().spawn_blocking(move || serde_json::from_str::<Value>(&text));
        cx.spawn(async move |this, cx| {
            let res = job.await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(Ok(v)) => {
                        let v = Arc::new(v);
                        this.full = Some(v.clone());
                        this.model = Some(TreeModel::new(v.clone()));
                        this.load = Load::Ready;
                    }
                    Ok(Err(e)) => this.load = Load::Failed(e.to_string()),
                    Err(e) => this.load = Load::Failed(e.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        me
    }

    fn run_filter(&mut self, query: String, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let query = query.trim().to_owned();
        if query.is_empty() {
            self.filter_note = None;
            if self.filtered
                && let Some(v) = &self.full
            {
                self.model = Some(TreeModel::new(v.clone()));
                self.filtered = false;
            }
            cx.notify();
            return;
        }
        let text = self.text.clone();
        let job = runtime().spawn_blocking(move || {
            let out = rigel_app_core::editor::jsonpath::filter(&text, &query)
                .map_err(|e| e.to_string())?;
            let v = serde_json::from_str::<Value>(&out.text).map_err(|e| e.to_string())?;
            Ok::<_, String>((v, out.count))
        });
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                match res {
                    Ok((v, n)) => {
                        let mut m = TreeModel::new(v);
                        m.expand_all();
                        this.model = Some(m);
                        this.filtered = true;
                        this.filter_note = Some((
                            true,
                            if n == 1 {
                                "1 match".into()
                            } else {
                                format!("{n} matches")
                            },
                        ));
                    }
                    // Keep the last good tree; show why the path failed.
                    Err(e) => this.filter_note = Some((false, e)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn toggle(&mut self, segs: &[Seg], cx: &mut Context<Self>) {
        if let Some(m) = &mut self.model {
            m.toggle(segs);
            cx.notify();
        }
    }

    fn copy_path(&mut self, segs: &[Seg], cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(path_string(segs)));
        self.note = Some("Copied path".into());
        cx.notify();
    }

    fn set_variable(&mut self, segs: &[Seg], cx: &mut Context<Self>) {
        if let Some(value) = self.model.as_ref().and_then(|m| m.value_text(segs)) {
            cx.emit(TreeEvent::SetVariable {
                path: path_string(segs),
                value,
            });
        }
    }

    fn copy_value(&mut self, segs: &[Seg], cx: &mut Context<Self>) {
        if let Some(t) = self.model.as_ref().and_then(|m| m.value_text(segs)) {
            cx.write_to_clipboard(ClipboardItem::new_string(t));
            self.note = Some("Copied value".into());
            cx.notify();
        }
    }
}

impl Render for TreeView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        match &self.load {
            Load::Parsing => return empty_state("Building tree...", "", p).into_any_element(),
            Load::Failed(e) => {
                return empty_state("Not valid JSON", e, p).into_any_element();
            }
            Load::TooBig(n) => {
                return empty_state(
                    "Too large for the tree view",
                    &format!(
                        "{} is over the {} MB limit. Use Pretty (virtualized) with Find.",
                        crate::model::human_size(*n as u64),
                        MAX_TREE_BYTES >> 20
                    ),
                    p,
                )
                .into_any_element();
            }
            Load::Ready => {}
        }
        let Some(model) = &self.model else {
            return div().into_any_element();
        };
        let rows: Arc<Vec<Row>> = Arc::new(model.rows().to_vec());
        let n = rows.len();
        let filtered = self.filtered;
        let entity = cx.entity();
        let list = uniform_list("tree-rows", n, move |range, _w, _cx| {
            range
                .map(|ix| row_el(&rows[ix], ix, filtered, p, entity.clone()))
                .collect::<Vec<_>>()
        })
        .track_scroll(self.scroll.clone())
        .size_full();

        let note = self.filter_note.clone();
        let toolbar = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(8.))
            .h(s(34.))
            .px(s(10.))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .flex_1()
                    .max_w(s(460.))
                    .h(s(26.))
                    .px(s(8.))
                    .rounded(s(6.))
                    .bg(p.c(p.bg))
                    .border_1()
                    .border_color(p.c(p.border))
                    .child(
                        Input::new(&self.filter)
                            .appearance(false)
                            .bordered(false)
                            .focus_bordered(false),
                    ),
            )
            .children(note.map(|(ok, t)| {
                div()
                    .text_size(s(font::S))
                    .text_color(if ok { p.c(p.muted) } else { p.c(p.err) })
                    .max_w(s(300.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(t)
            }))
            .child(div().flex_1())
            .children(self.note.clone().map(|t| {
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.accent))
                    .child(t)
            }))
            .child(
                icon_btn("tree-expand", "Expand all", "Open every node", p).on_click(cx.listener(
                    |this, _, _, cx| {
                        if let Some(m) = &mut this.model {
                            let capped = m.expand_all();
                            this.note = capped.then(|| "Expanded the first 20,000 nodes".into());
                            cx.notify();
                        }
                    },
                )),
            )
            .child(
                icon_btn("tree-collapse", "Collapse all", "Close every node", p).on_click(
                    cx.listener(|this, _, _, cx| {
                        if let Some(m) = &mut this.model {
                            m.collapse_all();
                            this.note = None;
                            cx.notify();
                        }
                    }),
                ),
            );

        div()
            .flex()
            .flex_col()
            .size_full()
            .child(toolbar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .font_family(font::MONO)
                    .text_size(px(crate::theme::editor_px()))
                    .child(list),
            )
            .into_any_element()
    }
}

fn row_el(
    r: &Row,
    ix: usize,
    filtered: bool,
    p: crate::theme::Palette,
    view: Entity<TreeView>,
) -> gpui::AnyElement {
    let segs = r.segs.clone();
    let (toggle_segs, path_segs, value_segs, var_segs) =
        (segs.clone(), segs.clone(), segs.clone(), segs);
    let expandable = r.expandable();
    let caret = if !expandable {
        " "
    } else if r.open {
        "▾"
    } else {
        "▸"
    };
    let value_color = match r.kind {
        Kind::Str => p.tok_str,
        Kind::Num => p.tok_num,
        Kind::Bool | Kind::Null => p.tok_lit,
        _ => p.tok_punct,
    };
    let summary = match r.kind {
        Kind::Object(n) => format!("{{ }} {n} {}", if n == 1 { "key" } else { "keys" }),
        Kind::Array(n) => format!("[ ] {n} {}", if n == 1 { "item" } else { "items" }),
        Kind::More(_) => String::new(),
        _ => r.preview.clone(),
    };
    let is_more = matches!(r.kind, Kind::More(_));
    let (v1, v2, v3, v4) = (view.clone(), view.clone(), view.clone(), view);
    let chip = |id: &'static str, text: &'static str| {
        div()
            .id((id, ix))
            .px(s(6.))
            .h(s(18.))
            .flex()
            .items_center()
            .rounded(s(4.))
            .text_size(s(font::XS))
            .text_color(p.c(p.muted))
            .bg(p.c(p.raised))
            .cursor_pointer()
            .hover(move |h| h.text_color(p.c(p.text)))
            .child(text)
    };
    let mut row = div()
        .id(("tree-row", ix))
        .group("tree-row")
        .flex()
        .items_center()
        .gap(s(6.))
        .h(px(ROW_H))
        .pl(s(10. + r.depth as f32 * 16.))
        .pr(s(10.))
        .hover(move |h| h.bg(p.c(p.raised)))
        .child(
            div()
                .w(s(12.))
                .flex_none()
                .text_color(p.c(p.faint))
                .child(caret),
        )
        .child(
            div()
                .flex_none()
                .text_color(p.c(if is_more { p.faint } else { p.tok_key }))
                .child(r.label.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(p.c(value_color))
                .child(summary),
        );
    if expandable {
        row = row
            .cursor_pointer()
            .on_click(move |_, _, cx| v1.update(cx, |t, cx| t.toggle(&toggle_segs, cx)));
    }
    if !is_more {
        row = row.child(
            div()
                .flex()
                .gap(s(4.))
                .invisible()
                .group_hover("tree-row", |g| g.visible())
                .when(!filtered, |d| {
                    d.child(chip("tree-cp", "Copy path").on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        v2.update(cx, |t, cx| t.copy_path(&path_segs, cx))
                    }))
                })
                .when(
                    !filtered && !matches!(r.kind, Kind::Object(_) | Kind::Array(_)),
                    |d| {
                        d.child(chip("tree-sv", "Set variable").on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            v4.update(cx, |t, cx| t.set_variable(&var_segs, cx))
                        }))
                    },
                )
                .child(chip("tree-cv", "Copy value").on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    v3.update(cx, |t, cx| t.copy_value(&value_segs, cx))
                })),
        );
    }
    row.into_any_element()
}
