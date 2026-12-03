//! Call recording, call verification and fault injection for the mock server.
//!
//! Every request the mock receives is recorded as a [`Call`]. Tests then assert on
//! the calls with [`Expect`] (called N times with X, in order, never called) and
//! make the mock misbehave with [`FaultRule`]s (latency, error status, dropped
//! connection, slow body, garbage body).

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

/// Most calls kept in memory; the oldest are dropped.
const MAX_CALLS: usize = 5000;
/// Largest request body kept per call, in bytes.
const MAX_BODY: usize = 64 * 1024;

/// One request the mock received.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    /// Sequence number, starting at 1 and never reused.
    pub seq: u64,
    /// Milliseconds since the Unix epoch.
    pub at_ms: u64,
    /// Request method.
    pub method: String,
    /// Request path (no query).
    pub path: String,
    /// Raw query string (no `?`).
    pub query: String,
    /// Request headers (names lowercased).
    pub headers: Vec<(String, String)>,
    /// Request body as lossy UTF-8, capped.
    pub body: String,
    /// `request name / example name` of the matched route, `None` for a 404.
    pub matched: Option<String>,
    /// Status sent (0 when the connection was dropped).
    pub status: u16,
    /// Fault applied, if any.
    pub fault: Option<String>,
}

impl Call {
    /// JSON shape used by scripts and the CLI.
    pub fn to_json(&self) -> Value {
        let headers: serde_json::Map<String, Value> = self
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), json!(v)))
            .collect();
        json!({
            "seq": self.seq, "at": self.at_ms, "method": self.method, "path": self.path,
            "query": self.query, "headers": headers, "body": self.body,
            "matched": self.matched, "status": self.status, "fault": self.fault,
        })
    }

    /// `METHOD /path?query`.
    pub fn label(&self) -> String {
        if self.query.is_empty() {
            format!("{} {}", self.method, self.path)
        } else {
            format!("{} {}?{}", self.method, self.path, self.query)
        }
    }
}

/// How the mock misbehaves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// Wait this long, then answer normally.
    Latency(Duration),
    /// Answer with this status and an empty body instead of the example.
    Status(u16),
    /// Close the connection without a complete response.
    Drop,
    /// Send the example body in small chunks with this pause between chunks.
    SlowBody(Duration),
    /// Answer 200 with a body that is not valid for any content type.
    Garbage,
}

impl Fault {
    /// Short name for logs.
    pub fn label(&self) -> String {
        match self {
            Fault::Latency(d) => format!("latency {}ms", d.as_millis()),
            Fault::Status(s) => format!("status {s}"),
            Fault::Drop => "drop".into(),
            Fault::SlowBody(d) => format!("slow body {}ms/chunk", d.as_millis()),
            Fault::Garbage => "garbage".into(),
        }
    }
}

/// A fault applied to requests matching a method and path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaultRule {
    /// Only this method (any when `None`).
    pub method: Option<String>,
    /// Path pattern: exact, `:param`/`*` segments, or a trailing `*` prefix; any when `None`.
    pub path: Option<String>,
    /// What to do.
    pub fault: Fault,
    /// Apply to the first N matching requests only (always when `None`).
    pub times: Option<u64>,
}

impl FaultRule {
    /// Parse `[METHOD ]PATH=KIND[:ARG][@N]`; kinds: `latency:MS`, `status:CODE`, `drop`,
    /// `slow:MS`, `garbage`. `PATH` may be `*` for every path.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let bad =
            |why: &str| format!("fault {spec:?}: {why} (expected [METHOD ]PATH=KIND[:ARG][@N])");
        let (lhs, rhs) = spec.rsplit_once('=').ok_or_else(|| bad("missing `=`"))?;
        let (method, path) = match lhs.trim().split_once(' ') {
            Some((m, p)) => (Some(m.trim().to_ascii_uppercase()), p.trim()),
            None => (None, lhs.trim()),
        };
        let (kind, times) = match rhs.rsplit_once('@') {
            Some((k, n)) => (k, Some(n.trim().parse::<u64>().map_err(|_| bad("bad @N"))?)),
            None => (rhs, None),
        };
        let (name, arg) = kind.split_once(':').unwrap_or((kind, ""));
        let num = |what: &str| arg.trim().parse::<u64>().map_err(|_| bad(what));
        let fault = match name.trim() {
            "latency" => Fault::Latency(Duration::from_millis(num("latency needs milliseconds")?)),
            "status" => {
                let code = num("status needs a code")?;
                if !(100..=599).contains(&code) {
                    return Err(bad("status out of range"));
                }
                Fault::Status(code as u16)
            }
            "drop" => Fault::Drop,
            "slow" => Fault::SlowBody(Duration::from_millis(num("slow needs milliseconds")?)),
            "garbage" => Fault::Garbage,
            _ => return Err(bad("unknown kind")),
        };
        Ok(Self {
            method,
            path: (path != "*" && !path.is_empty()).then(|| path.to_owned()),
            fault,
            times,
        })
    }

    /// Build from a script object `{method, path, kind, ms, status, times}` or a spec string.
    pub fn from_json(v: &Value) -> Result<Self, String> {
        if let Some(s) = v.as_str() {
            return Self::parse(s);
        }
        let kind = v.get("kind").and_then(Value::as_str).unwrap_or("");
        let ms = v.get("ms").and_then(Value::as_u64).unwrap_or(0);
        let fault = match kind {
            "latency" => Fault::Latency(Duration::from_millis(ms)),
            "status" => Fault::Status(
                v.get("status")
                    .and_then(Value::as_u64)
                    .filter(|s| (100..=599).contains(s))
                    .ok_or("fault status needs `status` (100-599)")? as u16,
            ),
            "drop" => Fault::Drop,
            "slow" => Fault::SlowBody(Duration::from_millis(ms)),
            "garbage" => Fault::Garbage,
            _ => return Err("fault kind must be latency, status, drop, slow or garbage".into()),
        };
        Ok(Self {
            method: v
                .get("method")
                .and_then(Value::as_str)
                .map(str::to_ascii_uppercase),
            path: v.get("path").and_then(Value::as_str).map(str::to_owned),
            fault,
            times: v.get("times").and_then(Value::as_u64),
        })
    }

    /// Does this rule apply to a request?
    pub fn matches(&self, method: &str, path: &str) -> bool {
        self.method
            .as_deref()
            .is_none_or(|m| m.eq_ignore_ascii_case(method))
            && self.path.as_deref().is_none_or(|p| path_matches(p, path))
    }

    /// `METHOD PATH = fault` for lists.
    pub fn describe(&self) -> String {
        format!(
            "{} {} = {}{}",
            self.method.as_deref().unwrap_or("ANY"),
            self.path.as_deref().unwrap_or("*"),
            self.fault.label(),
            self.times
                .map_or(String::new(), |t| format!(" (first {t})"))
        )
    }
}

/// `pattern` against `path`: `:x` and `*` segments match any one segment; a trailing
/// `*` also matches the rest of the path.
pub fn path_matches(pattern: &str, path: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let got: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    for (i, p) in pat.iter().enumerate() {
        if *p == "*" && i == pat.len() - 1 {
            return got.len() >= i;
        }
        match got.get(i) {
            Some(g) if *p == "*" || p.starts_with(':') || p == g => {}
            _ => return false,
        }
    }
    pat.len() == got.len()
}

/// How often a call must happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Times {
    /// Exactly N (0 means never called).
    Exactly(u64),
    /// N or more.
    AtLeast(u64),
    /// N or fewer.
    AtMost(u64),
}

impl Times {
    fn ok(self, n: u64) -> bool {
        match self {
            Times::Exactly(x) => n == x,
            Times::AtLeast(x) => n >= x,
            Times::AtMost(x) => n <= x,
        }
    }
    fn describe(self) -> String {
        match self {
            Times::Exactly(0) => "never".into(),
            Times::Exactly(x) => format!("exactly {x} time(s)"),
            Times::AtLeast(x) => format!("at least {x} time(s)"),
            Times::AtMost(x) => format!("at most {x} time(s)"),
        }
    }
}

/// A call pattern with an expected count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expect {
    /// Method to match (any when `None`).
    pub method: Option<String>,
    /// Path pattern (see [`path_matches`]); any when `None`.
    pub path: Option<String>,
    /// Query pairs that must all be present.
    pub query: Vec<(String, String)>,
    /// Headers (name case-insensitive) that must all be present.
    pub headers: Vec<(String, String)>,
    /// Substring the body must contain.
    pub body_contains: Option<String>,
    /// How often.
    pub times: Times,
}

fn pairs(v: Option<&Value>) -> Vec<(String, String)> {
    v.and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        v.as_str().map_or_else(|| v.to_string(), str::to_owned),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

impl Expect {
    /// Build from a script object:
    /// `{method, path, query, headers, bodyContains, times|atLeast|atMost|never}`.
    pub fn from_json(v: &Value) -> Result<Self, String> {
        if !v.is_object() {
            return Err("a call expectation must be an object".into());
        }
        let n = |k: &str| v.get(k).and_then(Value::as_u64);
        let times = if v.get("never").and_then(Value::as_bool) == Some(true) {
            Times::Exactly(0)
        } else if let Some(x) = n("times") {
            Times::Exactly(x)
        } else if let Some(x) = n("atMost") {
            Times::AtMost(x)
        } else {
            Times::AtLeast(n("atLeast").unwrap_or(1))
        };
        Ok(Self {
            method: v
                .get("method")
                .and_then(Value::as_str)
                .map(str::to_ascii_uppercase),
            path: v.get("path").and_then(Value::as_str).map(str::to_owned),
            query: pairs(v.get("query")),
            headers: pairs(v.get("headers")),
            body_contains: v
                .get("bodyContains")
                .and_then(Value::as_str)
                .map(str::to_owned),
            times,
        })
    }

    /// Does `call` match this pattern (the count is ignored)?
    pub fn matches(&self, call: &Call) -> bool {
        let q: Vec<(&str, &str)> = call
            .query
            .split('&')
            .filter(|s| !s.is_empty())
            .map(|p| p.split_once('=').unwrap_or((p, "")))
            .collect();
        self.method
            .as_deref()
            .is_none_or(|m| m.eq_ignore_ascii_case(&call.method))
            && self
                .path
                .as_deref()
                .is_none_or(|p| path_matches(p, &call.path))
            && self
                .query
                .iter()
                .all(|(k, v)| q.iter().any(|(a, b)| a == k && b == v))
            && self.headers.iter().all(|(k, v)| {
                call.headers
                    .iter()
                    .any(|(a, b)| a.eq_ignore_ascii_case(k) && b == v)
            })
            && self
                .body_contains
                .as_deref()
                .is_none_or(|s| call.body.contains(s))
    }

    fn describe(&self) -> String {
        let mut s = format!(
            "{} {}",
            self.method.as_deref().unwrap_or("ANY"),
            self.path.as_deref().unwrap_or("*")
        );
        for (k, v) in &self.query {
            s.push_str(&format!(" ?{k}={v}"));
        }
        for (k, v) in &self.headers {
            s.push_str(&format!(" [{k}: {v}]"));
        }
        if let Some(b) = &self.body_contains {
            s.push_str(&format!(" body~{b:?}"));
        }
        s
    }
}

/// What a request record carries besides the request itself.
#[derive(Debug, Clone, Default)]
pub struct Outcome {
    /// `request / example` of the matched route.
    pub matched: Option<String>,
    /// Status sent (0 when dropped).
    pub status: u16,
    /// Label of the fault applied.
    pub fault: Option<String>,
}

/// Shared call log and fault rules of one mock server.
#[derive(Debug, Default)]
pub struct Traffic {
    calls: Mutex<VecDeque<Call>>,
    seq: AtomicU64,
    faults: Mutex<Vec<(FaultRule, u64)>>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

impl Traffic {
    /// Record a call; returns its sequence number.
    pub fn record(
        &self,
        (method, path, query): (&str, &str, &str),
        headers: Vec<(String, String)>,
        body: &[u8],
        outcome: Outcome,
    ) -> u64 {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let body = String::from_utf8_lossy(&body[..body.len().min(MAX_BODY)]).into_owned();
        let call = Call {
            seq,
            at_ms: now_ms(),
            method: method.to_owned(),
            path: path.to_owned(),
            query: query.to_owned(),
            headers,
            body,
            matched: outcome.matched,
            status: outcome.status,
            fault: outcome.fault,
        };
        if let Ok(mut c) = self.calls.lock() {
            if c.len() >= MAX_CALLS {
                c.pop_front();
            }
            c.push_back(call);
        }
        seq
    }

    /// Calls newer than `after_seq`, oldest first.
    pub fn calls_after(&self, after_seq: u64) -> Vec<Call> {
        self.calls
            .lock()
            .map(|c| c.iter().filter(|x| x.seq > after_seq).cloned().collect())
            .unwrap_or_default()
    }

    /// Every recorded call, oldest first.
    pub fn calls(&self) -> Vec<Call> {
        self.calls_after(0)
    }

    /// Forget recorded calls (sequence numbers keep counting).
    pub fn clear_calls(&self) {
        if let Ok(mut c) = self.calls.lock() {
            c.clear();
        }
    }

    /// Add a fault rule.
    pub fn add_fault(&self, rule: FaultRule) {
        if let Ok(mut f) = self.faults.lock() {
            f.push((rule, 0));
        }
    }

    /// Remove every fault rule.
    pub fn clear_faults(&self) {
        if let Ok(mut f) = self.faults.lock() {
            f.clear();
        }
    }

    /// The current fault rules.
    pub fn faults(&self) -> Vec<FaultRule> {
        self.faults
            .lock()
            .map(|f| f.iter().map(|(r, _)| r.clone()).collect())
            .unwrap_or_default()
    }

    /// The fault to apply to this request, counting it against `times`.
    pub fn plan(&self, method: &str, path: &str) -> Option<Fault> {
        let mut f = self.faults.lock().ok()?;
        for (rule, used) in f.iter_mut() {
            if rule.matches(method, path) && rule.times.is_none_or(|t| *used < t) {
                *used += 1;
                return Some(rule.fault.clone());
            }
        }
        None
    }

    /// Check every expectation against the recorded calls.
    pub fn verify(&self, expects: &[Expect]) -> Result<(), String> {
        let calls = self.calls();
        let mut problems = Vec::new();
        for e in expects {
            let n = calls.iter().filter(|c| e.matches(c)).count() as u64;
            if !e.times.ok(n) {
                problems.push(format!(
                    "expected {} to be called {}, but it was called {n} time(s)",
                    e.describe(),
                    e.times.describe()
                ));
            }
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(format!("{}{}", problems.join("; "), summary(&calls)))
        }
    }

    /// Check that the expectations occurred in this order (other calls may be interleaved).
    pub fn verify_in_order(&self, expects: &[Expect]) -> Result<(), String> {
        let calls = self.calls();
        let mut at = 0;
        for (i, e) in expects.iter().enumerate() {
            match calls[at..].iter().position(|c| e.matches(c)) {
                Some(p) => at += p + 1,
                None => {
                    let prev = if i == 0 {
                        String::new()
                    } else {
                        format!(" after {}", expects[i - 1].describe())
                    };
                    return Err(format!(
                        "expected call {} of {}: {}{prev}, but it did not happen in that order{}",
                        i + 1,
                        expects.len(),
                        e.describe(),
                        summary(&calls)
                    ));
                }
            }
        }
        Ok(())
    }
}

fn summary(calls: &[Call]) -> String {
    if calls.is_empty() {
        return "; the mock received no calls".into();
    }
    let shown: Vec<String> = calls.iter().take(10).map(Call::label).collect();
    let more = if calls.len() > 10 { ", ..." } else { "" };
    format!("; calls received: [{}{more}]", shown.join(", "))
}
