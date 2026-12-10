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
pub mod conn_panel;
pub mod connections;
pub mod demo;
pub mod form;
pub mod grpc;
pub mod kafka;
pub mod logpane;
pub mod mail;
pub mod messaging;
pub mod model;
pub mod picker;
pub mod pump;
pub mod realtime;
pub mod tab;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_conn_values;
#[cfg(test)]
mod tests_connections;
#[cfg(test)]
mod tests_grpc;
#[cfg(test)]
mod tests_kafka;
#[cfg(test)]
mod tests_mail;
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
    realtime: Option<Entity<RealtimeView>>,
    grpc: Option<Entity<GrpcView>>,
    kafka: Option<Entity<KafkaView>>,
    messaging: Option<Entity<MessagingView>>,
}

impl AppView {
    /// What the connection pickers of the tool windows need (collection, environment,
    /// production by the shared rule, trust).
    fn conn_scope(&self) -> connections::Scope {
        let env = self.active_env_color();
        let production = env.as_ref().is_some_and(|(name, c)| {
            rigel_model::env::is_production(
                name,
                *c == Some(crate::panels::env::color::EnvColor::Red),
            )
        });
        connections::Scope {
            root: self.ws.as_ref().map(|w| w.root.clone()),
            env: env.map(|(n, _)| n),
            production,
            trusted: self
                .ws
                .as_ref()
                .is_none_or(|w| w.trust.level() == rigel_engine::Trust::Full),
            scopes: self.scopes(),
        }
    }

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
        let trusted = self
            .ws
            .as_ref()
            .is_none_or(|w| w.trust.level() == rigel_engine::Trust::Full);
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
                view.update(cx, |v, cx| v.set_context(scopes, root, trusted, cx));
                if self.ephemeral
                    && std::env::var_os("RIGEL_PROTOCOL_DEMO").is_some()
                    && !self.tools.protocols.demoed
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
                view.update(cx, |v, _| v.set_context(scopes, root, trusted));
                if self.ephemeral
                    && std::env::var_os("RIGEL_PROTOCOL_DEMO").is_some()
                    && !self.tools.protocols.demoed
                {
                    self.tools.protocols.demoed = true;
                    view.update(cx, |v, cx| v.demo(window, cx));
                }
            }
            Tool::Kafka => {
                let view = self
                    .tools
                    .protocols
                    .kafka
                    .get_or_insert_with(|| cx.new(|cx| KafkaView::new(tz_offset_min(), window, cx)))
                    .clone();
                let scope = self.conn_scope();
                view.update(cx, |v, cx| {
                    v.set_context(root, trusted);
                    v.set_scopes(scopes);
                    v.set_scope(scope, cx);
                });
                if self.ephemeral
                    && std::env::var_os("RIGEL_PROTOCOL_DEMO").is_some()
                    && !self.tools.protocols.demoed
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
                let scope = self.conn_scope();
                view.update(cx, |v, cx| {
                    v.set_context(scopes, trusted);
                    v.set_scope(scope, cx);
                });
                if self.ephemeral
                    && std::env::var_os("RIGEL_PROTOCOL_DEMO").is_some()
                    && !self.tools.protocols.demoed
                {
                    self.tools.protocols.demoed = true;
                    view.update(cx, |v, cx| v.demo(window, cx));
                }
            }
            _ => return,
        }
        self.tools.open = Some(tool);
    }

    /// Open a new scratch tab on a fresh connection of `kind`.
    pub(crate) fn new_realtime(
        &mut self,
        kind: realtime::model::Kind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use rigel_model::RequestKind;
        let k = match kind {
            realtime::model::Kind::WebSocket => RequestKind::Websocket,
            realtime::model::Kind::SocketIo => RequestKind::Socketio,
            realtime::model::Kind::Sse => RequestKind::Sse,
            realtime::model::Kind::GraphQl => RequestKind::GraphqlWs,
        };
        self.new_scratch_kind(k, None, window, cx);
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
