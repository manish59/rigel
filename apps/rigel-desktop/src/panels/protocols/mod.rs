//! Protocol screens: Realtime (WebSocket, Socket.IO, SSE, GraphQL
//! subscriptions), gRPC, Kafka and Messaging (Redis, MQTT, AMQP, NATS, SQS,
//! SNS, Pub/Sub, Service Bus).
//!
//! Each is a tool window hosted by `host.rs` that lives for the whole session,
//! so connections keep running while the window is closed. Network I/O runs on
//! the shared tokio runtime; the views only render batches of events.

pub mod form;
pub mod logpane;
pub mod model;
pub mod pump;
pub mod realtime;

use gpui::{AnyElement, AppContext as _, Context, Entity, IntoElement, Window};

use self::realtime::RealtimeView;
use crate::app::AppView;
use crate::panels::host::{Tool, tz_offset_min};

/// Lazily created protocol views.
#[derive(Default)]
pub struct Protocols {
    realtime: Option<Entity<RealtimeView>>,
}

impl AppView {
    /// Open (creating on first use) the protocol screen for `tool`, handing it
    /// the active environment and collection root.
    pub(crate) fn open_protocol(&mut self, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        let scopes = self.scopes();
        let root = self.ws.as_ref().map(|w| w.root.clone());
        match tool {
            Tool::Realtime => {
                let view = self
                    .tools
                    .protocols
                    .realtime
                    .get_or_insert_with(|| cx.new(|cx| RealtimeView::new(tz_offset_min(), window, cx)))
                    .clone();
                view.update(cx, |v, cx| v.set_context(scopes, root, cx));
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

    /// The body of an open protocol window.
    pub(crate) fn protocol_body(&self, tool: Tool) -> Option<AnyElement> {
        match tool {
            Tool::Realtime => self
                .tools
                .protocols
                .realtime
                .clone()
                .map(IntoElement::into_any_element),
            _ => None,
        }
    }
}
