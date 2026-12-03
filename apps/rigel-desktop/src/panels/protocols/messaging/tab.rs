//! A message item (Redis, MQTT, AMQP, NATS, SQS, ...) hosted in an editor tab.

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, Window};

use super::model::Source;
use super::{MessagingView, Tab};
use crate::panels::protocols::bind;
use crate::panels::protocols::form;
use crate::panels::protocols::tab::{Bar, Status, SubTab, Watch, page, tone_of};

impl MessagingView {
    pub(crate) fn tab_bar(&self, cx: &App) -> Bar {
        Bar {
            badge: crate::proto_tab::scheme_badge(bind::scheme(self.source)),
            target: Some(self.target.clone()),
            placeholder: self.source.labels().target,
            target_text: form::text(&self.target, cx),
            kinds: Source::ALL.iter().map(|s| s.name().to_owned()).collect(),
            kind_ix: Source::ALL
                .iter()
                .position(|s| *s == self.source)
                .unwrap_or(0),
            choices: Vec::new(),
            action: if self.subscribing { "Stop" } else { "Publish" }.into(),
            busy: self.subscribing,
            icon: if self.subscribing {
                "circle-stop"
            } else {
                "send"
            },
        }
    }

    pub(crate) fn tab_subtabs(&self) -> Vec<SubTab> {
        let mut t = vec![SubTab::new("message", "Message")];
        if self.source.can_subscribe() {
            t.push(SubTab::new("subscribe", "Wait / Subscribe"));
        }
        t.push(SubTab::new("connection", "Connection"));
        if self.source == Source::Redis {
            t.push(SubTab::new("console", "Console"));
        }
        t
    }

    pub(crate) fn tab_panel(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.vh = window.viewport_size().height.into();
        self.hosted = true;
        let (key, els) = match id {
            "message" => {
                self.tab = Tab::Publish;
                (
                    "msg-p-message",
                    vec![self.publish_tab(cx).into_any_element()],
                )
            }
            "subscribe" => {
                self.tab = Tab::Subscribe;
                (
                    "msg-p-subscribe",
                    vec![self.subscribe_tab(cx).into_any_element()],
                )
            }
            "connection" => (
                "msg-p-connection",
                vec![self.conn_fields(cx).into_any_element()],
            ),
            "console" => {
                self.tab = Tab::Console;
                (
                    "msg-p-console",
                    vec![self.console_tab(cx).into_any_element()],
                )
            }
            _ => return None,
        };
        Some(page(key, els))
    }

    pub(crate) fn tab_resp_tabs(&self) -> Vec<&'static str> {
        let mut t = vec!["Sent"];
        if self.source.can_subscribe() {
            t.push("Received");
        }
        if self.source == Source::Redis {
            t.push("Console");
        }
        t
    }

    pub(crate) fn tab_response(&mut self, ix: usize, _cx: &mut Context<Self>) -> AnyElement {
        let names = self.tab_resp_tabs();
        match names.get(ix).copied() {
            Some("Received") => self.log.clone().into_any_element(),
            Some("Console") => self.out.clone().into_any_element(),
            _ => self.sent.clone().into_any_element(),
        }
    }

    pub(crate) fn script_snapshot(&self, cx: &App) -> Option<(u64, serde_json::Value, String)> {
        crate::panels::protocols::model::received_snapshot(self.log.read(cx).log())
    }

    pub(crate) fn tab_status(&self, cx: &App) -> Status {
        Status {
            text: self.state.label(),
            tone: tone_of(&self.state),
            stats: vec![
                ("Sent", self.sent.read(cx).log().len().to_string()),
                ("Received", self.log.read(cx).log().len().to_string()),
            ],
        }
    }

    pub(crate) fn tab_primary(&mut self, cx: &mut Context<Self>) {
        if self.subscribing {
            self.stop(cx);
        } else {
            self.publish(cx);
        }
    }

    pub(crate) fn tab_stop(&mut self, cx: &mut Context<Self>) {
        self.stop(cx);
    }

    pub(crate) fn tab_close(&mut self, cx: &mut Context<Self>) {
        self.stop(cx);
    }

    pub(crate) fn tab_choose(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(s) = Source::ALL.get(ix) {
            self.set_source(*s, window, cx);
        }
    }

    pub(crate) fn tab_watch(&self) -> Watch {
        Watch {
            inputs: vec![
                self.addr.clone(),
                self.user.clone(),
                self.secret.clone(),
                self.extra.clone(),
                self.target.clone(),
                self.sub.clone(),
                self.headers.clone(),
            ],
            editors: vec![self.payload.clone()],
        }
    }
}
