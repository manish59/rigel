//! A message item (Redis, MQTT, AMQP, NATS, SQS, ...) hosted in an editor tab.

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, Window};

use super::model::Source;
use super::{MessagingView, Tab};
use crate::panels::protocols::bind;
use crate::panels::protocols::form;
use crate::panels::protocols::model::{ConnState, Dir, Primary, messaging_primary};
use crate::panels::protocols::tab::{Bar, Status, SubTab, Tone, Watch, page, tone_of};

impl MessagingView {
    /// The primary action on the active sub-tab.
    fn primary_action(&self) -> Primary {
        let on_demand = self.source.receives_on_demand();
        let busy = if on_demand {
            self.receiving
        } else {
            self.subscribing
        };
        messaging_primary(self.sub_tab, busy, on_demand)
    }

    pub(crate) fn tab_bar(&self, cx: &App) -> Bar {
        let action = self.primary_action();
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
            action: action.label().into(),
            busy: action.busy(),
            icon: action.icon(),
        }
    }

    pub(crate) fn tab_subtabs(&self) -> Vec<SubTab> {
        let mut t = vec![SubTab::new("message", "Message")];
        if self.source.can_subscribe() {
            t.push(SubTab::new("subscribe", self.source.read_tab_name()));
        }
        t.push(SubTab::new("connection", "Connection"));
        if self.source == Source::Redis {
            t.push(SubTab::new("keys", "Keys"));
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
            "keys" => ("msg-p-keys", vec![self.keys_tab(cx).into_any_element()]),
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
            t.push("Key changes");
            t.push("Console");
        }
        t.push("Timeline");
        t
    }

    pub(crate) fn tab_response(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let names = self.tab_resp_tabs();
        match names.get(ix).copied() {
            Some("Key changes") => self.changes.clone().into_any_element(),
            Some("Timeline") => self.happened_view(cx),
            Some("Received") => self.log.clone().into_any_element(),
            Some("Console") => self.out.clone().into_any_element(),
            _ => self.sent.clone().into_any_element(),
        }
    }

    pub(crate) fn script_snapshot(&self, cx: &App) -> Option<(u64, serde_json::Value, String)> {
        crate::panels::protocols::model::received_snapshot(self.log.read(cx).log())
    }

    pub(crate) fn tab_status(&self, cx: &App) -> Status {
        // A one-shot publish opens and closes its own connection: while not
        // listening, the pill shows how the last publish went.
        let (text, tone) = match (&self.state, self.outcome()) {
            _ if self.receiving => ("Receiving…".to_owned(), Tone::Warn),
            (ConnState::Connecting | ConnState::Connected, _) if self.subscribing => {
                if self.state == ConnState::Connected {
                    ("Listening".to_owned(), Tone::Ok)
                } else {
                    (self.state.label(), Tone::Warn)
                }
            }
            (ConnState::Failed(_), _) => (self.state.label(), tone_of(&self.state)),
            (_, Some((t, tone))) => (t.clone(), *tone),
            (ConnState::Idle, None) => ("Ready".to_owned(), Tone::Faint),
            (st, None) => (st.label(), tone_of(st)),
        };
        let (sent, recv) = (self.sent.read(cx).log(), self.log.read(cx).log());
        let errors = sent.count(Dir::Error) + recv.count(Dir::Error);
        let mut stats = vec![("Sent", sent.count(Dir::Sent).to_string())];
        if self.source.can_subscribe() {
            stats.push(("Received", recv.count(Dir::Received).to_string()));
        }
        if errors > 0 {
            stats.push(("Errors", errors.to_string()));
        }
        Status { text, tone, stats }
    }

    /// The primary action of the active sub-tab: Publish on Message,
    /// Subscribe / Stop on Wait / Subscribe, Run on the Redis console.
    pub(crate) fn tab_primary(&mut self, cx: &mut Context<Self>) {
        match self.primary_action() {
            Primary::Stop => self.stop(cx),
            Primary::Subscribe => self.start(cx),
            Primary::Receive => self.receive(cx),
            Primary::Connecting => {}
            Primary::Run => self.run_console(cx),
            Primary::ReadKeys => self.read_keys(cx),
            _ => self.publish(cx),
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
                self.watch_keys.clone(),
            ],
            editors: vec![self.payload.clone()],
        }
    }
}
