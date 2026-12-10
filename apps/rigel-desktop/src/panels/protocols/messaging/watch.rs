//! Testing helpers on the Messaging tab: "Watch from now" (listen while you send), the
//! Redis key view with TTLs, the before/after key diff around a send, and the merged
//! "What happened" list.

use std::time::Duration;

use gpui::prelude::*;
use gpui::{AnyElement, Context, div};

use super::model::Source;
use super::{MessagingView, keys, session};
use crate::exec::runtime;
use crate::panels::protocols::form::{self, boxed, field, toggle};
use crate::panels::protocols::model::{Dir, Line};
use crate::panels::response::happened::{self, Kind};
use crate::theme::{font, pal, radius, s};

/// How long the listener gets to attach before the message goes out.
const WATCH_LEAD: Duration = Duration::from_millis(700);
/// How long the app under test gets to react before the keys are read again.
const SETTLE: Duration = Duration::from_millis(400);

/// What the send job returns: the publish result and, when keys were watched, their diff.
pub(super) type Around = (
    Result<String, String>,
    Option<Result<Vec<keys::Change>, String>>,
);

impl MessagingView {
    /// True when a send can listen at the same time (a live source with a target).
    pub(super) fn can_watch(&self) -> bool {
        self.source.can_subscribe() && !self.source.receives_on_demand()
    }

    /// The watch controls under the Message form: the toggle and, for Redis, the keys.
    pub(super) fn watch_controls(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let mut col = div().flex().flex_col().gap(s(10.));
        if self.can_watch() {
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(12.))
                    .child(toggle(
                        "msg-watch",
                        "Watch from now",
                        self.watch,
                        p,
                        cx,
                        |t: &mut Self, cx| {
                            t.watch = !t.watch;
                            cx.notify();
                        },
                    ))
                    .child(
                        div()
                            .text_size(s(font::S))
                            .text_color(p.c(p.faint))
                            .child("Listens on the Subscribe tab target while you send."),
                    ),
            );
        }
        if self.source == Source::Redis {
            col = col.child(field(
                "Watch keys",
                boxed(&self.watch_keys, p),
                p,
            ))
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.faint))
                    .child("Keys or patterns. Read before and after each publish; changes show in Key changes."),
            );
        }
        col
    }

    /// Start the listener for a watched send. `false` when it cannot start (the reason is
    /// in the status line) and the send should wait.
    pub(super) fn begin_watch(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.watch || !self.can_watch() || self.subscribing {
            return true;
        }
        if form::text(&self.sub, cx).trim().is_empty() {
            self.status =
                Some("Watch from now needs a target. Set Listen on in the Subscribe tab.".into());
            cx.notify();
            return false;
        }
        self.start(cx);
        self.subscribing
    }

    /// The job of one send: read the watched keys, wait for the listener, publish, wait a
    /// moment for the app to react, read the keys again.
    pub(super) fn send_job(
        &self,
        f: super::model::Form,
        patterns: Vec<String>,
        lead: bool,
    ) -> tokio::task::JoinHandle<Around> {
        // Some cloud clients' futures are not `Send`: run the whole job on its own thread.
        runtime().spawn_blocking(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => return (Err(e.to_string()), None),
            };
            rt.block_on(async move {
                let before = if patterns.is_empty() {
                    None
                } else {
                    Some(keys::snapshot(f.clone(), patterns.clone()).await)
                };
                if lead {
                    tokio::time::sleep(WATCH_LEAD).await;
                }
                let sent = session::publish(f.clone()).await;
                let diff = match before {
                    None => None,
                    Some(Err(e)) => Some(Err(e)),
                    Some(Ok(b)) => {
                        tokio::time::sleep(SETTLE).await;
                        Some(
                            keys::snapshot(f, patterns)
                                .await
                                .map(|a| keys::diff(&b, &a)),
                        )
                    }
                };
                (sent, diff)
            })
        })
    }

    /// The keys named in Watch keys (Redis only).
    pub(super) fn watched_patterns(&self, cx: &gpui::App) -> Vec<String> {
        if self.source == Source::Redis {
            keys::split_patterns(&form::text(&self.watch_keys, cx))
        } else {
            Vec::new()
        }
    }

    /// Show the diff of one send in Key changes.
    pub(super) fn show_changes(
        &mut self,
        r: Result<Vec<keys::Change>, String>,
        cx: &mut Context<Self>,
    ) {
        let lines: Vec<Line> = match r {
            Ok(ch) if ch.is_empty() => vec![Line::info("No change in the watched keys")],
            Ok(ch) => keys::change_lines(&ch)
                .into_iter()
                .map(|(title, body)| Line::new(Dir::Received, title, body))
                .collect(),
            Err(e) => vec![Line::error(format!("Could not read the watched keys: {e}"))],
        };
        self.changes.update(cx, |l, cx| l.push_all(lines, cx));
        self.resp_goto = Some("Key changes");
    }

    /// Read the watched keys now (the Keys tab).
    pub fn read_keys(&mut self, cx: &mut Context<Self>) {
        if self.reading_keys || !self.tls_allowed(cx) {
            return;
        }
        let patterns = keys::split_patterns(&form::text(&self.watch_keys, cx));
        if patterns.is_empty() {
            self.key_note = Some("Type a key or a pattern like cart:* first.".into());
            cx.notify();
            return;
        }
        let Some(f) = self.conn_form(cx) else {
            return;
        };
        self.arm_secrets(&f, cx);
        if !self.check_vars(&f, cx) {
            return;
        }
        self.status = None;
        self.reading_keys = true;
        self.key_note = Some("Reading…".into());
        let job = runtime().spawn(keys::snapshot(f, patterns));
        cx.spawn(async move |this, cx| {
            let r = job.await.unwrap_or_else(|e| Err(e.to_string()));
            this.update(cx, |t, cx| {
                t.reading_keys = false;
                match r {
                    Ok(rows) => {
                        t.key_note = Some(match rows.len() {
                            0 => "No matching keys.".to_owned(),
                            n if n >= keys::MAX_KEYS => {
                                format!("Showing the first {n} keys. Narrow the pattern.")
                            }
                            n => format!("{n} key(s)"),
                        });
                        t.key_rows = rows;
                    }
                    Err(e) => {
                        t.key_rows.clear();
                        t.key_note = Some(format!("Could not read keys: {e}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// The Keys tab: keys or patterns, then a typed read-only list with TTLs.
    pub(super) fn keys_tab(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let head = |text: &'static str, w: Option<f32>| {
            let d = div().text_color(p.c(p.faint)).child(text);
            match w {
                Some(w) => d.w(s(w)).flex_none(),
                None => d.flex_1().min_w_0(),
            }
        };
        let rows = self.key_rows.iter().map(|k| {
            div()
                .flex()
                .items_center()
                .gap(s(12.))
                .h(s(26.))
                .px(s(10.))
                .rounded(s(radius::S))
                .font_family(font::MONO)
                .text_size(s(font::S))
                .child(
                    div()
                        .w(s(180.))
                        .flex_none()
                        .truncate()
                        .text_color(p.c(p.text))
                        .child(k.key.clone()),
                )
                .child(
                    div()
                        .w(s(60.))
                        .flex_none()
                        .text_color(p.c(p.violet))
                        .child(k.kind.name().to_owned()),
                )
                .child(
                    div()
                        .w(s(80.))
                        .flex_none()
                        .text_color(p.c(p.muted))
                        .child(k.ttl.text()),
                )
                .child(
                    div()
                        .w(s(50.))
                        .flex_none()
                        .text_color(p.c(p.muted))
                        .child(k.size.to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(p.c(p.muted))
                        .child(k.value.clone()),
                )
        });
        div()
            .flex()
            .flex_col()
            .gap(s(10.))
            .child(field("Keys or patterns", boxed(&self.watch_keys, p), p))
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.faint))
                    .child("Read only. Separate keys with commas. * and ? match many keys."),
            )
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(if self.reading_keys { p.warn } else { p.muted }))
                    .child(self.key_note.clone().unwrap_or_default()),
            )
            .when(!self.key_rows.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex()
                                .gap(s(12.))
                                .h(s(22.))
                                .px(s(10.))
                                .text_size(s(font::XS))
                                .child(head("Key", Some(180.)))
                                .child(head("Type", Some(60.)))
                                .child(head("Expires in", Some(80.)))
                                .child(head("Size", Some(50.)))
                                .child(head("Value", None)),
                        )
                        .children(rows),
                )
            })
    }

    /// The merged "What happened" list of this tab.
    pub(super) fn happened_view(&self, cx: &gpui::App) -> AnyElement {
        let p = pal(cx);
        let kind = match self.source {
            Source::Redis => Kind::Redis,
            _ => Kind::Other,
        };
        let mut timed = happened::from_lines(
            kind,
            "published",
            "received",
            self.sent.read(cx).log().iter(),
        );
        timed.extend(happened::from_lines(
            kind,
            "published",
            "received",
            self.log.read(cx).log().iter(),
        ));
        timed.extend(happened::from_lines(
            Kind::Redis,
            "",
            "",
            self.changes.read(cx).log().iter(),
        ));
        let (origin, events) = happened::merge(timed);
        div()
            .id("msg-happened")
            .size_full()
            .overflow_y_scroll()
            .child(happened::view(
                &events,
                origin,
                crate::panels::host::tz_offset_min(),
                p,
            ))
            .into_any_element()
    }
}
