//! A Kafka item hosted in an editor tab.

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, Window, div};

use super::{KafkaView, Then};
use crate::panels::protocols::form;
use crate::panels::protocols::model::{ConnState, Dir, Primary, kafka_primary};
use crate::panels::protocols::tab::{Bar, Status, SubTab, Tone, Watch, page, tone_of};
use crate::panels::response::happened::{self, Kind};
use crate::theme::s;

impl KafkaView {
    /// The primary action on the active sub-tab.
    fn primary_action(&self) -> Primary {
        kafka_primary(
            self.sub,
            self.consuming,
            self.state == ConnState::Connecting,
        )
    }

    pub(crate) fn tab_bar(&self, cx: &App) -> Bar {
        let action = self.primary_action();
        Bar {
            badge: "KAFKA".into(),
            target: Some(self.topic.clone()),
            placeholder: "topic",
            target_text: form::text(&self.topic, cx),
            kinds: Vec::new(),
            kind_ix: 0,
            choices: Vec::new(),
            action: action.label().into(),
            busy: action.busy(),
            icon: action.icon(),
        }
    }

    /// A problem to show under the request bar.
    pub(crate) fn notice(&self) -> Option<String> {
        self.status.clone()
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
        vec!["Produced", "Consumed", "Timeline"]
    }

    pub(crate) fn tab_response(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        if ix == 2 {
            self.happened_view(cx)
        } else if ix == 1 {
            self.log.clone().into_any_element()
        } else {
            self.produced.clone().into_any_element()
        }
    }

    /// Everything produced and seen on one clock.
    fn happened_view(&mut self, cx: &App) -> AnyElement {
        let key = [
            self.produced.read(cx).log().rev(),
            self.log.read(cx).log().rev(),
        ];
        let (produced, seen) = (self.produced.clone(), self.log.clone());
        let (origin, events) = self.happened.get(&key, || {
            let mut timed = happened::from_lines(
                Kind::Kafka,
                "produced",
                "seen",
                produced.read(cx).log().iter(),
            );
            timed.extend(happened::from_lines(
                Kind::Kafka,
                "produced",
                "seen",
                seen.read(cx).log().iter(),
            ));
            happened::merge(timed)
        });
        div()
            .id("kafka-happened")
            .size_full()
            .overflow_y_scroll()
            .child(happened::view(
                &events,
                origin,
                crate::panels::host::tz_offset_min(),
                crate::theme::pal(cx),
            ))
            .into_any_element()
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
        let (produced, consumed) = (self.produced.read(cx).log(), self.log.read(cx).log());
        let errors = produced.count(Dir::Error) + consumed.count(Dir::Error);
        let mut stats = vec![
            ("Produced", produced.count(Dir::Sent).to_string()),
            ("Consumed", consumed.count(Dir::Received).to_string()),
        ];
        if errors > 0 {
            stats.push(("Errors", errors.to_string()));
        }
        Status { text, tone, stats }
    }

    /// The primary action of the active sub-tab: Produce on Message,
    /// Consume / Stop on Consume, Refresh on Topics, Load groups on Groups,
    /// Connect on Connection. Connects first when needed.
    pub(crate) fn tab_primary(&mut self, cx: &mut Context<Self>) {
        match self.primary_action() {
            Primary::Stop => self.stop_consume(cx),
            Primary::Connecting => {}
            Primary::Consume => self.with_client(Then::Consume, cx),
            Primary::LoadGroups => self.with_client(Then::Groups, cx),
            Primary::Refresh | Primary::Connect => {
                self.client = None;
                self.connect(cx);
            }
            _ => self.with_client(Then::Produce, cx),
        }
    }

    pub(crate) fn tab_stop(&mut self, cx: &mut Context<Self>) {
        self.then = None;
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
