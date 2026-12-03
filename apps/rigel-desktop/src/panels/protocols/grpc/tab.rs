//! A gRPC item hosted in an editor tab.

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, Window, div};

use super::GrpcView;
use crate::panels::protocols::form::{self, boxed, button, field, heading, payload_box};
use crate::panels::protocols::tab::{Bar, Status, SubTab, Tone, Watch, page};
use crate::theme::{font, pal, s};

impl GrpcView {
    pub(crate) fn tab_bar(&self, cx: &App) -> Bar {
        Bar {
            badge: "gRPC".into(),
            target: Some(self.addr.clone()),
            placeholder: "localhost:50051",
            target_text: form::text(&self.addr, cx),
            kinds: Vec::new(),
            kind_ix: 0,
            choices: Vec::new(),
            action: if self.calling {
                "Cancel"
            } else if self.loading {
                "Loading…"
            } else {
                "Invoke"
            }
            .into(),
            busy: self.calling,
            icon: if self.calling { "circle-stop" } else { "play" },
        }
    }

    pub(crate) fn tab_subtabs(&self) -> Vec<SubTab> {
        vec![
            SubTab::new("message", "Message"),
            SubTab::new("metadata", "Metadata"),
            SubTab::new("auth", "Authorization"),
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
        let p = pal(cx);
        let (key, els) = match id {
            "message" => {
                let sel = self.selected.and_then(|i| self.items.get(i));
                let types = sel
                    .map(|i| format!("{}  →  {}", i.input, i.output))
                    .unwrap_or_default();
                let request = div()
                    .flex()
                    .flex_col()
                    .gap(s(6.))
                    .child(heading("Request", p))
                    .child(
                        div()
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(types),
                    )
                    .child(payload_box(
                        "grpc-request",
                        &self.request,
                        self.payload_h,
                        self.vh,
                        p,
                        cx,
                        |v: &mut Self, h| v.payload_h = h,
                    ))
                    .child(div().flex().child(
                        button("grpc-fill", "Fill example", false, p).on_click(cx.listener(
                            |this, _, _, cx| {
                                if let Some(ix) = this.selected {
                                    this.select(ix, cx);
                                }
                            },
                        )),
                    ))
                    .children(self.status.clone().map(|t| {
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.muted))
                            .child(t)
                    }));
                (
                    "grpc-p-message",
                    vec![
                        self.methods_panel(cx).into_any_element(),
                        request.into_any_element(),
                    ],
                )
            }
            "metadata" => (
                "grpc-p-metadata",
                vec![
                    field("Metadata", boxed(&self.metadata, p), p).into_any_element(),
                    div()
                        .w(s(120.))
                        .child(field("Timeout s", boxed(&self.timeout, p), p))
                        .into_any_element(),
                ],
            ),
            "connection" => (
                "grpc-p-connection",
                vec![self.schema_panel(cx).into_any_element()],
            ),
            _ => return None,
        };
        Some(page(key, els))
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
        let (text, tone) = if self.calling {
            ("Calling".to_owned(), Tone::Warn)
        } else if self.loading {
            ("Loading schema".to_owned(), Tone::Warn)
        } else if self.loaded.is_some() {
            ("Schema loaded".to_owned(), Tone::Ok)
        } else {
            ("No schema".to_owned(), Tone::Faint)
        };
        Status {
            text,
            tone,
            stats: vec![
                ("Methods", self.items.len().to_string()),
                ("Messages", self.log.read(cx).log().len().to_string()),
            ],
        }
    }

    /// Invoke: load the schema first when needed, then call the method.
    pub(crate) fn tab_primary(&mut self, cx: &mut Context<Self>) {
        if self.calling {
            self.cancel(cx);
        } else if self.loaded.is_some() && self.selected.is_some() {
            self.call(cx);
        } else if self.loaded.is_some() {
            self.status = Some("Pick a method in the Message tab".into());
            cx.notify();
        } else if !self.loading {
            self.auto_call = true;
            self.load_schema(cx);
        }
    }

    pub(crate) fn tab_stop(&mut self, cx: &mut Context<Self>) {
        self.auto_call = false;
        self.cancel(cx);
    }

    pub(crate) fn tab_close(&mut self, cx: &mut Context<Self>) {
        self.tab_stop(cx);
    }

    pub(crate) fn tab_watch(&self) -> Watch {
        Watch {
            inputs: vec![
                self.addr.clone(),
                self.ca.clone(),
                self.cert.clone(),
                self.key.clone(),
                self.domain.clone(),
                self.protos.clone(),
                self.includes.clone(),
                self.metadata.clone(),
                self.timeout.clone(),
            ],
            editors: vec![self.request.clone()],
        }
    }
}
