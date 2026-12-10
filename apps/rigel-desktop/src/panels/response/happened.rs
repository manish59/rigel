//! "What happened": one list of everything a send or a run did, in time order. HTTP
//! calls, Kafka messages produced or seen, Redis changes and the other script steps
//! (database, mail, webhook) share one clock, so a tester reads the cause and the effect
//! together.
//!
//! Only names, targets, durations and short outcomes are shown. Message bodies and
//! values stay in their own panes, and secrets were masked before they got here.

use gpui::prelude::*;
use gpui::{Div, div};
use rigel_engine::Step;

use crate::panels::protocols::model::{Dir, Line, clock_ms};
use crate::theme::{Palette, font, radius, s};
use crate::ui::empty_state;

/// Most rows the list draws (the newest are kept).
pub const MAX_ROWS: usize = 500;

/// What kind of thing an event was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// An HTTP call.
    Http,
    /// A Kafka message or call.
    Kafka,
    /// A Redis command, message or key change.
    Redis,
    /// A database query.
    Database,
    /// Mail, webhook or SMS capture.
    Capture,
    /// Anything else a script did (probes, other message sources).
    Other,
}

impl Kind {
    /// Short tag shown in the row.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Http => "HTTP",
            Kind::Kafka => "Kafka",
            Kind::Redis => "Redis",
            Kind::Database => "Database",
            Kind::Capture => "Capture",
            Kind::Other => "Other",
        }
    }
}

/// One thing that happened.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// Milliseconds after the first event.
    pub at_ms: u64,
    /// What kind of thing.
    pub kind: Kind,
    /// What it was (`POST /orders`, `produced orders`, `GET cart:1`).
    pub title: String,
    /// Result or detail (`201`, `3 rows`, `timed out`).
    pub detail: String,
    /// False when it failed.
    pub ok: bool,
    /// How long it took (0 for a point in time).
    pub ms: u64,
}

/// The HTTP call of a send, as the list needs it.
#[derive(Debug, Clone, Default)]
pub struct HttpCall {
    /// Method.
    pub method: String,
    /// URL as sent.
    pub url: String,
    /// Status code (`None` when the call failed).
    pub status: Option<u16>,
    /// Total time in milliseconds.
    pub ms: u64,
}

/// What a script step was about, from its kind and target text.
pub fn kind_of_step(st: &Step) -> Kind {
    let text = format!("{} {} {}", st.kind, st.name, st.target).to_ascii_lowercase();
    if text.contains("kafka") {
        Kind::Kafka
    } else if text.contains("redis") {
        Kind::Redis
    } else {
        match st.kind.as_str() {
            "db" => Kind::Database,
            "mail" | "webhook" | "sms" => Kind::Capture,
            _ => Kind::Other,
        }
    }
}

/// When the HTTP call started, in milliseconds from the start of the run. Scripts run one
/// after another around the call, so the call sits in the first gap between steps that is
/// as long as the call itself: steps before the gap are pre-request steps, steps after it
/// belong to the response. With no such gap it comes after every step.
pub fn http_offset(call_ms: u64, steps: &[Step]) -> u64 {
    let mut sorted: Vec<&Step> = steps.iter().collect();
    sorted.sort_by_key(|s| s.at_ms);
    let mut cursor = 0u64;
    for s in sorted {
        // One millisecond of slack: steps and the call are timed in whole milliseconds.
        if s.at_ms.saturating_add(1) >= cursor.saturating_add(call_ms) {
            return cursor;
        }
        cursor = cursor.max(s.at_ms.saturating_add(s.duration_ms));
    }
    cursor
}

/// The events of one send or run request: the HTTP call and the steps of its scripts, in
/// time order. Pre-request steps come before the call, response scripts after it.
pub fn from_send(call: Option<&HttpCall>, steps: &[Step]) -> Vec<Event> {
    let mut out = Vec::with_capacity(steps.len() + 1);
    if let Some(c) = call {
        out.push(Event {
            at_ms: http_offset(c.ms, steps),
            kind: Kind::Http,
            title: format!("{} {}", c.method, c.url).trim().to_owned(),
            detail: c
                .status
                .map(|s| s.to_string())
                .unwrap_or_else(|| "failed".into()),
            ok: c.status.is_some_and(|s| s < 400),
            ms: c.ms,
        });
    }
    out.extend(steps.iter().map(|st| Event {
        at_ms: st.at_ms,
        kind: kind_of_step(st),
        title: format!("{} {}", st.name, st.target).trim().to_owned(),
        detail: st.outcome.clone(),
        ok: st.ok,
        ms: st.duration_ms,
    }));
    out.sort_by_key(|e| e.at_ms);
    out
}

/// The list of one tab, rebuilt only when its logs changed.
#[derive(Default)]
pub struct Cache {
    key: Vec<u64>,
    origin: u64,
    events: std::sync::Arc<Vec<Event>>,
}

impl Cache {
    /// The events for `key` (the revisions of every log they come from); `build` runs only
    /// when the key differs from the last call.
    pub fn get(
        &mut self,
        key: &[u64],
        build: impl FnOnce() -> (u64, Vec<Event>),
    ) -> (u64, std::sync::Arc<Vec<Event>>) {
        if self.key != key {
            let (origin, events) = build();
            self.key = key.to_vec();
            self.origin = origin;
            self.events = std::sync::Arc::new(events);
        }
        (self.origin, self.events.clone())
    }
}

/// Events from the lines of one protocol tab. `sent` and `seen` word the two directions
/// (`produced` / `seen`, `published` / `received`); errors are kept as failures.
/// Times are absolute (epoch ms); [`merge`] turns them into offsets.
pub fn from_lines<'a>(
    kind: Kind,
    sent: &str,
    seen: &str,
    lines: impl Iterator<Item = &'a Line>,
) -> Vec<(u64, Event)> {
    lines
        .filter(|l| l.dir != Dir::Info)
        .map(|l| {
            let (verb, ok) = match l.dir {
                Dir::Sent => (sent, true),
                Dir::Received => (seen, true),
                _ => ("error", false),
            };
            let detail = if l.dir == Dir::Error {
                l.body.chars().take(160).collect()
            } else {
                String::new()
            };
            (
                l.ts_ms,
                Event {
                    at_ms: 0,
                    kind,
                    title: format!("{verb} {}", l.label).trim().to_owned(),
                    detail,
                    ok,
                    ms: 0,
                },
            )
        })
        .collect()
}

/// Put timed events from several sources on one axis. Returns the first event's time and
/// the events with offsets from it, oldest first.
pub fn merge(mut timed: Vec<(u64, Event)>) -> (u64, Vec<Event>) {
    timed.sort_by_key(|(t, _)| *t);
    let first = timed.first().map(|(t, _)| *t).unwrap_or(0);
    let events = timed
        .into_iter()
        .map(|(t, mut e)| {
            e.at_ms = t.saturating_sub(first);
            e
        })
        .collect();
    (first, events)
}

/// `+0 ms`, `+12 ms`, `+1.20 s`.
pub fn offset(ms: u64) -> String {
    if ms >= 1000 {
        format!("+{:.2} s", ms as f64 / 1000.0)
    } else {
        format!("+{ms} ms")
    }
}

fn tag_color(k: Kind, p: Palette) -> u32 {
    match k {
        Kind::Http => p.info,
        Kind::Kafka => p.violet,
        Kind::Redis => p.tok_str,
        Kind::Database => p.accent,
        Kind::Capture => p.ok,
        Kind::Other => p.muted,
    }
}

/// The list. `origin_ms` is the wall-clock time of the first event (0: not known, only
/// offsets are shown).
pub fn view(events: &[Event], origin_ms: u64, tz_min: i32, p: Palette) -> Div {
    if events.is_empty() {
        return empty_state(
            "Nothing happened yet",
            "Send a request. Its calls, messages and changes show here in time order.",
            p,
        );
    }
    let skip = events.len().saturating_sub(MAX_ROWS);
    let rows = events.iter().skip(skip).map(|e| {
        let when = if origin_ms > 0 {
            clock_ms(origin_ms + e.at_ms, tz_min)
        } else {
            String::new()
        };
        div()
            .flex()
            .items_center()
            .gap(s(10.))
            .h(s(26.))
            .px(s(12.))
            .rounded(s(radius::S))
            .text_size(s(font::S))
            .when(origin_ms > 0, |d| {
                d.child(
                    div()
                        .w(s(96.))
                        .flex_none()
                        .font_family(font::MONO)
                        .text_color(p.c(p.faint))
                        .child(when),
                )
            })
            .child(
                div()
                    .w(s(72.))
                    .flex_none()
                    .font_family(font::MONO)
                    .text_color(p.c(p.muted))
                    .child(offset(e.at_ms)),
            )
            .child(
                div()
                    .w(s(64.))
                    .flex_none()
                    .text_color(p.c(tag_color(e.kind, p)))
                    .child(e.kind.label()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(p.c(if e.ok { p.text } else { p.err }))
                    .child(e.title.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .max_w(s(260.))
                    .truncate()
                    .text_color(p.c(if e.ok { p.muted } else { p.err }))
                    .child(e.detail.clone()),
            )
            .child(
                div()
                    .w(s(64.))
                    .flex_none()
                    .text_color(p.c(p.faint))
                    .child(if e.ms > 0 {
                        super::timeline::fmt_ms(e.ms as f64)
                    } else {
                        String::new()
                    }),
            )
    });
    div().flex().flex_col().py(s(4.)).children(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(kind: &str, name: &str, target: &str, at: u64) -> Step {
        Step {
            kind: kind.into(),
            name: name.into(),
            target: target.into(),
            at_ms: at,
            duration_ms: 5,
            ok: true,
            outcome: "ok".into(),
            artifact: None,
        }
    }

    #[test]
    fn steps_are_classified_by_what_they_touch() {
        assert_eq!(
            kind_of_step(&step("messages", "wait", "kafka:orders", 0)),
            Kind::Kafka
        );
        assert_eq!(
            kind_of_step(&step("messages", "get", "Redis cart:1", 0)),
            Kind::Redis
        );
        assert_eq!(kind_of_step(&step("db", "query", "pg", 0)), Kind::Database);
        assert_eq!(kind_of_step(&step("mail", "wait", "", 0)), Kind::Capture);
        assert_eq!(kind_of_step(&step("tcp", "probe", "h:1", 0)), Kind::Other);
    }

    #[test]
    fn a_send_puts_pre_request_steps_before_the_call_and_the_rest_after() {
        let call = HttpCall {
            method: "POST".into(),
            url: "/orders".into(),
            status: Some(201),
            ms: 40,
        };
        // A seed query at 0..5, the call (40 ms) at 5..45, then a Kafka wait at 60.
        let steps = [
            step("messages", "wait", "kafka:orders", 60),
            step("db", "query", "pg", 0),
        ];
        let ev = from_send(Some(&call), &steps);
        assert_eq!(ev.len(), 3);
        assert_eq!(ev[0].kind, Kind::Database);
        assert_eq!(ev[1].kind, Kind::Http);
        assert_eq!(ev[1].at_ms, 5);
        assert_eq!(ev[1].detail, "201");
        assert_eq!(ev[2].kind, Kind::Kafka);
    }

    #[test]
    fn the_call_leads_when_every_step_ran_after_the_response() {
        assert_eq!(http_offset(40, &[step("db", "query", "pg", 45)]), 0);
        assert_eq!(http_offset(40, &[]), 0);
        // Only pre-request steps: the call follows them.
        assert_eq!(http_offset(40, &[step("db", "query", "pg", 0)]), 5);
    }

    #[test]
    fn the_cache_rebuilds_only_when_the_key_changes() {
        let mut c = Cache::default();
        let mut builds = 0;
        for key in [[1, 1], [1, 1], [2, 1], [2, 1]] {
            c.get(&key, || {
                builds += 1;
                (0, Vec::new())
            });
        }
        assert_eq!(builds, 2);
    }

    #[test]
    fn a_failed_call_is_not_ok() {
        let call = HttpCall {
            status: Some(500),
            ..HttpCall::default()
        };
        assert!(!from_send(Some(&call), &[])[0].ok);
        let none = HttpCall::default();
        assert_eq!(from_send(Some(&none), &[])[0].detail, "failed");
    }

    #[test]
    fn lines_from_two_sources_merge_on_one_axis() {
        let mut a = Line::new(Dir::Sent, "orders x1", "{}");
        a.ts_ms = 1_000;
        let mut b = Line::new(Dir::Received, "p0@4", "{}");
        b.ts_ms = 1_250;
        let mut c = Line::new(Dir::Info, "info", "consuming");
        c.ts_ms = 900;
        let mut timed = from_lines(Kind::Kafka, "produced", "seen", [&b, &c].into_iter());
        timed.extend(from_lines(
            Kind::Kafka,
            "produced",
            "seen",
            [&a].into_iter(),
        ));
        let (origin, ev) = merge(timed);
        assert_eq!(origin, 1_000);
        assert_eq!(ev.len(), 2, "notices are left out");
        assert_eq!(ev[0].title, "produced orders x1");
        assert_eq!(ev[1].title, "seen p0@4");
        assert_eq!(ev[1].at_ms, 250);
    }

    #[test]
    fn offsets_read_in_ms_then_seconds() {
        assert_eq!(offset(0), "+0 ms");
        assert_eq!(offset(999), "+999 ms");
        assert_eq!(offset(1200), "+1.20 s");
    }
}
