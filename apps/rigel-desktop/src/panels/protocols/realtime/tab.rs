//! A realtime item hosted in an editor tab: bar, sub-tabs and response views.

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, Window};

use super::RealtimeView;
use super::model::Kind;
use crate::panels::protocols::form;
use crate::panels::protocols::tab::{Bar, Status, SubTab, Watch, page, tone_of};

impl RealtimeView {
    pub(crate) fn tab_bar(&self, cx: &App) -> Bar {
        let active = self.state.active();
        Bar {
            badge: match self.kind {
                Kind::WebSocket => "WS",
                Kind::SocketIo => "SIO",
                Kind::Sse => "SSE",
                Kind::GraphQl => "GQL-WS",
            }
            .into(),
            target: Some(self.url.clone()),
            placeholder: "ws://localhost:8080/socket",
            target_text: form::text(&self.url, cx),
            kinds: Kind::ALL.iter().map(|k| k.name().to_owned()).collect(),
            kind_ix: Kind::ALL.iter().position(|k| *k == self.kind).unwrap_or(0),
            choices: Vec::new(),
            action: if active { "Disconnect" } else { "Connect" }.into(),
            busy: active,
            icon: if active { "circle-stop" } else { "plug" },
        }
    }

    pub(crate) fn tab_subtabs(&self) -> Vec<SubTab> {
        let mut t = Vec::new();
        if self.kind.can_send() {
            let mut m = SubTab::new("message", "Message");
            m.badge = (!self.saved.is_empty()).then(|| self.saved.len().to_string());
            t.push(m);
        }
        t.push(SubTab::new("headers", "Headers"));
        t.push(SubTab::new("auth", "Authorization"));
        t.push(SubTab::new("connection", "Connection"));
        t.push(SubTab::new("expect", "Expect"));
        t
    }

    pub(crate) fn tab_panel(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.vh = window.viewport_size().height.into();
        let (key, els) = match id {
            "message" => (
                "rt-p-message",
                vec![
                    self.compose_panel(cx).into_any_element(),
                    self.status_line(cx),
                    self.saved_panel(cx).into_any_element(),
                ],
            ),
            "headers" => (
                "rt-p-headers",
                vec![self.headers_field(cx).into_any_element()],
            ),
            "auth" => return None,
            "connection" => (
                "rt-p-connection",
                vec![self.options_panel(cx).into_any_element()],
            ),
            "expect" => (
                "rt-p-expect",
                vec![self.expect_panel(cx).into_any_element()],
            ),
            _ => return None,
        };
        Some(page(key, els))
    }

    fn status_line(&self, cx: &App) -> AnyElement {
        let p = crate::theme::pal(cx);
        gpui::div()
            .text_size(crate::theme::s(crate::theme::font::S))
            .text_color(p.c(p.err))
            .children(self.status.clone())
            .into_any_element()
    }

    pub(crate) fn tab_resp_tabs(&self) -> Vec<&'static str> {
        vec!["Messages"]
    }

    pub(crate) fn tab_response(&mut self, _ix: usize, _cx: &mut Context<Self>) -> AnyElement {
        self.log.clone().into_any_element()
    }

    pub(crate) fn script_snapshot(&self, cx: &App) -> Option<(u64, serde_json::Value, String)> {
        crate::panels::protocols::model::received_snapshot(self.log.read(cx).log())
    }

    pub(crate) fn tab_status(&self, cx: &App) -> Status {
        Status {
            text: self.state.label(),
            tone: tone_of(&self.state),
            stats: vec![("Messages", self.log.read(cx).log().len().to_string())],
        }
    }

    pub(crate) fn tab_primary(&mut self, cx: &mut Context<Self>) {
        if self.state.active() {
            self.disconnect(cx);
        } else {
            self.connect(cx);
        }
    }

    pub(crate) fn tab_stop(&mut self, cx: &mut Context<Self>) {
        self.disconnect(cx);
    }

    pub(crate) fn tab_close(&mut self, cx: &mut Context<Self>) {
        self.disconnect(cx);
    }

    pub(crate) fn tab_choose(&mut self, ix: usize, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(k) = Kind::ALL.get(ix) {
            self.set_kind(*k, cx);
        }
    }

    pub(crate) fn tab_watch(&self) -> Watch {
        Watch {
            inputs: vec![
                self.url.clone(),
                self.headers.clone(),
                self.token.clone(),
                self.password.clone(),
                self.namespace.clone(),
                self.subprotocols.clone(),
                self.init_payload.clone(),
                self.extra.clone(),
            ],
            editors: vec![self.body.clone()],
        }
    }
}
