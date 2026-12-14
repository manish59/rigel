//! The e2e timeline: what a request's scripts did outside HTTP (database queries,
//! message waits, mail/webhook/SMS waits, infrastructure probes).
//!
//! Steps carry names, targets, durations and short outcomes only. Row data, message
//! bodies, query parameters and secret values never enter a step.

use std::sync::Mutex;
use std::time::Instant;

use serde::{Deserialize, Serialize};

/// Longest text kept in a step field (targets, outcomes, errors).
pub const STEP_TEXT_MAX: usize = 300;

/// One thing a script did beyond HTTP, as the combined e2e report shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    /// What kind: `db`, `messages`, `mail`, `webhook`, `sms`, `dns`, `tcp` or `tls`.
    pub kind: String,
    /// The operation: `query`, `one`, `exec`, `wait`, `list`, `resolve`, ...
    pub name: String,
    /// What it was aimed at: connection and statement, message source, mailbox filter, host.
    pub target: String,
    /// Milliseconds from the start of the request's execution to the start of the step.
    pub at_ms: u64,
    /// How long the step took.
    pub duration_ms: u64,
    /// Whether it succeeded.
    pub ok: bool,
    /// Short result (`3 rows`, `matched`, `timed out`) or the error message.
    pub outcome: String,
    /// A file the step produced (a browser screenshot), as a path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<String>,
}

/// Collector for one request's (or hook's) steps.
#[derive(Debug)]
pub struct StepSink {
    origin: Instant,
    steps: Mutex<Vec<Step>>,
}

impl Default for StepSink {
    fn default() -> Self {
        Self {
            origin: Instant::now(),
            steps: Mutex::default(),
        }
    }
}

impl StepSink {
    /// Run `f`, timing it and recording a step whose outcome comes from `describe`.
    /// `scrub` masks secret values in the recorded text.
    pub fn time<T>(
        &self,
        kind: &str,
        name: &str,
        target: String,
        scrub: &dyn Fn(&str) -> String,
        f: impl FnOnce() -> Result<T, String>,
        describe: impl FnOnce(&T) -> String,
    ) -> Result<T, String> {
        let start = Instant::now();
        // A note left by an earlier call on this thread is not this step's.
        rigel_script::call_info::set(None);
        let res = f();
        let note = rigel_script::call_info::take();
        let (ok, mut outcome) = match &res {
            Ok(v) => (true, describe(v)),
            Err(e) => (false, e.clone()),
        };
        if let Some(n) = note {
            outcome = format!(
                "{outcome} ({})",
                rigel_script::call_info::describe(n, start.elapsed())
            );
        }
        let step = Step {
            kind: kind.to_owned(),
            name: name.to_owned(),
            target: clip(&scrub(&target)),
            at_ms: u64::try_from(start.duration_since(self.origin).as_millis()).unwrap_or(u64::MAX),
            duration_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
            ok,
            outcome: clip(&scrub(&outcome)),
            artifact: None,
        };
        self.steps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(step);
        res
    }

    /// Record a step that already ran (async callers): `started` is when it began.
    pub fn record(
        &self,
        kind: &str,
        name: &str,
        target: String,
        started: Instant,
        outcome: Result<String, String>,
    ) {
        let (ok, outcome) = match outcome {
            Ok(o) => (true, o),
            Err(e) => (false, e),
        };
        let step = Step {
            kind: kind.to_owned(),
            name: name.to_owned(),
            target: clip(&target),
            at_ms: u64::try_from(started.duration_since(self.origin).as_millis())
                .unwrap_or(u64::MAX),
            duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            ok,
            outcome: clip(&outcome),
            artifact: None,
        };
        self.steps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(step);
    }

    /// Attach a produced file to the most recent step.
    pub fn attach_to_last(&self, path: String) {
        if let Some(s) = self
            .steps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_mut()
        {
            s.artifact = Some(path);
        }
    }

    /// Take the recorded steps, in order.
    pub fn take(&self) -> Vec<Step> {
        std::mem::take(&mut *self.steps.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// Cut `s` to [`STEP_TEXT_MAX`] characters, single line.
pub fn clip(s: &str) -> String {
    let one: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if one.chars().count() <= STEP_TEXT_MAX {
        return one;
    }
    let mut out: String = one.chars().take(STEP_TEXT_MAX).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_script::call_info::{ConnectNote, set};
    use std::time::Duration;

    #[test]
    fn a_connect_note_is_shown_on_the_step_and_does_not_leak_to_the_next() {
        let sink = StepSink::default();
        let scrub = |s: &str| s.to_owned();
        let _ = sink.time(
            "db",
            "query",
            "d".into(),
            &scrub,
            || {
                set(Some(ConnectNote {
                    took: Duration::from_millis(0),
                    reused: true,
                }));
                Ok(1)
            },
            |_| "1 row(s)".into(),
        );
        let _ = sink.time::<()>(
            "db",
            "query",
            "d".into(),
            &scrub,
            || Err("boom".into()),
            |_| String::new(),
        );
        let steps = sink.take();
        assert!(
            steps[0]
                .outcome
                .starts_with("1 row(s) (connection reused, run "),
            "{}",
            steps[0].outcome
        );
        assert_eq!(steps[1].outcome, "boom");
    }
}
