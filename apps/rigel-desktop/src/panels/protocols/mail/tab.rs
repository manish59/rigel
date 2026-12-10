//! An Email item hosted in an editor tab.

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, Window};

use super::MailView;
use crate::panels::protocols::form;
use crate::panels::protocols::tab::{Bar, Status, SubTab, Tone, Watch, page};

impl MailView {
    pub(crate) fn tab_bar(&self, cx: &App) -> Bar {
        Bar {
            badge: "MAIL".into(),
            target: Some(self.to.clone()),
            placeholder: "to: qa@example.test, support@{{domain}}",
            target_text: form::text(&self.to, cx),
            kinds: Vec::new(),
            kind_ix: 0,
            choices: Vec::new(),
            action: if self.sending { "Sending…" } else { "Send" }.into(),
            busy: false,
            icon: if self.sending {
                "loader-circle"
            } else {
                "send"
            },
        }
    }

    /// A problem to show under the request bar.
    pub(crate) fn notice(&self) -> Option<String> {
        self.status.clone()
    }

    pub(crate) fn tab_subtabs(&self) -> Vec<SubTab> {
        vec![
            SubTab::new("message", "Message"),
            SubTab::new("connection", "Connection"),
        ]
    }

    pub(crate) fn tab_panel(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.vh = window.viewport_size().height.into();
        let (key, el) = match id {
            "message" => ("mail-p-message", self.message_tab(cx)),
            "connection" => ("mail-p-connection", self.connection_tab(cx)),
            _ => return None,
        };
        Some(page(key, [el.into_any_element()]))
    }

    pub(crate) fn tab_resp_tabs(&self) -> Vec<&'static str> {
        vec!["Sent"]
    }

    pub(crate) fn tab_response(&mut self, _ix: usize, _cx: &mut Context<Self>) -> AnyElement {
        self.sent.clone().into_any_element()
    }

    pub(crate) fn tab_status(&self, _cx: &App) -> Status {
        let (text, tone) = self
            .outcome
            .clone()
            .unwrap_or_else(|| ("Ready".to_owned(), Tone::Faint));
        Status {
            text,
            tone,
            stats: Vec::new(),
        }
    }

    pub(crate) fn script_snapshot(&self, _cx: &App) -> Option<(u64, serde_json::Value, String)> {
        self.last.clone()
    }

    /// The primary action: Send.
    pub(crate) fn tab_primary(&mut self, cx: &mut Context<Self>) {
        self.send(cx);
    }

    pub(crate) fn tab_stop(&mut self, _cx: &mut Context<Self>) {}

    pub(crate) fn tab_close(&mut self, _cx: &mut Context<Self>) {}

    pub(crate) fn tab_watch(&self) -> Watch {
        Watch {
            inputs: vec![
                self.to.clone(),
                self.cc.clone(),
                self.bcc.clone(),
                self.from.clone(),
                self.subject.clone(),
                self.headers.clone(),
                self.attachments.clone(),
                self.connection.clone(),
            ],
            editors: vec![self.body.clone()],
        }
    }
}
