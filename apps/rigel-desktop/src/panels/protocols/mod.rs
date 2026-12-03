//! Protocol screens: Realtime (WebSocket, Socket.IO, SSE, GraphQL
//! subscriptions), gRPC, Kafka and Messaging (Redis, MQTT, AMQP, NATS, SQS,
//! SNS, Pub/Sub, Service Bus).
//!
//! Each is a tool window hosted by `host.rs` that lives for the whole session,
//! so connections keep running while the window is closed. Network I/O runs on
//! the shared tokio runtime; the views only render batches of events.

// Accessors and helpers that only tests and the demo scenes call.
#![cfg_attr(not(test), allow(dead_code))]

pub mod bind;
pub mod demo;
pub mod form;
pub mod grpc;
pub mod kafka;
pub mod logpane;
pub mod messaging;
pub mod model;
pub mod picker;
pub mod pump;
pub mod realtime;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_grpc;
#[cfg(test)]
mod tests_kafka;
#[cfg(test)]
mod tests_messaging;

use gpui::{AnyElement, AppContext as _, Context, Entity, IntoElement, Window};

use self::grpc::GrpcView;
use self::kafka::KafkaView;
use self::messaging::MessagingView;
use self::realtime::RealtimeView;
use crate::app::AppView;
use crate::panels::host::{Tool, tz_offset_min};

/// Lazily created protocol views.
#[derive(Default)]
pub struct Protocols {
    /// The screenshot demo already ran (`RIGEL_PROTOCOL_DEMO`).
    pub demoed: bool,
    /// Folder the open type picker creates HTTP and GraphQL requests in.
    pub picker: Option<String>,
    /// The saved item the open screen edits.
    pub bound: Option<bind::Bound>,
    realtime: Option<Entity<RealtimeView>>,
    grpc: Option<Entity<GrpcView>>,
    kafka: Option<Entity<KafkaView>>,
    messaging: Option<Entity<MessagingView>>,
}

impl Protocols {
    /// The Realtime screen, once created.
    pub fn realtime_view(&self) -> Option<&Entity<RealtimeView>> {
        self.realtime.as_ref()
    }

    /// The gRPC screen, once created.
    pub fn grpc_view(&self) -> Option<&Entity<GrpcView>> {
        self.grpc.as_ref()
    }

    /// The Kafka screen, once created.
    pub fn kafka_view(&self) -> Option<&Entity<KafkaView>> {
        self.kafka.as_ref()
    }

    /// The Messaging screen, once created.
    pub fn messaging_view(&self) -> Option<&Entity<MessagingView>> {
        self.messaging.as_ref()
    }
}

impl AppView {
    /// Open (creating on first use) the protocol screen for `tool`, handing it
    /// the active environment and collection root.
    pub(crate) fn open_protocol(
        &mut self,
        tool: Tool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scopes = self.scopes();
        let root = self.ws.as_ref().map(|w| w.root.clone());
        match tool {
            Tool::Realtime => {
                let view = self
                    .tools
                    .protocols
                    .realtime
                    .get_or_insert_with(|| {
                        cx.new(|cx| RealtimeView::new(tz_offset_min(), window, cx))
                    })
                    .clone();
                view.update(cx, |v, cx| v.set_context(scopes, root, cx));
                if std::env::var_os("RIGEL_PROTOCOL_DEMO").is_some() && !self.tools.protocols.demoed
                {
                    self.tools.protocols.demoed = true;
                    view.update(cx, |v, cx| v.demo(window, cx));
                }
            }
            Tool::Grpc => {
                let view = self
                    .tools
                    .protocols
                    .grpc
                    .get_or_insert_with(|| cx.new(|cx| GrpcView::new(tz_offset_min(), window, cx)))
                    .clone();
                view.update(cx, |v, _| v.set_context(scopes, root));
                if std::env::var_os("RIGEL_PROTOCOL_DEMO").is_some() && !self.tools.protocols.demoed
                {
                    self.tools.protocols.demoed = true;
                    view.update(cx, |v, cx| v.demo(window, cx));
                }
            }
            Tool::Kafka => {
                let trusted = self
                    .ws
                    .as_ref()
                    .is_none_or(|w| w.trust.level() == rigel_engine::Trust::Full);
                let view = self
                    .tools
                    .protocols
                    .kafka
                    .get_or_insert_with(|| cx.new(|cx| KafkaView::new(tz_offset_min(), window, cx)))
                    .clone();
                view.update(cx, |v, _| {
                    v.set_context(root, trusted);
                    v.set_scopes(scopes);
                });
                if std::env::var_os("RIGEL_PROTOCOL_DEMO").is_some() && !self.tools.protocols.demoed
                {
                    self.tools.protocols.demoed = true;
                    view.update(cx, |v, cx| v.demo(window, cx));
                }
            }
            Tool::Messaging => {
                let view = self
                    .tools
                    .protocols
                    .messaging
                    .get_or_insert_with(|| {
                        cx.new(|cx| MessagingView::new(tz_offset_min(), window, cx))
                    })
                    .clone();
                view.update(cx, |v, _| v.set_context(scopes));
                if std::env::var_os("RIGEL_PROTOCOL_DEMO").is_some() && !self.tools.protocols.demoed
                {
                    self.tools.protocols.demoed = true;
                    view.update(cx, |v, cx| v.demo(window, cx));
                }
            }
            _ => return,
        }
        self.tools.open = Some(tool);
    }

    /// Open the Realtime screen on a fresh connection of `kind`.
    pub(crate) fn new_realtime(
        &mut self,
        kind: realtime::model::Kind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_tool(cx);
        self.git_panel = None;
        self.open_protocol(Tool::Realtime, window, cx);
        if let Some(v) = self.tools.protocols.realtime.clone() {
            v.update(cx, |v, cx| v.set_kind(kind, cx));
        }
        cx.notify();
    }

    /// Open the Messaging window on `source`.
    pub(crate) fn open_messaging(
        &mut self,
        source: messaging::model::Source,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_tool(cx);
        self.git_panel = None;
        self.open_protocol(Tool::Messaging, window, cx);
        if let Some(v) = self.tools.protocols.messaging.clone() {
            v.update(cx, |v, cx| v.set_source(source, window, cx));
        }
    }

    /// The body of an open protocol window.
    pub(crate) fn protocol_body(&self, tool: Tool) -> Option<AnyElement> {
        match tool {
            Tool::Realtime => self
                .tools
                .protocols
                .realtime
                .clone()
                .map(IntoElement::into_any_element),
            Tool::Grpc => self
                .tools
                .protocols
                .grpc
                .clone()
                .map(IntoElement::into_any_element),
            Tool::Kafka => self
                .tools
                .protocols
                .kafka
                .clone()
                .map(IntoElement::into_any_element),
            Tool::Messaging => self
                .tools
                .protocols
                .messaging
                .clone()
                .map(IntoElement::into_any_element),
            _ => None,
        }
    }
}
