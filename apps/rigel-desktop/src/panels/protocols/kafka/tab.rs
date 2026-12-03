//! A Kafka item hosted in an editor tab.

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, Window, div};

use super::KafkaView;
use crate::panels::protocols::form;
use crate::panels::protocols::model::ConnState;
use crate::panels::protocols::tab::{Bar, Status, SubTab, Tone, Watch, page, tone_of};
use crate::theme::s;

impl KafkaView {
    pub(crate) fn tab_bar(&self, cx: &App) -> Bar {
        let connecting = self.state == ConnState::Connecting;
        let action = if self.consuming {
            "Stop"
        } else if connecting {
            "Connecting…"
        } else {
            "Produce"
        };
        Bar {
            badge: "KAFKA".into(),
            target: Some(self.topic.clone()),
            placeholder: "topic",
            target_text: form::text(&self.topic, cx),
            kinds: Vec::new(),
            kind_ix: 0,
            choices: Vec::new(),
            action: action.into(),
            busy: self.consuming,
            icon: if self.consuming {
                "circle-stop"
            } else {
                "send"
            },
        }
    }

    pub(crate) fn tab_subtabs(&self) -> Vec<SubTab> {
        vec![
            SubTab::new("message", "Message"),
            SubTab::new("consume", "Consume"),
            SubTab::new("connection", "Connection"),
            SubTab::new("topics", "Topics"),
            SubTab::new("groups", "Groups"),
        ]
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
            "message" => (
                "kafka-p-message",
                vec![self.produce_form(cx).into_any_element()],
            ),
            "consume" => (
                "kafka-p-consume",
                vec![self.consume_panel(cx).into_any_element()],
            ),
            "connection" => (
                "kafka-p-connection",
                vec![self.conn_bar(cx).into_any_element()],
            ),
            "topics" => {
                let list = self.topics_list(cx);
                let info = self.topics_tab(cx);
                (
                    "kafka-p-topics",
                    vec![
                        div()
                            .flex()
                            .gap(s(12.))
                            .child(list)
                            .child(div().flex_1().min_w_0().child(info))
                            .into_any_element(),
                    ],
                )
            }
            "groups" => (
                "kafka-p-groups",
                vec![self.groups_tab(cx).into_any_element()],
            ),
            _ => return None,
        };
        Some(page(key, els))
    }

    pub(crate) fn tab_resp_tabs(&self) -> Vec<&'static str> {
        vec!["Produced", "Consumed"]
    }

    pub(crate) fn tab_response(&mut self, ix: usize, _cx: &mut Context<Self>) -> AnyElement {
        if ix == 1 {
            self.log.clone().into_any_element()
        } else {
            self.produced.clone().into_any_element()
        }
    }

    pub(crate) fn script_snapshot(&self, cx: &App) -> Option<(u64, serde_json::Value, String)> {
        crate::panels::protocols::model::received_snapshot(self.log.read(cx).log())
    }

    pub(crate) fn tab_status(&self, cx: &App) -> Status {
        let (text, tone) = if self.consuming {
            ("Consuming".to_owned(), Tone::Warn)
        } else {
            (self.state.label(), tone_of(&self.state))
        };
        Status {
            text,
            tone,
            stats: vec![
                ("Produced", self.produced.read(cx).log().len().to_string()),
                ("Consumed", self.log.read(cx).log().len().to_string()),
            ],
        }
    }

    /// Produce (connecting first when needed), or stop a running consume.
    pub(crate) fn tab_primary(&mut self, cx: &mut Context<Self>) {
        if self.consuming {
            self.stop_consume(cx);
        } else if self.client.is_none() {
            self.then_produce = true;
            self.connect(cx);
        } else if self.state != ConnState::Connecting {
            self.produce(cx);
        }
    }

    pub(crate) fn tab_stop(&mut self, cx: &mut Context<Self>) {
        self.then_produce = false;
        if self.consuming {
            self.stop_consume(cx);
        }
    }

    pub(crate) fn tab_close(&mut self, cx: &mut Context<Self>) {
        self.tab_stop(cx);
        self.client = None;
    }

    pub(crate) fn tab_watch(&self) -> Watch {
        Watch {
            inputs: vec![
                self.topic.clone(),
                self.p_key.clone(),
                self.p_headers.clone(),
                self.brokers.clone(),
            ],
            editors: vec![self.p_value.clone()],
        }
    }
}
