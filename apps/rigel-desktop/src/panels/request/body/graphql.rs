//! GraphQL body mode: query and variables editors with schema fetching,
//! a completion popup, validation diagnostics and a schema explorer.
//!
//! The query/variables editors are created and committed by the Body panel;
//! this view owns everything schema related. Completion and validation come
//! from `rigel_engine::graphql` (pure functions of text and byte offsets).

use std::sync::{Arc, OnceLock};

use gpui::prelude::*;
use gpui::{Context, Entity, IntoElement, KeyDownEvent, Subscription, Window, div};
use gpui_component::input::{Input, InputEvent, InputState};
use rigel_engine::HttpClient;
use rigel_engine::graphql::{
    Completion, CompletionKind, Diagnostic, Schema, SchemaCache, complete, validate,
};

use super::graphql_plan::{
    FieldRow, Source, Status, diagnostic_row, field_rows, insertion_text, status_text,
};
use crate::exec::runtime;
use crate::model::{Draft, DraftEvent};
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{icon_btn, label, pill};
use crate::widgets::editor::{CodeEditor, Edited};
use crate::widgets::file_pick::pick_files;

const MAX_ITEMS: usize = 8;
const MAX_DIAGS: usize = 4;

/// The open workspace, for schema fetches: its policy and trust apply to them like to a
/// send (RIGEL-AUDIT-083). Kept up to date by the app when a workspace opens or closes.
#[derive(Clone, Default)]
pub struct ActiveWorkspace {
    /// Collection root (its `.rigel/policy.toml`).
    pub root: Option<std::path::PathBuf>,
    /// Project root (its trust).
    pub project_root: Option<std::path::PathBuf>,
}

impl gpui::Global for ActiveWorkspace {}

/// Guard and trust for a schema fetch in the open workspace. With none, org policy files
/// still apply. `Err` when the policy cannot be used.
fn fetch_safety(
    active: &ActiveWorkspace,
) -> Result<
    (
        Option<std::sync::Arc<dyn rigel_engine::single::SendGuard>>,
        rigel_engine::Trust,
    ),
    String,
> {
    let (root, trusted) = match (&active.root, &active.project_root) {
        (Some(root), Some(project)) => (
            root.clone(),
            crate::trust::WorkspaceTrust::open(project).level() == rigel_engine::Trust::Full,
        ),
        // No workspace: a request the user typed; only org policy files apply.
        _ => (std::path::PathBuf::from("."), true),
    };
    let loaded = crate::panels::safety::policy::enforced(&root, trusted && active.root.is_some())?;
    let guard = (!loaded.policy.is_empty()).then(|| {
        crate::panels::safety::guard(loaded.policy, None, None, false)
            as std::sync::Arc<dyn rigel_engine::single::SendGuard>
    });
    let trust = if trusted {
        rigel_engine::Trust::Full
    } else {
        rigel_engine::Trust::Restricted
    };
    Ok((guard, trust))
}

fn cache() -> &'static SchemaCache {
    static C: OnceLock<SchemaCache> = OnceLock::new();
    C.get_or_init(SchemaCache::default)
}

fn client() -> &'static HttpClient {
    static C: OnceLock<HttpClient> = OnceLock::new();
    C.get_or_init(|| HttpClient::new(None))
}

/// The completion popup state.
struct Popup {
    start: usize,
    end: usize,
    items: Vec<Completion>,
    selected: usize,
}

/// The GraphQL mode view.
pub struct GraphqlView {
    draft: Entity<Draft>,
    query: Entity<CodeEditor>,
    vars: Entity<CodeEditor>,
    search: Entity<InputState>,
    schema: Option<Arc<Schema>>,
    url: String,
    status: Status,
    popup: Option<Popup>,
    diags: Vec<Diagnostic>,
    diag_rows: Vec<String>,
    explorer: bool,
    selected: Option<String>,
    /// Set when we edited the query ourselves: the next `Edited` must not
    /// reopen the popup.
    suppress: bool,
    _subs: Vec<Subscription>,
}

impl GraphqlView {
    /// Build the view around the Body panel's editors.
    pub fn new(
        draft: Entity<Draft>,
        query: Entity<CodeEditor>,
        vars: Entity<CodeEditor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search types"));
        let subs = vec![
            cx.subscribe(&query, |this: &mut Self, _, _: &Edited, cx| {
                this.on_query_edited(cx)
            }),
            cx.subscribe_in(
                &search,
                window,
                |_: &mut Self, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        cx.notify();
                    }
                },
            ),
            cx.subscribe(&draft, |this: &mut Self, _, _: &DraftEvent, cx| {
                this.follow_url(cx)
            }),
        ];
        let mut this = Self {
            draft,
            query,
            vars,
            search,
            schema: None,
            url: String::new(),
            status: Status::Missing,
            popup: None,
            diags: vec![],
            diag_rows: vec![],
            explorer: false,
            selected: None,
            suppress: false,
            _subs: subs,
        };
        this.follow_url(cx);
        this
    }

    /// Pick up a cached schema when the request URL changes.
    fn follow_url(&mut self, cx: &mut Context<Self>) {
        let url = self.draft.read(cx).request.url.trim().to_owned();
        if url == self.url {
            return;
        }
        self.url = url;
        if self.status == Status::Fetching {
            return;
        }
        match cache().get(&self.url) {
            Some(s) => self.set_schema(s, Source::Cached, cx),
            None => {
                self.schema = None;
                self.status = Status::Missing;
                self.diags.clear();
                self.diag_rows.clear();
            }
        }
        cx.notify();
    }

    fn set_schema(&mut self, schema: Arc<Schema>, source: Source, cx: &mut Context<Self>) {
        self.status = Status::Ready {
            types: schema.type_count(),
            source,
        };
        self.selected = schema.query_type.clone();
        self.schema = Some(schema);
        self.revalidate(cx);
    }

    fn revalidate(&mut self, cx: &mut Context<Self>) {
        let (Some(schema), text) = (&self.schema, self.query.read(cx).text()) else {
            self.diags.clear();
            self.diag_rows.clear();
            return;
        };
        self.diags = validate(schema, &text);
        self.diag_rows = self
            .diags
            .iter()
            .map(|d| diagnostic_row(&text, d))
            .collect();
    }

    fn on_query_edited(&mut self, cx: &mut Context<Self>) {
        self.revalidate(cx);
        let skip = std::mem::take(&mut self.suppress);
        self.popup = None;
        if !skip && let Some(schema) = self.schema.clone() {
            let (text, caret) = {
                let q = self.query.read(cx);
                (q.text(), q.caret_byte())
            };
            let r = complete(&schema, &text, caret);
            let typing = r.start < caret;
            let trigger = text[..caret]
                .chars()
                .next_back()
                .is_some_and(|c| matches!(c, '{' | '(' | '$' | '@' | ':' | '.'));
            if !r.items.is_empty() && (typing || trigger) {
                let mut items = r.items;
                items.truncate(MAX_ITEMS);
                // Typing the whole word of the only candidate: nothing to add.
                let exact = items.len() == 1
                    && text[r.start..r.end] == items[0].label
                    && items[0].insert == items[0].label;
                if !exact {
                    self.popup = Some(Popup {
                        start: r.start,
                        end: r.end,
                        items,
                        selected: 0,
                    });
                }
            }
        }
        cx.notify();
    }

    // ---- schema loading ---------------------------------------------------

    fn fetch(&mut self, refresh: bool, cx: &mut Context<Self>) {
        if self.status == Status::Fetching {
            return;
        }
        let req = self.draft.read(cx).request.clone();
        if req.url.trim().is_empty() {
            self.status = Status::Failed("Enter the endpoint URL first".to_owned());
            cx.notify();
            return;
        }
        let active = cx
            .try_global::<ActiveWorkspace>()
            .cloned()
            .unwrap_or_default();
        let (guard, trust) = match fetch_safety(&active) {
            Ok(x) => x,
            Err(e) => {
                self.status = Status::Failed(format!("Policy: {e}"));
                cx.notify();
                return;
            }
        };
        self.status = Status::Fetching;
        let was_cached = !refresh && cache().get(&req.url).is_some();
        // The engine's auth futures are not `Send`: run on a blocking thread
        // with its own single-threaded runtime.
        let handle = runtime().spawn_blocking(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?
                .block_on(cache().load(client(), &req, refresh, guard.as_ref(), trust))
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let res = handle.await.unwrap_or_else(|e| Err(e.to_string()));
            this.update(cx, |this, cx| {
                match res {
                    Ok(s) => {
                        let src = if was_cached {
                            Source::Cached
                        } else {
                            Source::Introspection
                        };
                        this.set_schema(s, src, cx);
                    }
                    Err(e) => this.status = Status::Failed(e),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn load_sdl(&mut self, cx: &mut Context<Self>) {
        let fut = pick_files(cx, false, "Choose SDL file");
        cx.spawn(async move |this, cx| {
            let Some(path) = fut.await.and_then(|v| v.into_iter().next()) else {
                return;
            };
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let parsed = runtime()
                .spawn_blocking(move || {
                    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
                    Schema::from_sdl(&text).map_err(|e| e.to_string())
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            this.update(cx, |this, cx| {
                match parsed {
                    Ok(schema) => {
                        let s = cache().insert(&this.url, schema);
                        this.set_schema(s, Source::Sdl(name), cx);
                    }
                    Err(e) => this.status = Status::Failed(e),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- completion ---------------------------------------------------------

    fn accept(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(popup) = self.popup.take() else {
            return;
        };
        let Some(item) = popup.items.get(ix) else {
            return;
        };
        self.suppress = true;
        let insert = item.insert.clone();
        self.query.update(cx, |q, cx| {
            q.replace_bytes(popup.start..popup.end, &insert, cx);
            q.focus(window);
        });
        cx.notify();
    }

    fn insert_field(&mut self, snippet: &str, window: &mut Window, cx: &mut Context<Self>) {
        let snippet = snippet.to_owned();
        self.suppress = true;
        self.query.update(cx, |q, cx| {
            let at = q.caret_byte();
            let ins = insertion_text(&q.text(), at, &snippet);
            q.replace_bytes(at..at, &ins, cx);
            q.focus(window);
        });
        self.popup = None;
        cx.notify();
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(popup) = self.popup.as_mut() else {
            return;
        };
        let n = popup.items.len();
        let handled = match ev.keystroke.key.as_str() {
            "down" => {
                popup.selected = (popup.selected + 1) % n;
                true
            }
            "up" => {
                popup.selected = (popup.selected + n - 1) % n;
                true
            }
            "tab" | "enter" => {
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

    // ---- rendering ------------------------------------------------------------

    fn toolbar(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let color = match &self.status {
            Status::Missing => p.muted,
            Status::Fetching => p.info,
            Status::Ready { .. } => p.ok,
            Status::Failed(_) => p.err,
        };
        let fetching = self.status == Status::Fetching;
        let ready = self.schema.is_some();
        let bad = self.diags.len();
        div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(6.))
            .child(label("Query", p))
            .child(div().flex_1())
            .child(pill(status_text(&self.status), p.c(color)))
            .when(bad > 0, |d| {
                d.child(pill(
                    format!("{bad} problem{}", if bad == 1 { "" } else { "s" }),
                    p.c(p.err),
                ))
            })
            .child(
                icon_btn(
                    "gql-fetch",
                    if ready {
                        "Refresh schema"
                    } else {
                        "Fetch schema"
                    },
                    "Introspect the endpoint with this request's URL, headers and auth",
                    p,
                )
                .when(fetching, |b| b.opacity(0.5))
                .on_click(cx.listener(|this, _, _, cx| this.fetch(true, cx))),
            )
            .child(
                icon_btn(
                    "gql-sdl",
                    "Load SDL…",
                    "Use a .graphql schema file instead",
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| this.load_sdl(cx))),
            )
            .child(
                icon_btn(
                    "gql-explorer",
                    if self.explorer {
                        "Hide explorer"
                    } else {
                        "Explorer"
                    },
                    "Browse the schema",
                    p,
                )
                .when(!ready, |b| b.opacity(0.5))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.explorer = !this.explorer;
                    cx.notify();
                })),
            )
    }

    fn editor_box(&self, child: gpui::AnyView, p: Palette) -> gpui::Div {
        div()
            .relative()
            .flex_1()
            .min_h(s(90.))
            .rounded(s(radius::M))
            .border_1()
            .border_color(p.c(p.border))
            .bg(p.c(p.bg))
            .child(div().size_full().overflow_hidden().child(child))
    }

    fn popup_view(&self, p: Palette, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let popup = self.popup.as_ref()?;
        let rows = popup.items.iter().enumerate().map(|(i, item)| {
            let on = i == popup.selected;
            let tag = match item.kind {
                CompletionKind::Field => "field",
                CompletionKind::Argument => "arg",
                CompletionKind::EnumValue => "value",
                CompletionKind::Variable => "var",
                CompletionKind::Fragment => "fragment",
                CompletionKind::Type => "type",
                CompletionKind::Directive => "directive",
                CompletionKind::Keyword => "keyword",
            };
            crate::qa::idiv(("gql-sug", i))
                .flex()
                .items_center()
                .gap(s(10.))
                .h(s(24.))
                .px(s(8.))
                .cursor_pointer()
                .when(on, |d| d.bg(p.c(p.raised)))
                .hover(move |h| h.bg(p.c(p.raised)))
                .on_click(cx.listener(move |this, _, window, cx| this.accept(i, window, cx)))
                .child(
                    div()
                        .text_color(p.c(if item.deprecated { p.faint } else { p.text }))
                        .when(item.deprecated, |d| d.line_through())
                        .child(item.label.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.info))
                        .child(item.detail.clone()),
                )
                .child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(tag),
                )
        });
        Some(
            div()
                .absolute()
                .left(s(10.))
                .bottom(s(10.))
                .w(s(420.))
                .rounded(s(radius::M))
                .bg(p.c(p.chrome))
                .border_1()
                .border_color(p.c(p.border))
                .shadow_md()
                .py(s(3.))
                .font_family(font::MONO)
                .text_size(s(font::S))
                .children(rows),
        )
    }

    fn diagnostics_view(&self, p: Palette) -> Option<gpui::Div> {
        if self.diag_rows.is_empty() {
            return None;
        }
        let more = self.diag_rows.len().saturating_sub(MAX_DIAGS);
        Some(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(s(2.))
                .px(s(8.))
                .py(s(4.))
                .rounded(s(radius::M))
                .border_1()
                .border_color(p.c(p.err))
                .font_family(font::MONO)
                .text_size(s(font::XS))
                .text_color(p.c(p.err))
                .children(
                    self.diag_rows
                        .iter()
                        .take(MAX_DIAGS)
                        .map(|r| div().child(r.clone())),
                )
                .when(more > 0, |d| d.child(div().child(format!("+{more} more")))),
        )
    }

    fn explorer_view(&self, p: Palette, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let schema = self.schema.clone()?;
        let q = self.search.read(cx).value().to_string();
        let types = schema.search_types(&q);
        let list = types.iter().take(80).enumerate().map(|(i, t)| {
            let name = t.name.clone();
            let on = self.selected.as_deref() == Some(t.name.as_str());
            crate::qa::idiv(("gql-type", i))
                .flex()
                .items_center()
                .gap(s(6.))
                .h(s(22.))
                .px(s(6.))
                .rounded(s(5.))
                .cursor_pointer()
                .text_size(s(font::S))
                .text_color(p.c(if on { p.text } else { p.muted }))
                .when(on, |d| d.bg(p.c(p.raised)))
                .hover(move |h| h.bg(p.c(p.raised)).text_color(p.c(p.text)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected = Some(name.clone());
                    cx.notify();
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .child(t.name.clone()),
                )
                .child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(t.kind.label()),
                )
        });
        let rows: Vec<FieldRow> = self
            .selected
            .as_deref()
            .and_then(|n| schema.get(n))
            .map(field_rows)
            .unwrap_or_default();
        let detail = rows.into_iter().enumerate().map(|(i, r)| {
            let snippet = r.snippet.clone();
            let target = r.target.clone();
            let can_go = schema
                .get(&target)
                .is_some_and(|t| !t.name.starts_with("__"))
                && !r.ty.is_empty();
            crate::qa::idiv(("gql-field", i))
                .flex()
                .items_center()
                .gap(s(4.))
                .min_h(s(22.))
                .px(s(6.))
                .rounded(s(5.))
                .cursor_pointer()
                .font_family(font::MONO)
                .text_size(s(font::XS))
                .text_color(p.c(if r.deprecated { p.faint } else { p.text }))
                .hover(move |h| h.bg(p.c(p.raised)))
                .on_click(
                    cx.listener(move |this, _, window, cx| this.insert_field(&snippet, window, cx)),
                )
                .child(div().when(r.deprecated, |d| d.line_through()).child(r.name))
                .child(div().text_color(p.c(p.faint)).child(r.args))
                .child(
                    crate::qa::idiv(("gql-goto", i))
                        .text_color(p.c(p.info))
                        .when(can_go, |d| {
                            d.hover(|h| h.underline()).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.selected = Some(target.clone());
                                    cx.notify();
                                },
                            ))
                        })
                        .child(if r.ty.is_empty() {
                            String::new()
                        } else {
                            format!(": {}", r.ty)
                        }),
                )
        });
        Some(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .w(s(280.))
                .min_h_0()
                .gap(s(6.))
                .child(label("Schema", p))
                .child(Input::new(&self.search))
                .child(
                    crate::qa::idiv("gql-types")
                        .flex()
                        .flex_col()
                        .flex_none()
                        .max_h(s(150.))
                        .overflow_y_scroll()
                        .children(list),
                )
                .child(label(self.selected.as_deref().unwrap_or("Fields"), p))
                .child(
                    crate::qa::idiv("gql-fields")
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .children(detail),
                )
                .child(
                    div()
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child("Click a field to insert it at the caret."),
                ),
        )
    }
}

impl Render for GraphqlView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let toolbar = self.toolbar(p, cx);
        let popup = self.popup_view(p, cx);
        let diags = self.diagnostics_view(p);
        let note = match &self.status {
            Status::Failed(e) => Some(
                div()
                    .flex_none()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.err))
                    .child(e.clone()),
            ),
            _ => None,
        };
        let explorer = if self.explorer {
            self.explorer_view(p, cx)
        } else {
            None
        };
        let query_box = self
            .editor_box(self.query.clone().into(), p)
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                this.on_key(ev, window, cx);
            }))
            .children(popup);
        let vars_box = self.editor_box(self.vars.clone().into(), p);
        let main = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap(s(6.))
            .child(toolbar)
            .children(note)
            .child(query_box)
            .children(diags)
            .child(label("Variables (JSON)", p))
            .child(vars_box);
        div()
            .flex()
            .size_full()
            .min_h_0()
            .gap(s(10.))
            .child(main)
            .children(explorer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RIGEL-AUDIT-083: a schema fetch in an untrusted project ignores the request's own
    /// network settings, and a trusted project's broken policy stops it.
    #[test]
    fn schema_fetches_follow_trust_and_policy() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("p");
        rigel_model::project::create_project(&project, "P").unwrap();
        let root = project.join("collections/c");
        std::fs::create_dir_all(root.join(".rigel")).unwrap();
        std::fs::write(root.join(".rigel/policy.toml"), "not toml [").unwrap();
        let active = ActiveWorkspace {
            root: Some(root.clone()),
            project_root: Some(project.clone()),
        };
        let (_, trust) = fetch_safety(&active).unwrap();
        assert_eq!(trust, rigel_engine::Trust::Restricted);
        crate::trust::WorkspaceTrust::trust_created(&project);
        let e = fetch_safety(&active).err().unwrap();
        assert!(e.contains("cannot be used"), "{e}");
        std::fs::write(
            root.join(".rigel/policy.toml"),
            "version = 1\n[[rule]]\nid = \"h\"\ndeny_hosts = [\"evil.com\"]\n",
        )
        .unwrap();
        let (guard, trust) = fetch_safety(&active).unwrap();
        assert_eq!(trust, rigel_engine::Trust::Full);
        let g = guard.unwrap();
        assert!(
            g.check_op("introspect", "https://evil.com/graphql")
                .is_err()
        );
    }
}
