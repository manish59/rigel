//! Preview: a read-only view of exactly what Send will transmit for the
//! active tab (any kind: HTTP, GraphQL, WebSocket, SSE, Socket.IO, gRPC,
//! Kafka, messaging, database).
//!
//! It runs the engine's own preparation step (`rigel_engine::prepared`,
//! shared with Send) with the seed the tab's next send will use, so dynamic
//! values match. Secrets are masked until revealed one by one; copying copies
//! what is shown. Pre-request scripts only run when asked ("Run script and
//! preview"): they may have side effects.

pub mod env;

use std::collections::BTreeSet;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    AnyElement, ClipboardItem, Context, Entity, FontWeight, IntoElement, WeakEntity, Window, div,
};
use rigel_engine::netlog::mask::{DOTS, Masker};
use rigel_engine::prepared::RequestPreview;

use crate::app::AppView;
use crate::exec::{self, runtime};
use crate::panels::host::Tool;
use crate::panels::netlog::body::BodyPane;
use crate::theme::{font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, icon, icon_btn, pill};

/// Where a preview is.
enum State {
    Loading,
    Ready(Arc<RequestPreview>),
}

/// The Preview window.
pub struct PreviewView {
    app: WeakEntity<AppView>,
    title: String,
    state: State,
    /// Header rows whose secret value is revealed.
    revealed: BTreeSet<usize>,
    reveal_url: bool,
    reveal_body: bool,
    body: Option<Entity<BodyPane>>,
    note: Option<String>,
}

impl PreviewView {
    /// A preview of `title` that is being prepared.
    pub fn new(app: WeakEntity<AppView>, title: String) -> Self {
        Self {
            app,
            title,
            state: State::Loading,
            revealed: BTreeSet::new(),
            reveal_url: false,
            reveal_body: false,
            body: None,
            note: None,
        }
    }

    /// Show a finished preview.
    pub fn set_result(&mut self, p: RequestPreview, cx: &mut Context<Self>) {
        self.state = State::Ready(Arc::new(p));
        self.revealed.clear();
        self.reveal_url = false;
        self.reveal_body = false;
        self.rebuild_body(cx);
        cx.notify();
    }

    /// Back to the spinner (a new run).
    pub fn set_loading(&mut self, cx: &mut Context<Self>) {
        self.state = State::Loading;
        self.body = None;
        cx.notify();
    }

    /// The preview shown, if ready.
    pub fn preview(&self) -> Option<Arc<RequestPreview>> {
        match &self.state {
            State::Ready(p) => Some(p.clone()),
            State::Loading => None,
        }
    }

    fn masker(p: &RequestPreview) -> Masker {
        Masker::new(&p.secrets, DOTS)
    }

    fn rebuild_body(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.preview() else { return };
        let m = Self::masker(&p);
        let bytes = if self.reveal_body {
            p.body.clone()
        } else {
            match std::str::from_utf8(&p.body) {
                Ok(t) => bytes::Bytes::from(m.text(t).into_bytes()),
                Err(_) => p.body.clone(),
            }
        };
        let ct = p.content_type.clone();
        let size = p.body.len() as u64;
        let note = p.body_note.clone();
        self.body = Some(cx.new(|cx| BodyPane::new(bytes, ct.as_deref(), size, note, cx)));
    }

    fn body_has_secret(p: &RequestPreview) -> bool {
        std::str::from_utf8(&p.body).is_ok_and(|t| Self::masker(p).has_secret(t))
    }

    fn copy(&mut self, text: String, what: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.note = Some(format!("Copied {what}"));
        cx.notify();
    }

    fn run_script(&mut self, cx: &mut Context<Self>) {
        let app = self.app.clone();
        cx.defer(move |cx| {
            app.update(cx, |a, cx| a.run_preview(true, cx)).ok();
        });
    }

    fn render_ready(&mut self, pv: Arc<RequestPreview>, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let m = Self::masker(&pv);
        let url_secret = m.url(&pv.url) != pv.url;
        let shown_url = if url_secret && !self.reveal_url {
            m.url(&pv.url)
        } else {
            pv.url.clone()
        };

        // ---- summary: method, URL, copy
        let summary = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .px(s(14.))
            .py(s(10.))
            .border_b_1()
            .border_color(p.c(p.border))
            .child(pill(pv.method.clone(), p.c(p.method(&pv.method))))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_family(font::MONO)
                    .text_size(s(font::M))
                    .text_color(p.c(p.text))
                    .overflow_hidden()
                    .child(shown_url.clone()),
            )
            .when(url_secret, |d| {
                d.child(
                    icon_btn(
                        "pv-url-reveal",
                        if self.reveal_url { "@eye-off" } else { "@eye" },
                        if self.reveal_url {
                            "Hide secrets in the URL"
                        } else {
                            "Reveal secrets in the URL"
                        },
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.reveal_url = !this.reveal_url;
                        cx.notify();
                    })),
                )
            })
            .child(
                icon_btn("pv-url-copy", "@copy", "Copy URL (as shown)", p).on_click(
                    cx.listener(move |this, _, _, cx| this.copy(shown_url.clone(), "URL", cx)),
                ),
            );

        // ---- notices, errors, unresolved variables
        let mut notes: Vec<AnyElement> = Vec::new();
        let banner = |id: &'static str, tone: gpui::Hsla, icon_name: &str, text: String| {
            div()
                .id(id)
                .flex()
                .items_start()
                .gap(s(8.))
                .px(s(10.))
                .py(s(6.))
                .rounded(s(radius::M))
                .bg(tone.opacity(0.10))
                .border_1()
                .border_color(tone.opacity(0.35))
                .text_size(s(font::S))
                .text_color(p.c(p.text))
                .child(icon(icon_name, 14.0, tone))
                .child(div().flex_1().child(text))
        };
        if let Some(e) = &pv.error {
            notes.push(banner("pv-err", p.c(p.err), "circle-alert", e.clone()).into_any_element());
        }
        for (i, t) in pv.template_errors.iter().enumerate() {
            let pos = match (t.line, t.column) {
                (Some(l), Some(c)) => format!(" (line {l}, column {c})"),
                (Some(l), None) => format!(" (line {l})"),
                _ => String::new(),
            };
            notes.push(
                banner(
                    "pv-terr",
                    p.c(p.err),
                    "braces",
                    format!("Template error in {}{pos}: {}", t.field, t.message),
                )
                .id(("pv-terr", i))
                .into_any_element(),
            );
        }
        if !pv.unresolved.is_empty() {
            let names = pv
                .unresolved
                .iter()
                .map(|u| format!("{{{{{}}}}} in {}", u.name, u.field))
                .collect::<Vec<_>>()
                .join(", ");
            notes.push(
                banner(
                    "pv-unres",
                    p.c(p.warn),
                    "asterisk",
                    format!("Unresolved variables: {names}"),
                )
                .into_any_element(),
            );
        }
        for (i, n) in pv.notices.iter().enumerate() {
            let is_script = n == rigel_engine::prepared::SCRIPT_NOTICE;
            let row = banner("pv-note", p.c(p.accent), "info", n.clone()).id(("pv-note", i));
            notes.push(if is_script {
                row.child(
                    button(
                        "pv-run-script",
                        "Run script and preview",
                        Some("play"),
                        BtnKind::Secondary,
                        BtnSize::Sm,
                        false,
                        p,
                    )
                    .tooltip(crate::ui::tip(
                        "Runs the pre-request scripts in the sandbox. They may send requests or set variables.",
                    ))
                    .on_click(cx.listener(|this, _, _, cx| this.run_script(cx))),
                )
                .into_any_element()
            } else {
                row.into_any_element()
            });
        }
        if pv.pre_request_ran {
            notes.push(
                banner(
                    "pv-ran",
                    p.c(p.ok),
                    "circle-check",
                    format!(
                        "Pre-request scripts ran for this preview{}.",
                        if pv.skipped {
                            " and skipped the request"
                        } else {
                            ""
                        }
                    ),
                )
                .into_any_element(),
            );
        }

        // ---- headers
        let rows = pv.headers.iter().enumerate().map(|(i, h)| {
            let open = self.revealed.contains(&i);
            let value = if h.secret && !open {
                m.header(&h.key, &h.value)
            } else {
                h.value.clone()
            };
            let copy_value = value.clone();
            let line = format!("{}: {}", h.key, value);
            div()
                .id(("pv-h", i))
                .flex()
                .items_center()
                .gap(s(8.))
                .px(s(10.))
                .min_h(s(28.))
                .border_b_1()
                .border_color(p.c(p.hairline))
                .text_size(s(font::S))
                .child(
                    div()
                        .w(s(170.))
                        .flex_none()
                        .font_family(font::MONO)
                        .text_color(p.c(p.text))
                        .overflow_hidden()
                        .child(h.key.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(font::MONO)
                        .text_color(p.c(if h.secret && !open { p.muted } else { p.text }))
                        .overflow_hidden()
                        .child(value),
                )
                .child(
                    div()
                        .flex_none()
                        .px(s(6.))
                        .rounded(s(8.))
                        .bg(p.c(p.raised))
                        .text_size(s(font::XS))
                        .text_color(p.c(p.faint))
                        .child(h.origin.label()),
                )
                .when(h.secret, |d| {
                    d.child(
                        icon_btn(
                            ("pv-reveal", i),
                            if open { "@eye-off" } else { "@eye" },
                            if open { "Hide value" } else { "Reveal value" },
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.revealed.remove(&i) {
                                this.revealed.insert(i);
                            }
                            cx.notify();
                        })),
                    )
                })
                .child(
                    icon_btn(("pv-hcopy", i), "@copy", "Copy value (as shown)", p).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.copy(copy_value.clone(), "header value", cx)
                        }),
                    ),
                )
                .tooltip(crate::ui::tip(line))
        });
        let all_headers = pv
            .headers
            .iter()
            .enumerate()
            .map(|(i, h)| {
                let v = if h.secret && !self.revealed.contains(&i) {
                    m.header(&h.key, &h.value)
                } else {
                    h.value.clone()
                };
                format!("{}: {v}", h.key)
            })
            .collect::<Vec<_>>()
            .join("\n");
        let headers = div()
            .flex()
            .flex_col()
            .w(gpui::relative(0.46))
            .min_h_0()
            .border_r_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_none()
                    .gap(s(8.))
                    .h(s(34.))
                    .px(s(10.))
                    .border_b_1()
                    .border_color(p.c(p.hairline))
                    .child(
                        div()
                            .flex_1()
                            .text_size(s(font::S))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("Headers {}", pv.headers.len())),
                    )
                    .child(
                        icon_btn("pv-hcopy-all", "@copy", "Copy all headers (as shown)", p)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.copy(all_headers.clone(), "headers", cx)
                            })),
                    ),
            )
            .child(
                div()
                    .id("pv-headers")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows),
            );

        // ---- body
        let body_secret = Self::body_has_secret(&pv);
        let body_head = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(8.))
            .h(s(34.))
            .px(s(10.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .child(
                div()
                    .flex_1()
                    .text_size(s(font::S))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Body"),
            )
            .when(body_secret, |d| {
                d.child(
                    button(
                        "pv-body-reveal",
                        if self.reveal_body {
                            "Hide secrets"
                        } else {
                            "Reveal secrets"
                        },
                        Some(if self.reveal_body { "eye-off" } else { "eye" }),
                        BtnKind::Ghost,
                        BtnSize::Sm,
                        false,
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.reveal_body = !this.reveal_body;
                        this.rebuild_body(cx);
                        cx.notify();
                    })),
                )
            });
        let body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(body_head)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .children(self.body.clone().map(|b| b.into_any_element())),
            );

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(summary)
            .when(!notes.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .gap(s(6.))
                        .px(s(14.))
                        .py(s(8.))
                        .border_b_1()
                        .border_color(p.c(p.border))
                        .children(notes),
                )
            })
            .child(div().flex().flex_1().min_h_0().child(headers).child(body))
            .into_any_element()
    }
}

impl Render for PreviewView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let content = match &self.state {
            State::Loading => div()
                .flex()
                .flex_col()
                .size_full()
                .items_center()
                .justify_center()
                .gap(s(10.))
                .child(icon("loader-circle", 22.0, p.c(p.accent)))
                .child(
                    div()
                        .text_size(s(font::M))
                        .text_color(p.c(p.muted))
                        .child("Preparing preview…"),
                )
                .into_any_element(),
            State::Ready(pv) => {
                let pv = pv.clone();
                self.render_ready(pv, cx)
            }
        };
        let note = self.note.clone();
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_none()
                    .gap(s(8.))
                    .h(s(30.))
                    .px(s(14.))
                    .bg(p.c(p.raised))
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(icon("eye", 13.0, p.c(p.muted)))
                    .child(div().flex_1().child(format!(
                        "{} — read-only. This is exactly what Send will transmit; nothing has been sent.",
                        self.title
                    )))
                    .children(note.map(|n| div().text_color(p.c(p.accent)).child(n))),
            )
            .child(div().flex_1().min_h_0().child(content))
    }
}

impl AppView {
    /// Open the Preview window for the active tab ("Preview request", ⌘⇧↵).
    pub fn open_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active) else {
            self.toast("Open a request first", cx);
            return;
        };
        let title = tab.title.clone();
        let ix = self.active;
        self.ensure_live(ix, window, cx);
        self.close_tool(cx);
        let weak = cx.entity().downgrade();
        self.tools.preview = Some(cx.new(|_| PreviewView::new(weak, title)));
        self.tools.open = Some(Tool::Preview);
        self.run_preview(false, cx);
        cx.notify();
    }

    /// (Re)compute the preview of the active tab, off the UI thread.
    pub fn run_preview(&mut self, run_scripts: bool, cx: &mut Context<Self>) {
        let Some(view) = self.tools.preview.clone() else {
            return;
        };
        let ix = self.active;
        let request = if self.active_proto().is_some() {
            self.proto_request(ix, cx)
        } else {
            self.active_live().map(|l| l.draft.read(cx).request.clone())
        };
        let Some(request) = request else {
            return;
        };
        let env = match self.send_env(ix, true, cx) {
            Ok(e) => e,
            Err(e) => {
                self.toast(format!("Cannot preview: {e}"), cx);
                return;
            }
        };
        view.update(cx, |v, cx| v.set_loading(cx));
        let make = env.make;
        let job = runtime().spawn_blocking(move || {
            let env = make();
            tokio::runtime::Handle::current().block_on(exec::preview(env, request, run_scripts))
        });
        cx.spawn(async move |_, cx| {
            if let Ok(p) = job.await {
                view.update(cx, |v, cx| v.set_result(p, cx)).ok();
            }
        })
        .detach();
    }

    /// The Preview window body.
    pub(crate) fn preview_body(&self) -> Option<AnyElement> {
        self.tools.preview.clone().map(|v| v.into_any_element())
    }
}

/// The "Preview" button shown next to Send (and the primary action of
/// protocol tabs).
pub fn preview_button(cx: &mut Context<AppView>) -> impl IntoElement {
    let p = pal(cx);
    button(
        "preview",
        "Preview",
        Some("eye"),
        BtnKind::Secondary,
        BtnSize::Lg,
        false,
        p,
    )
    .h(s(38.))
    .rounded(s(radius::L))
    .tooltip(crate::ui::tip(crate::ui::plat(
        "Preview exactly what Send will transmit (⌘⇧↵)",
    )))
    .on_click(cx.listener(|this, _, window, cx| this.open_preview(window, cx)))
}

/// Screenshot runs only (`RIGEL_OPEN_TOOL=preview|preview-error|attempts|netlog-detail`
/// with `--demo`): put the active request in a state worth showing. `true`
/// when the state is fully set up here.
pub(crate) fn demo_setup(
    app: &mut AppView,
    name: &str,
    window: &mut Window,
    cx: &mut Context<AppView>,
) -> bool {
    use rigel_model::{Body, KeyValue};
    if !matches!(
        name,
        "preview" | "preview-error" | "attempts" | "netlog-detail" | "netlog-list"
    ) {
        return false;
    }
    if let Some(w) = app.ws.as_mut()
        && w.active_env.is_none()
        && !w.envs.is_empty()
    {
        w.active_env = Some(0);
    }
    let Some(live) = app.active_live() else {
        return false;
    };
    let draft = live.draft.clone();
    let body = if name == "preview-error" {
        "{\n  \"id\": \"{{$guid}}\",\n  \"seats\": {{ random.int(1, }},\n  \"plan\": \"{{plan_tier}}\"\n}"
    } else {
        "{\n  \"id\": \"{{$guid}}\",\n  \"name\": \"Grace Hopper\",\n  \"region\": \"{{region}}\",\n  \"createdAt\": \"{{$isoTimestamp}}\"\n}"
    };
    draft.update(cx, |d, _| {
        d.request.method = "POST".into();
        d.request.body = Body::Json { text: body.into() };
        d.request
            .headers
            .push(KeyValue::new("Authorization", "Bearer {{api_token}}"));
        d.request
            .headers
            .push(KeyValue::new("X-Region", "{{region}}"));
    });
    match name {
        "preview" | "preview-error" => app.open_preview(window, cx),
        _ => {
            app.send(window, cx);
            let attempts = name == "attempts";
            let list = name == "netlog-list";
            cx.spawn_in(window, async move |this, cx| {
                for i in 0..if attempts || list { 3 } else { 0 } {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(900))
                        .await;
                    this.update_in(cx, |this, window, cx| {
                        if i == 1
                            && let Some(l) = this.active_live()
                        {
                            l.draft.clone().update(cx, |d, _| {
                                d.request.headers.push(KeyValue::new("X-Debug", "1"))
                            });
                        }
                        this.send(window, cx);
                    })
                    .ok();
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(1500))
                    .await;
                this.update_in(cx, |this, window, cx| {
                    if attempts {
                        this.tools.attempts_open = true;
                        cx.notify();
                    } else if list {
                        this.open_netlog(None, None, None, window, cx);
                    } else {
                        let key = this.request_key(this.active);
                        let label = this.tabs.get(this.active).map(|t| t.title.clone());
                        this.open_netlog(key, label, None, window, cx);
                    }
                })
                .ok();
            })
            .detach();
        }
    }
    true
}
