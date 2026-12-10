//! gRPC screen: connect over plaintext or TLS, load the schema from server
//! reflection or `.proto` files, pick a method, edit a request pre-filled from
//! the schema and run unary or streaming calls with a live message log.

mod bound;
pub mod demo;
pub mod model;
pub mod session;
mod tab;

use std::path::PathBuf;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{Context, Entity, FontWeight, IntoElement, Window, div};
use gpui_component::input::InputState;
use rigel_app_core::editor::Language;
use rigel_script::VariableScopes;
use tokio::sync::mpsc::unbounded_channel;
use tokio::task::AbortHandle;

use self::model::{Form, Item, SchemaSource, Security};
use self::session::Loaded;
use super::form::{self, boxed, button, field, heading, payload_box, seg};
use super::logpane::LogPane;

/// A labelled one-line field: the caption left of the box (no extra height).
fn lab_row(caption: &str, control: impl IntoElement, p: crate::theme::Palette) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap(s(8.))
        .child(
            div()
                .w(s(130.))
                .flex_none()
                .text_size(s(font::S))
                .text_color(p.c(p.muted))
                .child(caption.to_owned()),
        )
        .child(div().flex_1().min_w_0().child(control))
}
use super::model::{ConnState, Dir, Ev, Line};
use super::pump::pump;
use crate::theme::{font, pal, radius, s};
use crate::ui::pill;
use crate::widgets::editor::CodeEditor;

/// The gRPC view entity.
pub struct GrpcView {
    security: Security,
    source: SchemaSource,
    addr: Entity<InputState>,
    ca: Entity<InputState>,
    cert: Entity<InputState>,
    key: Entity<InputState>,
    domain: Entity<InputState>,
    protos: Entity<InputState>,
    includes: Entity<InputState>,
    metadata: Entity<InputState>,
    timeout: Entity<InputState>,
    request: Entity<CodeEditor>,
    /// Height of the request editor (0: default) and the window height.
    payload_h: f32,
    vh: f32,
    /// `service/method` of a loaded saved item, selected once the schema loads.
    want: Option<String>,
    log: Entity<LogPane>,
    loaded: Option<Loaded>,
    items: Vec<Item>,
    selected: Option<usize>,
    loading: bool,
    /// Call the selected method as soon as the schema has loaded (Invoke).
    auto_call: bool,
    calling: bool,
    abort: Option<AbortHandle>,
    status: Option<String>,
    scopes: VariableScopes,
    root: Option<PathBuf>,
    /// Workspace trust (true outside a workspace).
    trusted: bool,
    /// "TLS (skip verify)" came from a saved file and the user has not chosen it since.
    insecure_from_file: bool,
    /// The item's Authorization (the HTTP auth panel); sent as metadata.
    auth: rigel_model::Auth,
}

impl GrpcView {
    /// Create an idle gRPC view.
    pub fn new(tz_offset_min: i32, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let log = cx.new(|cx| {
            LogPane::new(
                "grpc-log",
                tz_offset_min,
                (
                    "No calls yet",
                    "Load a schema, pick a method and press Call. Requests, responses, headers, trailers and the status show up here.",
                ),
                window,
                cx,
            )
        });
        GrpcView {
            security: Security::Plaintext,
            source: SchemaSource::Reflection,
            addr: form::input(window, cx, "localhost:50051", ""),
            ca: form::input(window, cx, "CA certificate (PEM), optional", ""),
            cert: form::input(window, cx, "Client certificate (PEM), mTLS", ""),
            key: form::input(window, cx, "Client key (PEM), mTLS", ""),
            domain: form::input(window, cx, "TLS server name override", ""),
            protos: form::area(window, cx, "path/to/service.proto  (one per line)", "", 2),
            includes: form::input(window, cx, "Import paths, one per line", ""),
            metadata: form::area(window, cx, "authorization: Bearer …  (one per line)", "", 2),
            timeout: form::input(window, cx, "none", ""),
            request: cx.new(|cx| CodeEditor::new("{}", Language::Json, cx)),
            payload_h: 0.0,
            vh: 800.0,
            want: None,
            log,
            loaded: None,
            items: Vec::new(),
            selected: None,
            loading: false,
            auto_call: false,
            calling: false,
            abort: None,
            status: None,
            scopes: VariableScopes::default(),
            root: None,
            auth: rigel_model::Auth::default(),
            trusted: true,
            insecure_from_file: false,
        }
    }

    /// Environment variables and the collection root.
    pub fn set_context(&mut self, scopes: VariableScopes, root: Option<PathBuf>, trusted: bool) {
        self.trusted = trusted;
        self.scopes = scopes;
        self.root = root;
    }

    /// The log pane.
    pub fn log_pane(&self) -> &Entity<LogPane> {
        &self.log
    }

    /// Methods of the loaded schema.
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// True while a call runs.
    pub fn calling(&self) -> bool {
        self.calling
    }

    /// The line under the form (errors, progress).
    pub fn status(&self) -> Option<&str> {
        self.status.as_deref()
    }

    /// Set the address box.
    pub fn set_addr(&mut self, a: &str, window: &mut Window, cx: &mut Context<Self>) {
        form::set_text(&self.addr, a, window, cx);
    }

    /// Switch to `.proto` files and set their paths.
    pub fn use_protos(&mut self, files: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.source = SchemaSource::Proto;
        form::set_text(&self.protos, files, window, cx);
        cx.notify();
    }

    fn snapshot(&self, cx: &Context<Self>) -> Form {
        let sub = |s: &str| {
            // Variables like {{base_url}} resolve in the address and file paths.
            rigel_engine::interpolate(s, &self.scopes)
        };
        Form {
            addr: sub(&form::text(&self.addr, cx)),
            security: self.security,
            ca: sub(&form::text(&self.ca, cx)),
            cert: sub(&form::text(&self.cert, cx)),
            key: sub(&form::text(&self.key, cx)),
            domain: form::text(&self.domain, cx),
            source: self.source,
            protos: sub(&form::text(&self.protos, cx)),
            includes: sub(&form::text(&self.includes, cx)),
            metadata: {
                let mut m = sub(&form::text(&self.metadata, cx));
                if let Some(line) = crate::panels::protocols::bind::auth_metadata_line(&self.auth) {
                    let name = line.split(':').next().unwrap_or("").to_owned();
                    let has = m.lines().any(|l| {
                        l.trim_start()
                            .to_lowercase()
                            .starts_with(&format!("{name}:"))
                    });
                    if !has {
                        if !m.is_empty() && !m.ends_with('\n') {
                            m.push('\n');
                        }
                        m.push_str(&sub(&line));
                    }
                }
                m
            },
            timeout: form::text(&self.timeout, cx),
        }
    }

    /// Connect and load the schema.
    pub fn load_schema(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        if self.security == Security::TlsInsecure && self.insecure_from_file && !self.trusted {
            self.status = Some(crate::panels::protocols::realtime::SKIP_VERIFY_UNTRUSTED.into());
            cx.notify();
            return;
        }
        let plan = match self.snapshot(cx).plan().and_then(|mut p| {
            p.anchor(self.root.as_deref(), self.trusted)?;
            Ok(p)
        }) {
            Ok(p) => p,
            Err(e) => {
                self.status = Some(e);
                cx.notify();
                return;
            }
        };
        self.loading = true;
        self.status = Some("Loading schema…".into());
        let job = session::spawn_load(plan);
        cx.spawn(async move |this, cx| {
            let res = match job.await {
                Ok(r) => r,
                Err(e) => Err(e.to_string()),
            };
            this.update(cx, |t, cx| {
                t.loading = false;
                match res {
                    Ok(l) => {
                        t.items = model::items(&l.schema);
                        t.status = Some(format!("{} methods", t.items.len()));
                        t.selected = t.want.as_ref().and_then(|w| {
                            t.items.iter().position(|i| i.spec == *w || i.name == *w)
                        });
                        if t.selected.is_some() {
                            t.want = None;
                        }
                        t.loaded = Some(l);
                        if std::mem::take(&mut t.auto_call) && t.selected.is_some() {
                            t.call(cx);
                        }
                    }
                    Err(e) => {
                        t.auto_call = false;
                        t.status = Some(e.clone());
                        t.log.update(cx, |p, cx| p.push(Line::error(e), cx));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Pick a method and pre-fill the request from the schema.
    pub fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        let (Some(item), Some(l)) = (self.items.get(ix), &self.loaded) else {
            return;
        };
        let stub = model::request_stub(&l.schema, item);
        self.selected = Some(ix);
        self.request.update(cx, |e, cx| e.set_text(&stub, cx));
        cx.notify();
    }

    /// Use `auth` (from the item's Authorization tab) for the next calls.
    pub fn set_auth(&mut self, auth: &rigel_model::Auth) {
        self.auth = auth.clone();
    }

    /// Replace the request text.
    pub fn set_request(&mut self, text: &str, cx: &mut Context<Self>) {
        self.request.update(cx, |e, cx| e.set_text(text, cx));
    }

    /// Run the selected method.
    pub fn call(&mut self, cx: &mut Context<Self>) {
        if self.calling {
            return;
        }
        let (Some(ix), Some(loaded)) = (self.selected, self.loaded.clone()) else {
            self.status = Some("Load a schema and pick a method first".into());
            cx.notify();
            return;
        };
        let item = self.items[ix].clone();
        let form = self.snapshot(cx);
        let prep = (|| {
            let reqs = model::parse_requests(&item, &self.request.read(cx).text())?;
            Ok::<_, String>((reqs, form.metadata()?, form.timeout()?))
        })();
        let (reqs, md, timeout) = match prep {
            Ok(p) => p,
            Err(e) => {
                self.status = Some(e);
                cx.notify();
                return;
            }
        };
        self.status = None;
        let secrets = form.secrets();
        self.log.update(cx, |l, _| l.set_secrets(secrets));
        let (tx, rx) = unbounded_channel();
        self.abort = Some(session::start_call(loaded, item, reqs, md, timeout, tx));
        self.calling = true;
        pump(cx, rx, |this: &mut Self, evs, cx| this.apply(evs, cx));
        cx.notify();
    }

    /// Cancel the running call.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(a) = self.abort.take() {
            a.abort();
        }
        if self.calling {
            self.calling = false;
            self.log
                .update(cx, |l, cx| l.push(Line::info("call cancelled"), cx));
        }
        cx.notify();
    }

    fn apply(&mut self, evs: Vec<Ev>, cx: &mut Context<Self>) -> bool {
        let mut lines = Vec::new();
        for ev in evs {
            match ev {
                Ev::Line(l) => lines.push(l),
                Ev::State(ConnState::Connected) => {}
                Ev::State(ConnState::Failed(why)) => {
                    self.calling = false;
                    self.abort = None;
                    lines.push(Line::error(why));
                }
                Ev::State(_) => {
                    self.calling = false;
                    self.abort = None;
                }
            }
        }
        if !lines.is_empty() {
            self.log.update(cx, |l, cx| l.push_all(lines, cx));
        }
        cx.notify();
        true
    }

    /// Screenshot demo (`RIGEL_PROTOCOL_DEMO=1`): start a local server, load its
    /// schema and stream a call.
    pub fn demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(Ok((addr, proto))) =
            std::panic::catch_unwind(|| crate::exec::runtime().block_on(demo::start()))
        else {
            return;
        };
        self.set_addr(&addr.to_string(), window, cx);
        self.use_protos(&proto.display().to_string(), window, cx);
        self.load_schema(cx);
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1200))
                .await;
            this.update(cx, |t, cx| {
                if let Some(ix) = t.items.iter().position(|i| i.name == "ServerStream") {
                    t.select(ix, cx);
                    t.set_request("{\n  \"name\": \"tick\",\n  \"n\": 6\n}", cx);
                    t.call(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn schema_panel(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let sec_ix = match self.security {
            Security::Plaintext => 0,
            Security::Tls => 1,
            Security::TlsInsecure => 2,
        };
        let src_ix = usize::from(self.source == SchemaSource::Proto);
        let mut col = div()
            .flex()
            .flex_col()
            .gap(s(8.))
            .child(heading("Server", p))
            .child(seg(
                "grpc-sec",
                &["Plaintext", "TLS", "TLS (skip verify)"],
                sec_ix,
                p,
                cx,
                |this: &mut Self, ix, cx| {
                    this.security = [Security::Plaintext, Security::Tls, Security::TlsInsecure][ix];
                    this.insecure_from_file = false;
                    cx.notify();
                },
            ));
        if self.security != Security::Plaintext {
            col = col
                .child(
                    div()
                        .flex()
                        .gap(s(8.))
                        .child(div().flex_1().min_w_0().child(field(
                            "CA certificate",
                            boxed(&self.ca, p),
                            p,
                        )))
                        .child(div().flex_1().min_w_0().child(field(
                            "Client certificate",
                            boxed(&self.cert, p),
                            p,
                        )))
                        .child(div().flex_1().min_w_0().child(field(
                            "Client key",
                            boxed(&self.key, p),
                            p,
                        ))),
                )
                .child(lab_row("Server name override", boxed(&self.domain, p), p));
        }
        if self.security == Security::TlsInsecure {
            col = col.child(
                div()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.warn))
                    .child("Certificate verification is off: the connection can be intercepted."),
            );
        }
        col = col.child(field(
            "Schema",
            seg(
                "grpc-src",
                &["Reflection", ".proto files"],
                src_ix,
                p,
                cx,
                |this: &mut Self, ix, cx| {
                    this.source = if ix == 1 {
                        SchemaSource::Proto
                    } else {
                        SchemaSource::Reflection
                    };
                    cx.notify();
                },
            ),
            p,
        ));
        if self.source == SchemaSource::Proto {
            col = col
                .child(
                    div()
                        .debug_selector(|| "grpc-protos".into())
                        .child(boxed(&self.protos, p)),
                )
                .child(lab_row("Include paths", boxed(&self.includes, p), p));
        }
        col.child(
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .child(
                    button(
                        "grpc-load",
                        if self.loading {
                            "Loading…"
                        } else {
                            "Load schema"
                        },
                        self.loaded.is_none(),
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.load_schema(cx))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(self.status.clone().unwrap_or_default()),
                ),
        )
    }

    fn methods_panel(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let mut list = div()
            .id("grpc-methods")
            .flex()
            .flex_col()
            .max_h(s(170.))
            .overflow_y_scroll()
            .rounded(s(radius::S))
            .border_1()
            .border_color(p.c(p.border));
        if self.items.is_empty() {
            list = list.child(
                div()
                    .p(s(8.))
                    .text_size(s(font::S))
                    .text_color(p.c(p.faint))
                    .child("Load a schema to see services and methods."),
            );
        }
        let mut last_service = String::new();
        for (ix, it) in self.items.iter().enumerate() {
            if it.service != last_service {
                last_service = it.service.clone();
                list = list.child(
                    div()
                        .px(s(8.))
                        .pt(s(6.))
                        .text_size(s(font::XS))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.c(p.faint))
                        .child(it.service.clone()),
                );
            }
            let on = self.selected == Some(ix);
            list = list.child(
                crate::ui::id_div(("grpc-method", ix))
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .px(s(8.))
                    .h(s(24.))
                    .cursor_pointer()
                    .when(on, |d| d.bg(p.c(p.selection)))
                    .hover(move |st| st.bg(p.c(p.raised)))
                    .on_click(cx.listener(move |this, _, _, cx| this.select(ix, cx)))
                    .child(
                        div()
                            .flex_1()
                            .text_size(s(font::M))
                            .text_color(p.c(p.text))
                            .child(it.name.clone()),
                    )
                    .child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.violet))
                            .child(it.shape()),
                    ),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(s(6.))
            .child(heading("Method", p))
            .child(list)
    }

    fn call_panel(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let sel = self.selected.and_then(|i| self.items.get(i));
        let types = sel
            .map(|i| format!("{}  →  {}", i.input, i.output))
            .unwrap_or_default();
        div()
            .flex()
            .flex_col()
            .gap(s(6.))
            .child(heading("Request", p))
            .child(
                div()
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(types),
            )
            .child(payload_box(
                "grpc-request",
                &self.request,
                self.payload_h,
                self.vh,
                p,
                cx,
                |v: &mut Self, h| v.payload_h = h,
            ))
            .child(field("Metadata", boxed(&self.metadata, p), p))
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap(s(8.))
                    .child(
                        div()
                            .w(s(80.))
                            .child(field("Timeout s", boxed(&self.timeout, p), p)),
                    )
                    .child(if self.calling {
                        button("grpc-cancel", "Cancel", false, p)
                            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
                    } else {
                        button("grpc-call", "Call", true, p)
                            .on_click(cx.listener(|this, _, _, cx| this.call(cx)))
                    })
                    .child(
                        button("grpc-fill", "Fill example", false, p).on_click(cx.listener(
                            |this, _, _, cx| {
                                if let Some(ix) = this.selected {
                                    this.select(ix, cx);
                                }
                            },
                        )),
                    ),
            )
    }
}

impl Render for GrpcView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.vh = window.viewport_size().height.into();
        let p = pal(cx);
        let top = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .px(s(12.))
            .h(s(44.))
            .flex_none()
            .border_b_1()
            .border_color(p.c(p.border))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(|| "grpc-addr".into())
                    .child(boxed(&self.addr, p)),
            )
            .child(if self.calling {
                pill("Calling", p.c(p.warn))
            } else if self.loaded.is_some() {
                pill("Schema loaded", p.c(p.ok))
            } else {
                pill("No schema", p.c(p.faint))
            });
        let left = div()
            .id("grpc-left")
            .flex()
            .flex_col()
            .gap(s(14.))
            .w(s(400.))
            .flex_none()
            .p(s(12.))
            .overflow_y_scroll()
            .border_r_1()
            .border_color(p.c(p.border))
            .child(self.schema_panel(cx))
            .child(self.methods_panel(cx))
            .child(self.call_panel(cx));
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(p.c(p.bg))
            .child(top)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(left)
                    .child(div().flex_1().min_w_0().child(self.log.clone())),
            )
    }
}

/// Direction used for the status pill colours in tests.
#[allow(dead_code)]
const _D: Dir = Dir::Info;
