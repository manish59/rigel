//! Protocol items as normal editor tabs: the pieces every kind provides to the
//! request bar, the sub-tab strip and the response pane, and the enum that
//! dispatches to the five hosted views (Realtime, gRPC, Kafka, Messaging, Database).

use gpui::{AnyElement, App, AppContext as _, Context, Entity, Window};
use gpui_component::input::InputState;
use rigel_model::{Request, RequestKind};

use super::grpc::GrpcView;
use super::kafka::KafkaView;
use super::mail::MailView;
use super::messaging::MessagingView;
use super::realtime::RealtimeView;
use crate::panels::database::DatabaseView;
use crate::panels::database::conn::DbContext;
use crate::widgets::editor::CodeEditor;

/// A scrolling sub-tab page with the standard padding and gap.
pub fn page(id: &'static str, children: impl IntoIterator<Item = AnyElement>) -> AnyElement {
    use gpui::div;
    use gpui::prelude::*;
    div()
        .id(id)
        .flex()
        .flex_col()
        .size_full()
        .min_h_0()
        .overflow_y_scroll()
        .p(crate::theme::s(16.))
        .gap(crate::theme::s(14.))
        .children(children)
        .into_any_element()
}

/// Status tone of a connection state.
pub fn tone_of(state: &super::model::ConnState) -> Tone {
    use super::model::ConnState;
    match state {
        ConnState::Connected => Tone::Ok,
        ConnState::Connecting => Tone::Warn,
        ConnState::Failed(_) => Tone::Err,
        ConnState::Idle | ConnState::Closed(_) => Tone::Faint,
    }
}

/// One entry of the sub-tab strip.
pub struct SubTab {
    /// Stable id (`message`, `headers`, `scripts`, ...).
    pub id: &'static str,
    /// Label.
    pub title: &'static str,
    /// Optional count next to the label.
    pub badge: Option<String>,
}

impl SubTab {
    /// A sub-tab without a badge.
    pub fn new(id: &'static str, title: &'static str) -> Self {
        Self {
            id,
            title,
            badge: None,
        }
    }
}

/// Sub-tabs every kind shares: they edit the request's own fields (scripts,
/// settings, docs, validation) through the same panels as HTTP.
pub const COMMON: [(&str, &str); 4] = [
    ("scripts", "Scripts"),
    ("settings", "Settings"),
    ("docs", "Docs"),
    ("validation", "Validation"),
];

/// Colour of a status pill.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tone {
    /// Healthy (connected, finished).
    Ok,
    /// In progress.
    Warn,
    /// Failed.
    Err,
    /// Neutral or idle.
    Faint,
}

/// The status strip of the response pane.
pub struct Status {
    /// Text of the pill.
    pub text: String,
    /// Its tone.
    pub tone: Tone,
    /// Small `label value` stats after the pill (count, time, size).
    pub stats: Vec<(&'static str, String)>,
}

/// What the request bar shows for the active protocol tab.
pub struct Bar {
    /// Kind badge in the method slot (`WS`, `gRPC`, `REDIS`, ...).
    pub badge: String,
    /// The target field (URL, address, topic, queue); `None` for a selector.
    pub target: Option<Entity<InputState>>,
    /// Placeholder shown by the target field.
    pub placeholder: &'static str,
    /// Current target text (variables are highlighted and checked).
    pub target_text: String,
    /// Choices of the kind menu behind the badge (empty: the badge is static).
    pub kinds: Vec<String>,
    /// Selected kind.
    pub kind_ix: usize,
    /// Choices when the target is a selector (database connections).
    pub choices: Vec<String>,
    /// Label of the primary button in its current state.
    pub action: String,
    /// The primary button currently stops something.
    pub busy: bool,
    /// Icon of the primary button.
    pub icon: &'static str,
}

/// Inputs and editors whose edits make the tab dirty.
#[derive(Default)]
pub struct Watch {
    /// Single and multi-line inputs.
    pub inputs: Vec<Entity<InputState>>,
    /// Code editors.
    pub editors: Vec<Entity<CodeEditor>>,
}

/// What a hosted view needs from the app each time it is used.
#[derive(Clone)]
pub struct AppCtx {
    /// Variable scopes of the active environment.
    pub scopes: rigel_script::VariableScopes,
    /// Collection root.
    pub root: Option<std::path::PathBuf>,
    /// The workspace is fully trusted.
    pub trusted: bool,
    /// Database context (root, scopes, environment).
    pub db: Option<DbContext>,
}

impl AppCtx {
    /// What the connection pickers need: collection, environment, production, trust.
    pub fn conn_scope(&self) -> super::connections::Scope {
        super::connections::Scope {
            root: self.root.clone(),
            env: self.db.as_ref().and_then(|d| d.env_name.clone()),
            production: self.db.as_ref().is_some_and(|d| d.production),
            trusted: self.trusted,
            scopes: self.scopes.clone(),
        }
    }
}

/// The hosted view of a protocol tab. Its session (connections, running
/// calls) belongs to the tab and ends when the tab closes.
#[derive(Clone)]
pub enum ProtoView {
    /// WebSocket, Socket.IO, SSE, GraphQL subscriptions.
    Realtime(Entity<RealtimeView>),
    /// gRPC.
    Grpc(Entity<GrpcView>),
    /// Kafka.
    Kafka(Entity<KafkaView>),
    /// Redis, MQTT, AMQP, NATS, SQS, SNS, Pub/Sub, Service Bus.
    Messaging(Entity<MessagingView>),
    /// Database query.
    Db(Entity<DatabaseView>),
    /// Email (SMTP).
    Mail(Entity<MailView>),
}

macro_rules! each {
    ($s:expr, $v:ident => $e:expr) => {
        match $s {
            ProtoView::Realtime($v) => $e,
            ProtoView::Grpc($v) => $e,
            ProtoView::Kafka($v) => $e,
            ProtoView::Messaging($v) => $e,
            ProtoView::Db($v) => $e,
            ProtoView::Mail($v) => $e,
        }
    };
}

impl ProtoView {
    /// True for kinds a tab hosts through this module.
    pub fn hosts(kind: RequestKind) -> bool {
        !matches!(
            kind,
            RequestKind::Http | RequestKind::Graphql | RequestKind::Manual
        )
    }

    /// A fresh idle view for `kind`.
    pub fn create<V: 'static>(
        kind: RequestKind,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> ProtoView {
        let tz = crate::panels::host::tz_offset_min();
        match kind {
            RequestKind::Websocket
            | RequestKind::Socketio
            | RequestKind::Sse
            | RequestKind::GraphqlWs => {
                ProtoView::Realtime(cx.new(|cx| RealtimeView::new(tz, window, cx)))
            }
            RequestKind::Grpc => ProtoView::Grpc(cx.new(|cx| GrpcView::new(tz, window, cx))),
            RequestKind::Kafka => ProtoView::Kafka(cx.new(|cx| KafkaView::new(tz, window, cx))),
            RequestKind::Message => {
                ProtoView::Messaging(cx.new(|cx| MessagingView::new(tz, window, cx)))
            }
            RequestKind::Mail => ProtoView::Mail(cx.new(|cx| MailView::new(tz, window, cx))),
            RequestKind::Db | RequestKind::Http | RequestKind::Graphql | RequestKind::Manual => {
                ProtoView::Db(cx.new(|cx| DatabaseView::new(window, cx)))
            }
        }
    }

    /// Hand the view the current environment and collection.
    pub fn set_context<V: 'static>(&self, ctx: &AppCtx, cx: &mut Context<V>) {
        match self {
            ProtoView::Realtime(v) => {
                v.update(cx, |v, cx| {
                    v.set_context(ctx.scopes.clone(), ctx.root.clone(), ctx.trusted, cx)
                });
            }
            ProtoView::Grpc(v) => {
                v.update(cx, |v, _| {
                    v.set_context(ctx.scopes.clone(), ctx.root.clone(), ctx.trusted)
                });
            }
            ProtoView::Kafka(v) => {
                let scope = ctx.conn_scope();
                v.update(cx, |v, cx| {
                    v.set_context(ctx.root.clone(), ctx.trusted);
                    v.set_scopes(ctx.scopes.clone());
                    v.set_scope(scope, cx);
                });
            }
            ProtoView::Messaging(v) => {
                let scope = ctx.conn_scope();
                v.update(cx, |v, cx| v.set_scope(scope, cx));
            }
            ProtoView::Db(v) => {
                if let Some(db) = ctx.db.clone() {
                    v.update(cx, |v, cx| v.tab_context(db, cx));
                }
            }
            ProtoView::Mail(v) => {
                let scope = ctx.conn_scope();
                v.update(cx, |v, cx| v.set_scope(scope, cx));
            }
        }
    }

    /// Fill the view from a saved item.
    pub fn load_request<V: 'static>(
        &self,
        req: &Request,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        match self {
            ProtoView::Realtime(v) => v.update(cx, |v, cx| v.load_request(req, window, cx)),
            ProtoView::Grpc(v) => v.update(cx, |v, cx| v.load_request(req, window, cx)),
            ProtoView::Kafka(v) => v.update(cx, |v, cx| v.load_request(req, window, cx)),
            ProtoView::Messaging(v) => v.update(cx, |v, cx| v.load_request(req, window, cx)),
            ProtoView::Db(v) => v.update(cx, |v, cx| v.load_request(req, window, cx)),
            ProtoView::Mail(v) => v.update(cx, |v, cx| v.load_request(req, window, cx)),
        }
    }

    /// The item the view currently describes, on top of `base`.
    pub fn to_request(&self, base: &Request, cx: &App) -> Request {
        match self {
            ProtoView::Realtime(v) => {
                // Authorization is edited in the shared HTTP auth panel (the draft).
                let mut r = v.read(cx).to_request(base, cx);
                r.auth = base.auth.clone();
                r
            }
            ProtoView::Grpc(v) => v.read(cx).to_request(base, cx),
            ProtoView::Kafka(v) => v.read(cx).to_request(base, cx),
            ProtoView::Messaging(v) => v.read(cx).to_request(base, cx),
            ProtoView::Db(v) => v.read(cx).to_request(base, cx),
            ProtoView::Mail(v) => v.read(cx).to_request(base, cx),
        }
    }

    /// Request-bar content.
    pub fn bar(&self, cx: &App) -> Bar {
        match self {
            ProtoView::Realtime(v) => v.read(cx).tab_bar(cx),
            ProtoView::Grpc(v) => v.read(cx).tab_bar(cx),
            ProtoView::Kafka(v) => v.read(cx).tab_bar(cx),
            ProtoView::Messaging(v) => v.read(cx).tab_bar(cx),
            ProtoView::Db(v) => v.read(cx).tab_bar(cx),
            ProtoView::Mail(v) => v.read(cx).tab_bar(cx),
        }
    }

    /// Sub-tabs in order (the common ones are appended by the host).
    pub fn subtabs(&self, cx: &App) -> Vec<SubTab> {
        match self {
            ProtoView::Realtime(v) => v.read(cx).tab_subtabs(),
            ProtoView::Grpc(v) => v.read(cx).tab_subtabs(),
            ProtoView::Kafka(v) => v.read(cx).tab_subtabs(),
            ProtoView::Messaging(v) => v.read(cx).tab_subtabs(),
            ProtoView::Db(v) => v.read(cx).tab_subtabs(),
            ProtoView::Mail(v) => v.read(cx).tab_subtabs(),
        }
    }

    /// The panel of sub-tab `id`, or `None` for a common one.
    pub fn panel<V: 'static>(
        &self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> Option<AnyElement> {
        match self {
            ProtoView::Realtime(v) => v.update(cx, |v, cx| v.tab_panel(id, window, cx)),
            ProtoView::Grpc(v) => v.update(cx, |v, cx| v.tab_panel(id, window, cx)),
            ProtoView::Kafka(v) => v.update(cx, |v, cx| v.tab_panel(id, window, cx)),
            ProtoView::Messaging(v) => v.update(cx, |v, cx| v.tab_panel(id, window, cx)),
            ProtoView::Db(v) => v.update(cx, |v, cx| v.tab_panel(id, window, cx)),
            ProtoView::Mail(v) => v.update(cx, |v, cx| v.tab_panel(id, window, cx)),
        }
    }

    /// Names of the response views (messages, results...), before Tests.
    pub fn resp_tabs(&self, cx: &App) -> Vec<&'static str> {
        match self {
            ProtoView::Realtime(v) => v.read(cx).tab_resp_tabs(),
            ProtoView::Grpc(v) => v.read(cx).tab_resp_tabs(),
            ProtoView::Kafka(v) => v.read(cx).tab_resp_tabs(),
            ProtoView::Messaging(v) => v.read(cx).tab_resp_tabs(),
            ProtoView::Db(v) => v.read(cx).tab_resp_tabs(),
            ProtoView::Mail(v) => v.read(cx).tab_resp_tabs(),
        }
    }

    /// Body of response view `ix`.
    pub fn response<V: 'static>(&self, ix: usize, cx: &mut Context<V>) -> AnyElement {
        match self {
            ProtoView::Realtime(v) => v.update(cx, |v, cx| v.tab_response(ix, cx)),
            ProtoView::Grpc(v) => v.update(cx, |v, cx| v.tab_response(ix, cx)),
            ProtoView::Kafka(v) => v.update(cx, |v, cx| v.tab_response(ix, cx)),
            ProtoView::Messaging(v) => v.update(cx, |v, cx| v.tab_response(ix, cx)),
            ProtoView::Db(v) => v.update(cx, |v, cx| v.tab_response(ix, cx)),
            ProtoView::Mail(v) => v.update(cx, |v, cx| v.tab_response(ix, cx)),
        }
    }

    /// Status strip of the response pane.
    pub fn status(&self, cx: &App) -> Status {
        match self {
            ProtoView::Realtime(v) => v.read(cx).tab_status(cx),
            ProtoView::Grpc(v) => v.read(cx).tab_status(cx),
            ProtoView::Kafka(v) => v.read(cx).tab_status(cx),
            ProtoView::Messaging(v) => v.read(cx).tab_status(cx),
            ProtoView::Db(v) => v.read(cx).tab_status(cx),
            ProtoView::Mail(v) => v.read(cx).tab_status(cx),
        }
    }

    /// A sub-tab the view asks the tab to switch to (taken once).
    pub fn take_goto<V: 'static>(&self, cx: &mut Context<V>) -> Option<&'static str> {
        match self {
            ProtoView::Db(v) => v.update(cx, |v, _| v.goto.take()),
            _ => None,
        }
    }

    /// The view asks the tab to open its selector dropdown ("Pick another"; taken once).
    pub fn take_open_choices<V: 'static>(&self, cx: &mut Context<V>) -> bool {
        match self {
            ProtoView::Db(v) if v.read(cx).open_choices => {
                v.update(cx, |v, _| std::mem::take(&mut v.open_choices))
            }
            _ => false,
        }
    }

    /// Re-read what the view lists from disk (database connections) when the tab is
    /// shown, its selector opens or its Connection sub-tab is picked.
    pub fn refresh_lists<V: 'static>(&self, cx: &mut Context<V>) {
        match self {
            ProtoView::Db(v) => v.update(cx, |v, cx| v.reload(cx)),
            ProtoView::Messaging(v) => v.update(cx, |v, cx| v.refresh_connections(cx)),
            ProtoView::Kafka(v) => v.update(cx, |v, cx| v.refresh_connections(cx)),
            _ => {}
        }
    }

    /// A response view (by name) the view asks the tab to show, e.g. the
    /// received messages once listening starts (taken once).
    pub fn take_resp_goto<V: 'static>(&self, cx: &mut Context<V>) -> Option<&'static str> {
        match self {
            ProtoView::Kafka(v) => v.update(cx, |v, _| v.resp_goto.take()),
            ProtoView::Messaging(v) => v.update(cx, |v, _| v.resp_goto.take()),
            ProtoView::Mail(v) => v.update(cx, |v, _| v.resp_goto.take()),
            _ => None,
        }
    }

    /// Tell the view which of its sub-tabs is active: the primary action of
    /// message tabs follows it (Message sends, Consume / Subscribe listens).
    pub fn set_sub<V: 'static>(&self, id: &'static str, cx: &mut Context<V>) {
        match self {
            ProtoView::Kafka(v) if v.read(cx).sub != id => v.update(cx, |v, _| v.sub = id),
            ProtoView::Messaging(v) if v.read(cx).sub_tab != id => {
                v.update(cx, |v, _| v.set_sub_tab(id))
            }
            ProtoView::Mail(v) if v.read(cx).sub != id => v.update(cx, |v, _| v.sub = id),
            _ => {}
        }
    }

    /// A problem to show under the request bar (a variable that is not set,
    /// a form error), or `None`.
    pub fn notice(&self, cx: &App) -> Option<String> {
        match self {
            ProtoView::Kafka(v) => v.read(cx).notice(),
            ProtoView::Messaging(v) => v.read(cx).notice(),
            ProtoView::Mail(v) => v.read(cx).notice(),
            ProtoView::Db(v) => v.read(cx).tab_notice(),
            _ => None,
        }
    }

    /// Hand the view the Authorization currently set on the item.
    pub fn set_auth<V: 'static>(&self, auth: &rigel_model::Auth, cx: &mut Context<V>) {
        match self {
            ProtoView::Realtime(v) => v.update(cx, |v, _| v.set_full_auth(auth)),
            ProtoView::Grpc(v) => v.update(cx, |v, _| v.set_auth(auth)),
            _ => {}
        }
    }

    /// What post-response scripts run against: a key that changes with every
    /// new message or result, the body JSON (`messages` / `rows`) and a summary.
    pub fn script_snapshot(&self, cx: &App) -> Option<(u64, serde_json::Value, String)> {
        each!(self, v => v.read(cx).script_snapshot(cx))
    }

    /// Run the primary action (Connect, Disconnect, Publish, Consume, Invoke, Run).
    pub fn primary<V: 'static>(&self, cx: &mut Context<V>) {
        each!(self, v => v.update(cx, |v, cx| v.tab_primary(cx)))
    }

    /// Stop what runs without closing the session.
    pub fn stop<V: 'static>(&self, cx: &mut Context<V>) {
        each!(self, v => v.update(cx, |v, cx| v.tab_stop(cx)))
    }

    /// End the session (tab closed).
    pub fn close<V: 'static>(&self, cx: &mut Context<V>) {
        each!(self, v => v.update(cx, |v, cx| v.tab_close(cx)))
    }

    /// Pick entry `ix` of the kind menu (`kinds`) or the selector (`choices`).
    pub fn choose<V: 'static>(&self, ix: usize, window: &mut Window, cx: &mut Context<V>) {
        match self {
            ProtoView::Realtime(v) => v.update(cx, |v, cx| v.tab_choose(ix, window, cx)),
            ProtoView::Grpc(_) | ProtoView::Kafka(_) | ProtoView::Mail(_) => {}
            ProtoView::Messaging(v) => v.update(cx, |v, cx| v.tab_choose(ix, window, cx)),
            ProtoView::Db(v) => v.update(cx, |v, cx| v.tab_choose(ix, window, cx)),
        }
    }

    /// Inputs whose edits mark the tab dirty.
    pub fn watch(&self, cx: &App) -> Watch {
        match self {
            ProtoView::Realtime(v) => v.read(cx).tab_watch(),
            ProtoView::Grpc(v) => v.read(cx).tab_watch(),
            ProtoView::Kafka(v) => v.read(cx).tab_watch(),
            ProtoView::Messaging(v) => v.read(cx).tab_watch(),
            ProtoView::Db(v) => v.read(cx).tab_watch(),
            ProtoView::Mail(v) => v.read(cx).tab_watch(),
        }
    }

    /// Subscribe `f` to every change of the view: notifications of the entity,
    /// edits of its inputs and of its editors.
    pub fn observe_all<V: 'static>(
        &self,
        window: &mut Window,
        cx: &mut Context<V>,
        f: impl Fn(&mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    ) -> Vec<gpui::Subscription> {
        use gpui_component::input::InputEvent;
        let mut subs = Vec::new();
        let g = f.clone();
        subs.push(each!(self, v => cx.observe_in(v, window, move |this, _, window, cx| g(this, window, cx))));
        let w = self.watch(cx);
        for i in w.inputs {
            let g = f.clone();
            subs.push(
                cx.subscribe_in(&i, window, move |this, _, ev: &InputEvent, window, cx| {
                    if matches!(ev, InputEvent::Change) {
                        g(this, window, cx)
                    }
                }),
            );
        }
        for e in w.editors {
            let g = f.clone();
            subs.push(cx.subscribe_in(
                &e,
                window,
                move |this, _, _: &crate::widgets::editor::Edited, window, cx| g(this, window, cx),
            ));
        }
        subs
    }
}
