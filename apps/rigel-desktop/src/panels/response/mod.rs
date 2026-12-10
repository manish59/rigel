//! Response section: status strip, view switcher and the views.
//!
//! Views: Pretty and Raw share the [`viewer::Viewer`] entity; Headers and
//! Cookies are plain render functions; Tests is an entity. To add
//! a view, add a variant to [`RView`], a module here, and a match arm in
//! [`ResponseView::body`].

use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    AnyView, ClipboardItem, Context, Entity, FontWeight, IntoElement, UniformListScrollHandle,
    Window, div, px,
};

use crate::exec::{Resp, RespState, runtime};
use crate::json::Doc;
use crate::model::human_size;
use crate::theme::{font, pal, radius, s};
use crate::ui::{empty_state, icon_btn, pill};

pub mod cookies;
pub mod curl;
pub mod error;
pub mod headers;
pub mod output;
pub mod preview;
pub mod sent;
pub mod setvar;
pub mod tests;
pub mod timeline;
pub mod tree;
pub mod tree_model;
pub mod viewer;

use viewer::Viewer;

/// Which view of the response is showing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RView {
    /// Pretty-printed and highlighted body.
    Pretty,
    /// Body exactly as received.
    Raw,
    /// Response headers.
    Headers,
    /// Parsed `Set-Cookie` headers.
    Cookies,
    /// Script test results.
    Tests,
    /// Rendered image or HTML.
    Preview,
    /// Collapsible JSON tree with copy path / value and a JSONPath filter.
    Tree,
    /// Phase timings, redirects and script steps.
    Timeline,
    /// What this send's scripts printed, by script.
    Output,
    /// The request exactly as sent.
    Request,
}

impl RView {
    /// Stable name used in the session sidecar.
    pub fn name(self) -> &'static str {
        match self {
            RView::Pretty => "pretty",
            RView::Raw => "raw",
            RView::Headers => "headers",
            RView::Cookies => "cookies",
            RView::Tests => "tests",
            RView::Preview => "preview",
            RView::Tree => "tree",
            RView::Timeline => "timeline",
            RView::Output => "output",
            RView::Request => "request",
        }
    }

    /// Inverse of [`RView::name`].
    pub fn from_name(n: &str) -> Option<RView> {
        [
            RView::Pretty,
            RView::Raw,
            RView::Headers,
            RView::Cookies,
            RView::Tests,
            RView::Preview,
            RView::Tree,
            RView::Timeline,
            RView::Output,
            RView::Request,
        ]
        .into_iter()
        .find(|v| v.name() == n)
    }

    pub(crate) const ALL: [(RView, &'static str); 10] = [
        (RView::Pretty, "Pretty"),
        (RView::Tree, "Tree"),
        (RView::Raw, "Raw"),
        (RView::Headers, "Headers"),
        (RView::Cookies, "Cookies"),
        (RView::Tests, "Tests"),
        (RView::Output, "Output"),
        (RView::Timeline, "Timeline"),
        (RView::Preview, "Preview"),
        (RView::Request, "Request"),
    ];
}

/// The response section of one tab.
pub struct ResponseView {
    state: RespState,
    view: RView,
    pretty: Option<Entity<Viewer>>,
    raw: Option<Entity<Viewer>>,
    raw_building: bool,
    tests: Option<Entity<tests::TestsView>>,
    preview: Option<AnyView>,
    tree: Option<Entity<tree::TreeView>>,
    /// View and scroll to apply when the response arrives (session restore).
    restore: Option<(Option<RView>, f32)>,
    /// The failed-request details disclosure is open.
    error_details: bool,
    /// Transient message ("Copied", "Saved to ...").
    note: Option<String>,
    /// The "Set as variable" form, when open.
    setvar: Option<setvar::SetVarForm>,
    /// Script output grouped by script (built once per response).
    output: Vec<output::Group>,
    /// Script output of a send that failed before a response.
    failed_output: Vec<output::Group>,
    /// The Request tab shows secret values.
    reveal: bool,
    _tree_sub: Option<gpui::Subscription>,
}

impl ResponseView {
    /// An empty response section.
    pub fn new() -> Self {
        Self {
            state: RespState::Idle,
            view: RView::Pretty,
            pretty: None,
            raw: None,
            raw_building: false,
            tests: None,
            preview: None,
            tree: None,
            restore: None,
            error_details: false,
            note: None,
            setvar: None,
            output: Vec::new(),
            failed_output: Vec::new(),
            reveal: false,
            _tree_sub: None,
        }
    }

    /// Replace the state (new response, loading, error).
    pub fn set_state(&mut self, state: RespState, cx: &mut Context<Self>) {
        self.pretty = None;
        self.raw = None;
        self.raw_building = false;
        self.preview = None;
        self.tree = None;
        self.failed_output.clear();
        self.reveal = false;
        self.output = match &state {
            RespState::Done(r) => output::groups(&r.console),
            _ => Vec::new(),
        };
        log_script_errors(&self.output, cx);
        if let RespState::Done(r) = &state {
            let doc = r.doc.clone();
            self.pretty = Some(cx.new(|cx| Viewer::new(doc, cx)));
        }
        // Feed the Tests view (it keeps its filter across sends).
        if let RespState::Done(r) = &state {
            let results = r.tests.clone();
            self.tests_view(cx)
                .update(cx, |t, cx| t.set_results(&results, cx));
        } else if let Some(t) = &self.tests {
            t.update(cx, |t, cx| t.set_results(&[], cx));
        }
        self.state = state;
        // Screenshot runs: `RIGEL_DEMO_RESP_VIEW=tree|raw|headers|...` picks the view.
        if let Ok(v) = std::env::var("RIGEL_DEMO_RESP_VIEW")
            && self.restore.is_none()
            && matches!(self.state, RespState::Done(_))
        {
            self.restore = Some((RView::from_name(&v), 0.0));
        }
        if matches!(self.state, RespState::Done(_)) {
            self.apply_restore(cx);
        }
        self.error_details = false;
        self.note = None;
        cx.notify();
    }

    /// What the scripts of a send that failed before a response printed
    /// (shown under the error).
    pub fn set_failed_output(
        &mut self,
        lines: Vec<rigel_script::ConsoleLine>,
        cx: &mut Context<Self>,
    ) {
        self.failed_output = output::groups(&lines);
        log_script_errors(&self.failed_output, cx);
        cx.notify();
    }

    /// Copy grouped script output (`failed`: the failed send's).
    fn copy_output(&mut self, failed: bool, cx: &mut Context<Self>) {
        let groups = if failed {
            &self.failed_output
        } else {
            &self.output
        };
        cx.write_to_clipboard(ClipboardItem::new_string(output::copy_text(groups)));
        self.note = Some("Copied".into());
        cx.notify();
    }

    /// The Copy button of an output list.
    fn output_copy_btn(
        &self,
        failed: bool,
        p: crate::theme::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        icon_btn("resp-output-copy", "Copy", "Copy all script output", p)
            .on_click(cx.listener(move |this, _, _, cx| this.copy_output(failed, cx)))
            .into_any_element()
    }

    /// Reveal toggle, Copy and Copy as cURL of the Request tab.
    fn request_tools(
        &self,
        sent: &sent::Sent,
        p: crate::theme::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let reveal = self.reveal;
        let (copy, curl) = (sent.copy_text(reveal), sent.curl());
        div()
            .flex()
            .items_center()
            .gap(s(2.))
            .when(sent.has_secrets(), |d| {
                d.child(
                    icon_btn(
                        "resp-request-reveal",
                        if reveal { "@eye-off Hide" } else { "@eye Show" },
                        if reveal {
                            "Mask secret values again"
                        } else {
                            "Show the secret values that were sent"
                        },
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.reveal = !this.reveal;
                        cx.notify();
                    })),
                )
            })
            .child(
                icon_btn("resp-request-copy", "Copy", "Copy the request as text", p).on_click(
                    cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                        this.note = Some("Copied".into());
                        cx.notify();
                    }),
                ),
            )
            .child(
                icon_btn(
                    "resp-request-curl",
                    "cURL",
                    "Copy the request as sent as a cURL command (secrets included)",
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(curl.clone()));
                    this.note = Some("Copied as cURL".into());
                    cx.notify();
                })),
            )
            .into_any_element()
    }

    fn tests_view(&mut self, cx: &mut Context<Self>) -> Entity<tests::TestsView> {
        self.tests
            .get_or_insert_with(|| tests::build_entity(cx))
            .clone()
    }

    /// Current state.
    pub fn state(&self) -> &RespState {
        &self.state
    }

    /// The finished response, if any.
    pub fn response(&self) -> Option<Arc<Resp>> {
        match &self.state {
            RespState::Done(r) => Some(r.clone()),
            _ => None,
        }
    }

    /// Scroll handle of the Pretty view (used by the benchmark).
    pub fn pretty_scroll(&self, cx: &gpui::App) -> Option<UniformListScrollHandle> {
        self.pretty.as_ref().map(|v| v.read(cx).scroll.clone())
    }

    fn current_viewer(&self) -> Option<&Entity<Viewer>> {
        match self.view {
            RView::Pretty => self.pretty.as_ref(),
            RView::Raw => self.raw.as_ref(),
            _ => None,
        }
    }

    /// Open find in the current text view.
    pub fn find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.view, RView::Pretty | RView::Raw) {
            self.set_view(RView::Pretty, cx);
        }
        if let Some(v) = self.current_viewer().cloned() {
            v.update(cx, |v, cx| v.open_find(window, cx));
        }
    }

    /// Close find if open. Returns whether anything was closed.
    pub fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match self.current_viewer().cloned() {
            Some(v) if v.read(cx).find_open() => {
                v.update(cx, |v, cx| v.close_find(window, cx));
                true
            }
            _ => false,
        }
    }

    /// Copy the selection (or the whole body) to the clipboard.
    pub fn copy(&mut self, cx: &mut Context<Self>) {
        let text = match self.current_viewer() {
            Some(v) => v.read(cx).copy_text(),
            None => match &self.state {
                RespState::Done(r) => r.doc.text.clone(),
                _ => return,
            },
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.note = Some("Copied".into());
        cx.notify();
    }

    /// Save the body to a file chosen by the user.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.response() else { return };
        let dir = directories::UserDirs::new()
            .and_then(|d| d.download_dir().map(|p| p.to_owned()))
            .unwrap_or_else(std::env::temp_dir);
        let rx = cx.prompt_for_new_path(&dir, None);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let res = runtime()
                .spawn_blocking(move || {
                    // The raw body when we kept it, else the (pretty) text.
                    let r2 = r.clone();
                    let bytes: &[u8] = if r2.body.is_empty() {
                        r2.doc.text.as_bytes()
                    } else {
                        &r2.body
                    };
                    std::fs::write(&path, bytes).map(|_| path)
                })
                .await;
            this.update(cx, |this, cx| {
                this.note = Some(match res {
                    Ok(Ok(p)) => format!("Saved to {}", p.display()),
                    Ok(Err(e)) => format!("Save failed: {e}"),
                    Err(e) => format!("Save failed: {e}"),
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// View name and scroll offset (px) for session restore.
    pub fn ui_state(&self, cx: &gpui::App) -> (String, f32) {
        let y = self
            .pretty_scroll(cx)
            .map(|h| {
                use gpui_component::PixelsExt as _;
                use gpui_component::scroll::ScrollbarHandle as _;
                -h.offset().y.as_f32()
            })
            .unwrap_or(0.0);
        (self.view.name().to_owned(), y.max(0.0))
    }

    /// Re-apply a saved view and scroll offset; when the response has not
    /// arrived yet (cache restore is asynchronous) it is applied on arrival.
    pub fn restore_ui(&mut self, view: &str, scroll: f32, cx: &mut Context<Self>) {
        self.restore = Some((RView::from_name(view), scroll));
        if matches!(self.state, RespState::Done(_)) {
            self.apply_restore(cx);
        }
    }

    fn apply_restore(&mut self, cx: &mut Context<Self>) {
        let Some((view, y)) = self.restore.take() else {
            return;
        };
        if let Some(v) = view {
            self.set_view(v, cx);
        }
        if y > 0.0
            && let Some(h) = self.pretty_scroll(cx)
        {
            use gpui_component::scroll::ScrollbarHandle as _;
            h.set_offset(gpui::point(px(0.), px(-y)));
        }
        cx.notify();
    }

    fn set_view(&mut self, v: RView, cx: &mut Context<Self>) {
        self.view = v;
        if v == RView::Raw && self.raw.is_none() && !self.raw_building {
            self.build_raw(cx);
        }
        cx.notify();
    }

    fn build_raw(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.response() else { return };
        if r.body.is_empty() {
            // Cached restore: no raw body kept; show the stored text.
            let doc = r.doc.clone();
            self.raw = Some(cx.new(|cx| Viewer::new(doc, cx)));
            return;
        }
        self.raw_building = true;
        let body = r.body.clone();
        let pretty = r.doc.clone();
        let job = runtime().spawn_blocking(move || {
            // A body that is already the pretty text (pretty JSON, plain text)
            // indexes to the same document: share it instead of a second copy.
            if pretty.text.as_bytes() == &body[..] {
                pretty
            } else {
                Doc::build_slice(&body, false)
            }
        });
        let built_for = Arc::downgrade(&r);
        drop(r);
        cx.spawn(async move |this, cx| {
            if let Ok(doc) = job.await {
                this.update(cx, |this, cx| {
                    // A response replaced or cleared meanwhile must not get the
                    // old body back (it kept a whole extra document alive).
                    let current = this.response().is_some_and(|cur| {
                        built_for
                            .upgrade()
                            .is_some_and(|old| Arc::ptr_eq(&old, &cur))
                    });
                    if !current {
                        return;
                    }
                    this.raw = Some(cx.new(|cx| Viewer::new(doc, cx)));
                    this.raw_building = false;
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    fn body(
        &mut self,
        r: &Arc<Resp>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let p = pal(cx);
        match self.view {
            RView::Pretty => match &self.pretty {
                Some(v) => v.clone().into_any_element(),
                None => div().into_any_element(),
            },
            RView::Raw => match &self.raw {
                Some(v) => v.clone().into_any_element(),
                None => empty_state("Preparing raw view…", "", p).into_any_element(),
            },
            RView::Tree if r.doc.is_json => {
                if self.tree.is_none() {
                    // Copied once, when the tree is created (this ran on every
                    // frame: a 200 MB response copied 200 MB per frame).
                    let text: Arc<str> = Arc::from(r.doc.text.as_str());
                    let tree = cx.new(|cx| tree::TreeView::new(text, window, cx));
                    self._tree_sub = Some(cx.subscribe_in(
                        &tree,
                        window,
                        |this: &mut Self, _, ev: &tree::TreeEvent, window, cx| {
                            let tree::TreeEvent::SetVariable { path, value } = ev;
                            this.open_set_var(
                                rigel_model::ExtractFrom::Json,
                                path.clone(),
                                value.clone(),
                                window,
                                cx,
                            );
                        },
                    ));
                    self.tree = Some(tree);
                }
                self.tree
                    .clone()
                    .map(|t| t.into_any_element())
                    .unwrap_or_else(|| div().into_any_element())
            }
            RView::Tree => empty_state("No tree", "Only JSON responses have a tree view.", p)
                .into_any_element(),
            RView::Headers => {
                let me = cx.entity();
                headers::view(&r.headers, p, move |name, value, window, cx| {
                    me.update(cx, |v, cx| {
                        v.open_set_var(rigel_model::ExtractFrom::Header, name, value, window, cx)
                    })
                })
                .into_any_element()
            }
            RView::Cookies => cookies::view(&r.headers, p),
            RView::Tests => self.tests_view(cx).into_any_element(),
            RView::Output => {
                let copy = self.output_copy_btn(false, p, cx);
                output::view(&self.output, copy, p)
            }
            RView::Request => match &r.sent {
                Some(sent) => {
                    let tools = self.request_tools(sent, p, cx);
                    sent::view(sent, self.reveal, tools, p)
                }
                None => empty_state(
                    "No request details",
                    "This response was restored, so what was sent is not known. Send again to see it.",
                    p,
                )
                .into_any_element(),
            },
            RView::Timeline => match &r.timeline {
                Some(t) => timeline::view(t, p).into_any_element(),
                None => empty_state(
                    "No timeline",
                    "This response was restored from cache, so it has no timings.",
                    p,
                )
                .into_any_element(),
            },
            RView::Preview => match preview::kind_of(r) {
                Some(kind) => self
                    .preview
                    .get_or_insert_with(|| {
                        cx.new(|cx| preview::PreviewView::new(r, kind, cx)).into()
                    })
                    .clone()
                    .into_any_element(),
                None => empty_state("No preview", "Only images and HTML can be previewed.", p)
                    .into_any_element(),
            },
        }
    }
}

impl Default for ResponseView {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for ResponseView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let shell = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .size_full()
            .rounded(s(radius::L))
            .bg(p.c(p.panel))
            .border_1()
            .border_color(p.c(p.border))
            .overflow_hidden();
        match &self.state {
            RespState::Idle => shell.child(empty_state(
                "Ready when you are",
                &crate::ui::plat(
                    "Press Send (or ⌘↵) to run this request. If the URL uses {{variables}}, pick an environment first.",
                ),
                p,
            )),
            RespState::Loading => shell.child(empty_state(
                "Waiting for response…",
                &crate::ui::plat("Request in flight. Press ⌘. to cancel."),
                p,
            )),
            RespState::Error(e) => {
                let e = e.clone();
                let err = self.render_error(&e, p, cx);
                if self.failed_output.is_empty() {
                    shell.child(err)
                } else {
                    // What the scripts printed before the send stopped.
                    let copy = self.output_copy_btn(true, p, cx);
                    shell.child(div().flex_none().max_h(s(280.)).child(err)).child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .border_t_1()
                            .border_color(p.c(p.border))
                            .child(output::view(&self.failed_output, copy, p)),
                    )
                }
            }
            RespState::Done(resp) => {
                let resp = resp.clone();
                let col = p.c(p.status(resp.status));
                let stat = |label: &str, v: String| {
                    div()
                        .flex()
                        .gap(s(5.))
                        .text_size(s(font::S))
                        .child(div().text_color(p.c(p.faint)).child(label.to_owned()))
                        .child(div().text_color(p.c(p.text)).child(v))
                };
                let previewable = preview::kind_of(&resp).is_some();
                let text_view = matches!(self.view, RView::Pretty | RView::Raw);
                let has_timeline = resp.timeline.is_some();
                let has_sent = resp.sent.is_some();
                let out_lines = output::count(&resp.console);
                let is_text = !resp.doc.text.is_empty();
                let switcher = RView::ALL
                    .iter()
                    .filter(|(v, _)| *v != RView::Preview || previewable)
                    .filter(|(v, _)| *v != RView::Timeline || has_timeline)
                    .filter(|(v, _)| *v != RView::Tree || resp.doc.is_json)
                    .filter(|(v, _)| *v != RView::Request || has_sent)
                    .map(|&(v, name)| {
                        let on = self.view == v;
                        let label = match v {
                            RView::Headers => format!("Headers {}", resp.headers.len()),
                            RView::Output if out_lines > 0 => format!("Output {out_lines}"),
                            _ => name.to_owned(),
                        };
                        crate::qa::idiv(name)
                            .h(s(26.))
                            .px(s(10.))
                            .flex()
                            .items_center()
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
                            .on_click(cx.listener(move |this, _, _, cx| this.set_view(v, cx)))
                            .child(label)
                    });
                let note = self.note.clone();
                let dot = || div().text_color(p.c(p.faint)).child("·");
                let header = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .flex_none()
                    .gap_x(s(12.))
                    .gap_y(s(4.))
                    .min_h(s(42.))
                    .py(s(5.))
                    .px(s(12.))
                    .border_b_1()
                    .border_color(p.c(p.border))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(8.))
                            .child(pill(format!("{} {}", resp.status, resp.status_text), col))
                            .child(stat("Time", format!("{} ms", resp.time_ms)))
                            .child(dot())
                            .child(stat("Size", human_size(resp.size)))
                            .when(is_text, |d| {
                                d.child(dot())
                                    .child(stat("Lines", resp.doc.line_count().to_string()))
                            })
                            .children(note.map(|n| {
                                div()
                                    .text_size(s(font::S))
                                    .text_color(p.c(p.accent))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(n)
                            })),
                    )
                    .child(div().flex_1().min_w_0())
                    .child(div().flex().items_center().gap(s(2.)).children(switcher))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(2.))
                            .when(text_view, |d| {
                                d.child(
                                    icon_btn("resp-find", "Find", "Find in response (⌘F)", p)
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.find(window, cx)
                                            }),
                                        ),
                                )
                                .child(
                                    icon_btn("resp-copy", "Copy", "Copy selection or body", p)
                                        .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
                                )
                            })
                            .child(
                                icon_btn(
                                    "resp-example",
                                    "Example",
                                    "Save response as an example",
                                    p,
                                )
                                .on_click(|_, window, cx| {
                                    window
                                        .dispatch_action(Box::new(crate::actions::SaveExample), cx)
                                }),
                            )
                            .child(
                                icon_btn(
                                    "resp-curl",
                                    "cURL",
                                    "Copy the request as a cURL command",
                                    p,
                                )
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(crate::actions::CopyAsCurl), cx)
                                }),
                            )
                            .child(
                                icon_btn("resp-save", "Save", "Save body to a file", p)
                                    .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                            ),
                    );
                let body = self.body(&resp, window, cx);
                let form = self.set_var_form(p, cx);
                shell
                    .child(header)
                    .child(div().flex_1().min_h_0().child(body))
                    .children(form)
            }
        }
    }
}

impl ResponseView {
    /// The failed-request view: friendly title, hint, Retry, raw chain on demand.
    fn render_error(
        &mut self,
        raw: &str,
        p: crate::theme::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let info = error::classify(raw);
        let open = self.error_details;
        let accent = if info.category == error::Category::Cancelled {
            p.c(p.warn)
        } else {
            p.c(p.err)
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(s(8.))
            .p(s(24.))
            .child(
                div()
                    .size(s(36.))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(accent.opacity(0.15))
                    .text_color(accent)
                    .text_size(s(font::L))
                    .font_weight(FontWeight::BOLD)
                    .child("!"),
            )
            .child(
                div()
                    .text_size(s(font::L))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.c(p.text))
                    .child(info.title),
            )
            .child(
                div()
                    .max_w(px(480.))
                    .text_size(s(font::M))
                    .text_color(p.c(p.muted))
                    .child(if info.category == error::Category::Unset {
                        // The message names the variables.
                        gpui::SharedString::from(raw.to_owned())
                    } else {
                        gpui::SharedString::from(info.message)
                    }),
            )
            .child(
                div()
                    .max_w(px(480.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.faint))
                    .child(info.hint),
            )
            .child(
                crate::qa::idiv("resp-retry")
                    .mt(s(6.))
                    .px(s(16.))
                    .h(s(30.))
                    .flex()
                    .items_center()
                    .rounded(s(radius::M))
                    .bg(p.c(p.accent))
                    .text_color(p.c(p.on_accent))
                    .font_weight(FontWeight::SEMIBOLD)
                    .cursor_pointer()
                    .hover(move |h| h.bg(p.c(p.accent_hi)))
                    .focus(move |h| h.border_1().border_color(p.c(p.text)))
                    .tab_index(0)
                    .map(|d| {
                        if info.category == error::Category::SignIn {
                            // No token yet: sign in (the app runs the grant), not resend.
                            d.on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(crate::actions::GetOAuthToken), cx)
                            })
                            .child("Get new token")
                        } else {
                            d.on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(crate::actions::Send), cx)
                            })
                            .child("Retry")
                        }
                    }),
            )
            .child(
                crate::qa::idiv("resp-error-details")
                    .mt(s(6.))
                    .flex()
                    .items_center()
                    .gap(s(5.))
                    .cursor_pointer()
                    .tab_index(0)
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .hover(move |h| h.text_color(p.c(p.text)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.error_details = !this.error_details;
                        cx.notify();
                    }))
                    .child(if open { "▾" } else { "▸" })
                    .child("Details"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(4.))
                    .child(crate::widgets::errors::copy_btn(
                        "resp-error-copy",
                        raw.to_owned(),
                        p,
                    ))
                    .children(
                        crate::widgets::errors::find_latest(
                            cx,
                            crate::widgets::errors::Source::Send,
                            raw,
                        )
                        .map(|id| {
                            crate::widgets::errors::log_link(
                                "resp-error-log",
                                id,
                                "Open in error log",
                                p,
                            )
                        }),
                    ),
            )
            .when(open, |d| {
                d.child(
                    crate::qa::idiv("resp-error-raw")
                        .max_w(px(640.))
                        .max_h(s(160.))
                        .overflow_y_scroll()
                        .p(s(10.))
                        .rounded(s(radius::M))
                        .bg(p.c(p.raised))
                        .border_1()
                        .border_color(p.c(p.border))
                        .font_family(font::MONO)
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(raw.to_owned()),
                )
            })
            .into_any_element()
    }
}

/// Record every script error line (with its traceback) in the error log.
fn log_script_errors(groups: &[output::Group], cx: &mut gpui::App) {
    for g in groups {
        for l in g.lines.iter().filter(|l| l.level == "error") {
            crate::widgets::errors::record(
                cx,
                crate::widgets::errors::Source::Script,
                &l.message,
                &g.title,
            );
        }
    }
}
