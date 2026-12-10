//! Testing helpers on the Messaging tab: "Watch from now" (listen while you send), the
//! Redis key view with TTLs, the before/after key diff around a send, and the merged
//! "What happened" list.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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

/// Longest a send waits for a just-started listener to be connected.
const WATCH_WAIT: Duration = Duration::from_secs(5);
/// How long the app under test gets to react before the keys are read again.
const SETTLE: Duration = Duration::from_millis(400);

/// What the send job returns: the publish result and, when keys were watched, their diff.
pub(super) type Around = (Result<String, String>, Option<Result<keys::Diff, String>>);

/// What "Watch from now" did before a send.
pub(super) enum Watching {
    /// The toggle is off, or the source cannot listen.
    Off,
    /// A listener was already running: send at once.
    Running,
    /// A listener was just started: send when this flag turns true (or after a timeout).
    Started(Arc<AtomicBool>),
    /// The listener could not start; the reason is in the status line.
    Refused,
}

/// Wait until `ready` is true, at most `limit`. `true` when it became ready in time.
pub(super) async fn wait_ready(ready: &AtomicBool, limit: Duration) -> bool {
    let end = tokio::time::Instant::now() + limit;
    while !ready.load(Ordering::Acquire) {
        if tokio::time::Instant::now() >= end {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    true
}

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
            col =
                col.child(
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
                        .child(div().text_size(s(font::S)).text_color(p.c(p.faint)).child(
                            format!(
                                "Listens on the {} tab target while you send.",
                                self.source.read_tab_name()
                            ),
                        )),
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

    /// Start the listener for a watched send, unless one is already running.
    pub(super) fn begin_watch(&mut self, cx: &mut Context<Self>) -> Watching {
        if !self.watch || !self.can_watch() {
            return Watching::Off;
        }
        if self.subscribing {
            return Watching::Running;
        }
        if form::text(&self.sub, cx).trim().is_empty() {
            self.status = Some(format!(
                "Watch from now needs a target. Set Listen on in the {} tab.",
                self.source.read_tab_name()
            ));
            cx.notify();
            return Watching::Refused;
        }
        self.start(cx);
        if self.subscribing {
            Watching::Started(self.watch_ready.clone())
        } else {
            Watching::Refused
        }
    }

    /// The job of one send: read the watched keys, wait for a just-started listener to be
    /// connected, publish, wait a moment for the app to react, read the keys again.
    pub(super) fn send_job(
        &self,
        f: super::model::Form,
        patterns: Vec<String>,
        ready: Option<Arc<AtomicBool>>,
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
                if let Some(r) = ready {
                    wait_ready(&r, WATCH_WAIT).await;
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
                                .map(|a| keys::diff_snapshots(&b, &a)),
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
    pub(super) fn show_changes(&mut self, r: Result<keys::Diff, String>, cx: &mut Context<Self>) {
        let lines: Vec<Line> = match r {
            Ok(d) => {
                let mut v: Vec<Line> = if d.changes.is_empty() {
                    vec![Line::info("No change in the watched keys")]
                } else {
                    keys::change_lines(&d.changes)
                        .into_iter()
                        .map(|(title, body)| Line::new(Dir::Received, title, body))
                        .collect()
                };
                if d.partial {
                    v.push(Line::info(
                        "More keys matched than were read, so added and removed keys are not listed. Narrow the pattern.",
                    ));
                }
                v
            }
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
                    Ok(snap) => {
                        t.key_note = Some(keys::snapshot_note(&snap));
                        t.key_rows = snap.keys;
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

    /// The merged "What happened" list of this tab, rebuilt only when a log changed.
    pub(super) fn happened_view(&mut self, cx: &gpui::App) -> AnyElement {
        let p = pal(cx);
        let kind = match self.source {
            Source::Redis => Kind::Redis,
            _ => Kind::Other,
        };
        let key = [
            self.sent.read(cx).log().rev(),
            self.log.read(cx).log().rev(),
            self.changes.read(cx).log().rev(),
        ];
        let (sent, seen, changes) = (self.sent.clone(), self.log.clone(), self.changes.clone());
        let (origin, events) = self.happened.get(&key, || {
            let mut timed =
                happened::from_lines(kind, "published", "received", sent.read(cx).log().iter());
            timed.extend(happened::from_lines(
                kind,
                "published",
                "received",
                seen.read(cx).log().iter(),
            ));
            timed.extend(happened::from_lines(
                Kind::Redis,
                "",
                "",
                changes.read(cx).log().iter(),
            ));
            happened::merge(timed)
        });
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_listener_that_connects_in_time_releases_the_send() {
        let flag = Arc::new(AtomicBool::new(false));
        let f2 = flag.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            f2.store(true, Ordering::Release);
        });
        assert!(wait_ready(&flag, Duration::from_secs(2)).await);
        // Already connected: no wait at all.
        assert!(wait_ready(&flag, Duration::ZERO).await);
    }

    #[tokio::test]
    async fn a_listener_that_never_connects_does_not_hold_the_send_forever() {
        let flag = AtomicBool::new(false);
        let t = std::time::Instant::now();
        assert!(!wait_ready(&flag, Duration::from_millis(60)).await);
        assert!(t.elapsed() < Duration::from_secs(2));
    }
}
