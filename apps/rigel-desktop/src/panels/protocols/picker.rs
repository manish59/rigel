//! The new-request type picker: a popover with every request type, opened by
//! "+ Req" in the sidebar and by the New Request shortcut.

use gpui::prelude::*;
use gpui::{AnyElement, Context, FontWeight, IntoElement, SharedString, Window, div};
use gpui_component::layer::deferred;
use rigel_model::{Body, Request, RequestKind};

use super::messaging::model::Source;
use super::realtime::model::Kind as RtKind;
use crate::app::AppView;
use crate::ops;
use crate::theme::{Palette, font, pal, radius, s};

/// A request type offered by the picker.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Choice {
    /// Plain HTTP request.
    Http,
    /// GraphQL over HTTP.
    GraphQl,
    /// WebSocket connection.
    WebSocket,
    /// Socket.IO connection.
    SocketIo,
    /// Server-Sent Events stream.
    Sse,
    /// gRPC call.
    Grpc,
    /// Kafka topics, consume and produce.
    Kafka,
    /// A messaging source.
    Messaging(Source),
    /// Database client.
    Database,
    /// Send an e-mail over SMTP.
    Email,
    /// A step a person does and records by hand.
    Manual,
}

/// Every choice in display order.
pub const CHOICES: [Choice; 17] = [
    Choice::Http,
    Choice::GraphQl,
    Choice::WebSocket,
    Choice::SocketIo,
    Choice::Sse,
    Choice::Grpc,
    Choice::Kafka,
    Choice::Messaging(Source::Redis),
    Choice::Messaging(Source::Mqtt),
    Choice::Messaging(Source::Amqp),
    Choice::Messaging(Source::Nats),
    Choice::Messaging(Source::Sqs),
    Choice::Messaging(Source::PubSub),
    Choice::Messaging(Source::ServiceBus),
    Choice::Database,
    Choice::Email,
    Choice::Manual,
];

impl Choice {
    /// The saved-item kind (and messaging source) this choice creates; `None`
    /// for HTTP and GraphQL, which are ordinary requests.
    pub fn saved_kind(self) -> Option<(RequestKind, Option<Source>)> {
        Some(match self {
            Choice::Http | Choice::GraphQl => return None,
            Choice::WebSocket => (RequestKind::Websocket, None),
            Choice::SocketIo => (RequestKind::Socketio, None),
            Choice::Sse => (RequestKind::Sse, None),
            Choice::Grpc => (RequestKind::Grpc, None),
            Choice::Kafka => (RequestKind::Kafka, None),
            Choice::Messaging(src) => (RequestKind::Message, Some(src)),
            Choice::Database => (RequestKind::Db, None),
            Choice::Email => (RequestKind::Mail, None),
            Choice::Manual => (RequestKind::Manual, None),
        })
    }

    /// Menu title.
    pub fn title(self) -> &'static str {
        match self {
            Choice::Http => "HTTP",
            Choice::GraphQl => "GraphQL",
            Choice::WebSocket => "WebSocket",
            Choice::SocketIo => "Socket.IO",
            Choice::Sse => "SSE",
            Choice::Grpc => "gRPC",
            Choice::Kafka => "Kafka",
            Choice::Messaging(Source::Redis) => "Redis",
            Choice::Messaging(Source::Mqtt) => "MQTT",
            Choice::Messaging(Source::Amqp) => "RabbitMQ (AMQP)",
            Choice::Messaging(Source::Nats) => "NATS",
            Choice::Messaging(Source::Sqs | Source::Sns) => "SQS / SNS",
            Choice::Messaging(Source::PubSub) => "Google Pub/Sub",
            Choice::Messaging(Source::ServiceBus) => "Azure Service Bus",
            Choice::Messaging(Source::Kafka) => "Kafka",
            Choice::Database => "Database",
            Choice::Email => "Email (SMTP)",
            Choice::Manual => "Manual step",
        }
    }

    /// One-line description.
    pub fn blurb(self) -> &'static str {
        match self {
            Choice::Http => "REST and web requests, saved in the project",
            Choice::GraphQl => "Queries and mutations with variables",
            Choice::WebSocket => "Open a socket, send and watch messages",
            Choice::SocketIo => "Events, namespaces and acknowledgements",
            Choice::Sse => "Watch a server-sent event stream",
            Choice::Grpc => "Reflection or .proto, all streaming modes",
            Choice::Kafka => "Topics, live consume, produce, group lag",
            Choice::Messaging(Source::Redis) => "Commands, pub/sub and streams",
            Choice::Messaging(Source::Mqtt) => "Publish and subscribe to topics",
            Choice::Messaging(Source::Amqp) => "Exchanges, queues and bindings",
            Choice::Messaging(Source::Nats) => "Subjects, requests and JetStream",
            Choice::Messaging(Source::Sqs | Source::Sns) => "AWS queues and topics",
            Choice::Messaging(Source::PubSub) => "Publish and pull subscriptions",
            Choice::Messaging(Source::ServiceBus) => "Queues and topic subscriptions",
            Choice::Messaging(Source::Kafka) => "Topics, live consume, produce, group lag",
            Choice::Database => "SQL, Mongo, Redis and Dynamo",
            Choice::Email => "Send a message to test inboxes and reply flows",
            Choice::Manual => "Steps a person does and records",
        }
    }

    /// Short glyph for the icon tile.
    pub fn glyph(self) -> &'static str {
        match self {
            Choice::Http => "⇄",
            Choice::GraphQl => "◈",
            Choice::WebSocket => "⇅",
            Choice::SocketIo => "ϟ",
            Choice::Sse => "≋",
            Choice::Grpc => "⬡",
            Choice::Kafka => "▤",
            Choice::Messaging(Source::Redis) => "◆",
            Choice::Messaging(Source::Mqtt) => "◉",
            Choice::Messaging(Source::Amqp) => "✉",
            Choice::Messaging(Source::Nats) => "✦",
            Choice::Messaging(_) => "☁",
            Choice::Database => "▦",
            Choice::Email => "✉",
            Choice::Manual => "☑",
        }
    }

    fn tint(self, p: Palette) -> u32 {
        match self {
            Choice::Http | Choice::GraphQl => p.accent,
            Choice::WebSocket | Choice::SocketIo | Choice::Sse | Choice::Grpc => p.ok,
            Choice::Kafka | Choice::Messaging(_) => p.violet,
            Choice::Database => p.warn,
            Choice::Email => p.violet,
            Choice::Manual => p.info,
        }
    }
}

/// A fresh GraphQL request.
pub fn graphql_request(seq: u32) -> Request {
    let mut r = Request::new("New request", "POST", "{{base_url}}/graphql");
    r.seq = seq;
    r.body = Body::Graphql {
        query: "query {\n  __typename\n}\n".into(),
        variables: None,
    };
    r
}

impl AppView {
    /// Open the type picker; HTTP and GraphQL are created in `folder`.
    pub fn show_type_picker(&mut self, folder: String, cx: &mut Context<Self>) {
        self.tools.open = None;
        self.tools.protocols.picker = Some(folder);
        cx.notify();
    }

    /// Run a picker choice.
    pub fn pick_type(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        let folder = self.tools.protocols.picker.take().unwrap_or_default();
        // Scratch mode: every new item is an unsaved tab (see `scratch.rs`).
        if self.is_scratch() && self.pick_scratch_type(choice, window, cx) {
            cx.notify();
            return;
        }
        // With a collection open, protocol types become saved items.
        if let Some((kind, source)) = choice.saved_kind()
            && self.ws.is_some()
        {
            self.new_saved_item(&folder, kind, source, window, cx);
            cx.notify();
            return;
        }
        match choice {
            Choice::Http => {
                if self.ws.is_some() {
                    self.new_request_in(&folder, window, cx);
                } else {
                    self.new_scratch(window, cx);
                }
            }
            Choice::GraphQl => self.new_graphql_in(&folder, window, cx),
            Choice::WebSocket => self.new_realtime(RtKind::WebSocket, window, cx),
            Choice::SocketIo => self.new_realtime(RtKind::SocketIo, window, cx),
            Choice::Sse => self.new_realtime(RtKind::Sse, window, cx),
            Choice::Grpc => self.new_scratch_kind(RequestKind::Grpc, None, window, cx),
            Choice::Kafka => self.new_scratch_kind(RequestKind::Kafka, None, window, cx),
            Choice::Messaging(src) => {
                self.new_scratch_kind(RequestKind::Message, Some(src), window, cx)
            }
            Choice::Database => self.new_scratch_kind(RequestKind::Db, None, window, cx),
            Choice::Email => self.new_scratch_kind(RequestKind::Mail, None, window, cx),
            Choice::Manual => self.new_scratch_kind(RequestKind::Manual, None, window, cx),
        }
        cx.notify();
    }

    /// Create a saved item of `kind` in `folder` and start naming it inline;
    /// clicking it in the sidebar opens its screen.
    pub(crate) fn new_saved_item(
        &mut self,
        folder: &str,
        kind: RequestKind,
        source: Option<Source>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.root().map(|r| r.to_owned()) else {
            return;
        };
        let seq = ops::next_seq_on_disk(&root, folder);
        if kind == RequestKind::Manual {
            match ops::new_manual(&root, folder, "New manual step", seq) {
                Ok(path) => {
                    if !folder.is_empty() {
                        self.expanded.insert(folder.to_owned());
                    }
                    self.pending_rename = Some(path.clone());
                    self.open_request(&path, window, cx);
                    self.revalidate(cx);
                }
                Err(e) => self.toast(e, cx),
            }
            return;
        }
        let res = ops::new_request(&root, folder, "New request", seq, "").and_then(|path| {
            let mut req = super::bind::starter("New request", kind, source);
            req.seq = seq;
            rigel_model::fs::save_request(&root.join(&path), &req).map_err(|e| e.to_string())?;
            Ok(path)
        });
        match res {
            Ok(path) => {
                if !folder.is_empty() {
                    self.expanded.insert(folder.to_owned());
                }
                self.pending_rename = Some(path.clone());
                self.open_request(&path, window, cx);
                self.revalidate(cx);
            }
            Err(e) => self.toast(e, cx),
        }
    }

    /// Create a GraphQL request (POST, GraphQL body) and start renaming it.
    fn new_graphql_in(&mut self, folder: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root().map(|r| r.to_owned()) else {
            self.new_scratch(window, cx);
            return;
        };
        let seq = ops::next_seq_on_disk(&root, folder);
        let res = ops::new_request(&root, folder, "New request", seq, "").and_then(|path| {
            rigel_model::fs::save_request(&root.join(&path), &graphql_request(seq))
                .map_err(|e| e.to_string())?;
            Ok(path)
        });
        match res {
            Ok(path) => {
                if !folder.is_empty() {
                    self.expanded.insert(folder.to_owned());
                }
                self.pending_rename = Some(path.clone());
                self.open_request(&path, window, cx);
                self.revalidate(cx);
            }
            Err(e) => self.toast(e, cx),
        }
    }

    /// The picker popover, when open.
    pub fn render_type_picker(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.tools.protocols.picker.as_ref()?;
        let p = pal(cx);
        let mut cols = [
            div().flex().flex_col().gap(s(2.)),
            div().flex().flex_col().gap(s(2.)),
        ];
        for (ix, c) in CHOICES.into_iter().enumerate() {
            let tint = c.tint(p);
            let row = crate::qa::idiv(("pick-type", ix))
                .flex()
                .items_center()
                .gap(s(10.))
                .px(s(8.))
                .py(s(6.))
                .w(s(318.))
                .rounded(s(radius::M))
                .cursor_pointer()
                .hover(move |st| st.bg(p.c(p.raised)))
                .on_click(cx.listener(move |this, _, w, cx| this.pick_type(c, w, cx)))
                .child(
                    div()
                        .size(s(28.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(s(radius::M))
                        .bg(p.c(tint).opacity(0.16))
                        .text_color(p.c(tint))
                        .text_size(s(15.))
                        .child(c.glyph()),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(s(font::M))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.c(p.text))
                                .child(c.title()),
                        )
                        .child(
                            div()
                                .text_size(s(font::XS))
                                .text_color(p.c(p.muted))
                                .child(SharedString::from(c.blurb())),
                        ),
                );
            let col = if ix < 9 { 0 } else { 1 };
            let [a, b] = std::mem::replace(&mut cols, [div(), div()]);
            cols = if col == 0 {
                [a.child(row), b]
            } else {
                [a, b.child(row)]
            };
        }
        let [a, b] = cols;
        let card = div()
            .id("type-picker")
            .occlude()
            .flex()
            .flex_col()
            .gap(s(6.))
            .p(s(8.))
            .rounded(s(radius::L))
            .bg(p.c(p.panel))
            .border_1()
            .border_color(p.c(p.border))
            .shadow_lg()
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .px(s(8.))
                    .text_size(s(font::XS))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.c(p.faint))
                    .child("NEW REQUEST"),
            )
            .child(div().flex().gap(s(6.)).child(a).child(b));
        let scrim = div()
            .id("type-picker-scrim")
            .absolute()
            .size_full()
            .top_0()
            .left_0()
            // Centered modal over a dimmed window.
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::hsla(0., 0., 0., 0.35))
            .occlude()
            .on_click(cx.listener(|this, _, _, cx| {
                this.tools.protocols.picker = None;
                cx.notify();
            }))
            .child(card);
        Some(deferred(scrim).into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_seventeen_types_are_offered_once() {
        assert_eq!(CHOICES.len(), 17);
        let titles: std::collections::HashSet<_> = CHOICES.iter().map(|c| c.title()).collect();
        assert_eq!(titles.len(), 17);
        assert!(
            CHOICES
                .iter()
                .all(|c| !c.blurb().is_empty() && !c.glyph().is_empty())
        );
    }

    #[test]
    fn graphql_request_sets_the_body_mode() {
        let r = graphql_request(3);
        assert_eq!(r.method, "POST");
        assert!(matches!(r.body, Body::Graphql { .. }));
        assert_eq!(r.seq, 3);
    }
}
