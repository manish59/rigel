//! Correlating logs and traces with a test run: safe log queries by correlation id, filtering
//! returned lines to the run's time window, and trace ids taken from request headers.
//!
//! Everything here is pure and read-only. Ids are validated and escaped before they go into a
//! query, and errors never echo the id or any log content.

use serde_json::{Value, json};

/// Longest correlation id accepted.
pub const MAX_ID_LEN: usize = 128;

/// Fields searched by [`es_correlation_query`] when the caller names none.
pub const DEFAULT_ID_FIELDS: [&str; 7] = [
    "correlation_id",
    "correlationId",
    "request_id",
    "requestId",
    "trace_id",
    "traceId",
    "x-request-id",
];

/// Check a correlation id: not empty, at most [`MAX_ID_LEN`] characters, no control characters.
pub fn validate_correlation_id(id: &str) -> Result<&str, String> {
    let id = id.trim();
    if id.is_empty() {
        return Err("correlation id is empty".into());
    }
    if id.chars().count() > MAX_ID_LEN {
        return Err(format!(
            "correlation id is longer than {MAX_ID_LEN} characters"
        ));
    }
    if id.chars().any(char::is_control) {
        return Err("correlation id contains control characters".into());
    }
    Ok(id)
}

/// Escape [`s`] for a double-quoted LogQL string.
pub fn escape_logql(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        if c == '\\' || c == '"' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Whether [`sel`] is exactly one non-empty LogQL stream selector (`{app="api"}`), so nothing
/// can be appended to the pipeline through it.
fn is_stream_selector(sel: &str) -> bool {
    let b = sel.as_bytes();
    if sel.len() > 512 || b.len() < 3 || b[0] != b'{' || b[b.len() - 1] != b'}' {
        return false;
    }
    let mut in_str: Option<u8> = None;
    let mut esc = false;
    for (i, &c) in b.iter().enumerate().skip(1) {
        if c < 0x20 {
            return false;
        }
        match in_str {
            Some(q) => {
                if esc {
                    esc = false;
                } else if c == b'\\' && q == b'"' {
                    esc = true;
                } else if c == q {
                    in_str = None;
                }
            }
            None => match c {
                b'"' | b'`' => in_str = Some(c),
                b'{' => return false,
                b'}' => return i == b.len() - 1 && b.len() > 2,
                _ => {}
            },
        }
    }
    false
}

/// A Loki query that returns the lines of [`selector`] containing [`id`]: `{selector} |= "id"`.
///
/// [`selector`] must be a single stream selector; the id is validated and escaped.
pub fn loki_correlation_query(selector: &str, id: &str) -> Result<String, String> {
    let id = validate_correlation_id(id)?;
    let selector = selector.trim();
    if !is_stream_selector(selector) {
        return Err("the log stream selector must look like {label=\"value\"}".into());
    }
    Ok(format!("{selector} |= \"{}\"", escape_logql(id)))
}

fn valid_field(f: &str) -> bool {
    !f.is_empty()
        && f.len() <= 100
        && f.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@'))
}

/// An Elasticsearch/OpenSearch query object matching [`id`] as a phrase in any of [`fields`]
/// (or [`DEFAULT_ID_FIELDS`] when empty) or in the `message` text. Built as structured JSON, so
/// the id cannot change the query's shape.
pub fn es_correlation_query(id: &str, fields: &[&str]) -> Result<Value, String> {
    let id = validate_correlation_id(id)?;
    let fields: &[&str] = if fields.is_empty() {
        &DEFAULT_ID_FIELDS
    } else {
        fields
    };
    let mut should = Vec::with_capacity(fields.len() + 1);
    for f in fields {
        if !valid_field(f) {
            return Err("a log field name has characters that are not allowed".into());
        }
        should.push(json!({"match_phrase": {*f: id}}));
    }
    should.push(json!({"match_phrase": {"message": id}}));
    Ok(json!({"bool": {"should": should, "minimum_should_match": 1}}))
}

/// The time window of a test run, with slack for clock skew and log shipping delay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunWindow {
    /// Run start, epoch milliseconds.
    pub start_ms: u64,
    /// Run end, epoch milliseconds.
    pub end_ms: u64,
    /// Extra milliseconds accepted on both sides.
    pub slack_ms: u64,
}

/// Largest slack accepted (ten minutes).
pub const MAX_SLACK_MS: u64 = 600_000;

impl RunWindow {
    /// A window from [`start_ms`] to [`end_ms`]; the end may not precede the start.
    pub fn new(start_ms: u64, end_ms: u64, slack_ms: u64) -> Result<Self, String> {
        if end_ms < start_ms {
            return Err("the run window ends before it starts".into());
        }
        Ok(Self {
            start_ms,
            end_ms,
            slack_ms: slack_ms.min(MAX_SLACK_MS),
        })
    }

    /// The (from, to) bounds to query, slack included.
    pub fn bounds(&self) -> (u64, u64) {
        (
            self.start_ms.saturating_sub(self.slack_ms),
            self.end_ms.saturating_add(self.slack_ms),
        )
    }

    /// Whether [`ts_ms`] lies inside the window (inclusive).
    pub fn contains(&self, ts_ms: u64) -> bool {
        let (a, b) = self.bounds();
        (a..=b).contains(&ts_ms)
    }
}

/// Log lines split by where they fall against a [`RunWindow`].
#[derive(Debug, Clone, PartialEq)]
pub struct WindowFiltered {
    /// Lines inside the window, in their original order.
    pub kept: Vec<Value>,
    /// Lines older than the window.
    pub before: usize,
    /// Lines newer than the window.
    pub after: usize,
    /// Lines without a readable `ts`.
    pub untimed: usize,
}

/// Keep the lines (`{ts, line, ...}`, as the log queries return them) inside [`window`].
///
/// Lines whose `ts` cannot be read are dropped and counted in [`WindowFiltered::untimed`].
pub fn filter_to_window(lines: Vec<Value>, window: &RunWindow) -> WindowFiltered {
    let (from, to) = window.bounds();
    let mut out = WindowFiltered {
        kept: Vec::new(),
        before: 0,
        after: 0,
        untimed: 0,
    };
    for l in lines {
        match l.get("ts").and_then(timestamp_ms) {
            None => out.untimed += 1,
            Some(t) if t < from => out.before += 1,
            Some(t) if t > to => out.after += 1,
            Some(_) => out.kept.push(l),
        }
    }
    out
}

/// A log timestamp as epoch milliseconds: a number (seconds, milliseconds, microseconds or
/// nanoseconds, told apart by size), a numeric string, or an RFC 3339 string.
pub fn timestamp_ms(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64().map(scale_epoch).or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite() && *f >= 0.0)
                .map(float_epoch_ms)
        }),
        Value::String(s) => {
            let s = s.trim();
            if let Ok(n) = s.parse::<u64>() {
                Some(scale_epoch(n))
            } else {
                parse_rfc3339_ms(s)
            }
        }
        _ => None,
    }
}

/// Like [`scale_epoch`], keeping the fraction of an epoch given in seconds.
fn float_epoch_ms(f: f64) -> u64 {
    if f < 100_000_000_000.0 {
        (f * 1000.0).round() as u64
    } else {
        scale_epoch(f as u64)
    }
}

fn scale_epoch(n: u64) -> u64 {
    match n {
        0..=99_999_999_999 => n * 1000,
        100_000_000_000..=99_999_999_999_999 => n,
        100_000_000_000_000..=99_999_999_999_999_999 => n / 1000,
        _ => n / 1_000_000,
    }
}

/// Parse `YYYY-MM-DDTHH:MM:SS[.fff](Z|+HH:MM)` to epoch milliseconds.
fn parse_rfc3339_ms(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 20 || !s.is_ascii() {
        return None;
    }
    let num = |a: usize, z: usize| -> Option<i64> {
        let t = s.get(a..z)?;
        // `parse` alone would accept a sign.
        t.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| t.parse().ok())?
    };
    if b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, sec) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&mo) || d < 1 || d > days_in_month(y, mo) || h > 23 || mi > 59 || sec > 60
    {
        return None;
    }
    let mut i = 19;
    let mut millis = 0i64;
    if b[i] == b'.' {
        let start = i + 1;
        i = start;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
        let frac = &s[start..i.min(start + 3)];
        millis = frac.parse::<i64>().ok()? * 10i64.pow(3 - frac.len() as u32);
    }
    let offset_min = match b.get(i)? {
        b'Z' | b'z' if i + 1 == b.len() => 0,
        b'+' | b'-' if i + 6 == b.len() && b[i + 3] == b':' => {
            let (oh, om) = (num(i + 1, i + 3)?, num(i + 4, i + 6)?);
            if oh > 23 || om > 59 {
                return None;
            }
            let off = oh * 60 + om;
            if b[i] == b'-' { -off } else { off }
        }
        _ => return None,
    };
    let days = days_from_civil(y, mo, d);
    let secs = days * 86_400 + h * 3600 + mi * 60 + sec - offset_min * 60;
    u64::try_from(secs * 1000 + millis).ok()
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        4 | 6 | 9 | 11 => 30,
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// A trace id found on a request, with where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceRef {
    /// 32 lowercase hex digits.
    pub trace_id: String,
    /// 16 lowercase hex digits, when the header carried a span.
    pub span_id: Option<String>,
    /// The sampling decision, when the header carried one.
    pub sampled: Option<bool>,
    /// The header the id came from (lowercase name).
    pub source: &'static str,
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn all_zero(s: &str) -> bool {
    s.bytes().all(|b| b == b'0')
}

/// A hex trace id of 1 to 32 digits, left-padded to 32 and lowercased; zero ids are rejected.
fn norm_trace(s: &str) -> Option<String> {
    if s.is_empty() || s.len() > 32 || !s.bytes().all(|b| b.is_ascii_hexdigit()) || all_zero(s) {
        return None;
    }
    Some(format!("{:0>32}", s.to_ascii_lowercase()))
}

fn norm_span(s: &str) -> Option<String> {
    (is_hex(s, 16) && !all_zero(s)).then(|| s.to_ascii_lowercase())
}

/// Parse a W3C `traceparent` value (`00-<32 hex>-<16 hex>-<2 hex>`).
pub fn parse_traceparent(value: &str) -> Option<TraceRef> {
    let parts: Vec<&str> = value.trim().split('-').collect();
    if parts.len() < 4 || !is_hex(parts[0], 2) || parts[0].eq_ignore_ascii_case("ff") {
        return None;
    }
    if parts[0] == "00" && parts.len() != 4 {
        return None;
    }
    if !is_hex(parts[1], 32) || !is_hex(parts[3], 2) {
        return None;
    }
    let flags = u8::from_str_radix(parts[3], 16).ok()?;
    Some(TraceRef {
        trace_id: norm_trace(parts[1])?,
        span_id: Some(norm_span(parts[2])?),
        sampled: Some(flags & 1 == 1),
        source: "traceparent",
    })
}

fn from_header(name: &str, value: &str) -> Option<TraceRef> {
    let value = value.trim();
    match name {
        "traceparent" => parse_traceparent(value),
        "x-b3-traceid" => Some(TraceRef {
            trace_id: if value.len() == 16 || value.len() == 32 {
                norm_trace(value)?
            } else {
                return None;
            },
            span_id: None,
            sampled: None,
            source: "x-b3-traceid",
        }),
        "b3" => {
            // {trace}[-{span}[-{sampling}[-{parent span}]]]
            let p: Vec<&str> = value.split('-').collect();
            if p.len() > 4 || (p[0].len() != 16 && p[0].len() != 32) {
                return None;
            }
            let span_id = match p.get(1) {
                Some(s) => Some(norm_span(s)?),
                None => None,
            };
            let sampled = match p.get(2) {
                Some(&("1" | "d")) => Some(true),
                Some(&"0") => Some(false),
                Some(_) => return None,
                None => None,
            };
            if p.get(3).is_some_and(|s| !is_hex(s, 16)) {
                return None;
            }
            Some(TraceRef {
                trace_id: norm_trace(p[0])?,
                span_id,
                sampled,
                source: "b3",
            })
        }
        "x-amzn-trace-id" => {
            let mut root = None;
            let mut parent = None;
            let mut sampled = None;
            for kv in value.split(';').filter(|kv| !kv.trim().is_empty()) {
                let (k, v) = kv.split_once('=')?;
                match k.trim().to_ascii_lowercase().as_str() {
                    "root" => root = Some(v.trim()),
                    "parent" => parent = Some(v.trim()),
                    "sampled" => sampled = Some(v.trim() == "1"),
                    _ => {}
                }
            }
            let mut r = root?.split('-');
            let (ver, time, uniq) = (r.next()?, r.next()?, r.next()?);
            if ver != "1" || !is_hex(time, 8) || !is_hex(uniq, 24) || r.next().is_some() {
                return None;
            }
            Some(TraceRef {
                trace_id: norm_trace(&format!("{time}{uniq}"))?,
                span_id: parent.and_then(norm_span),
                sampled,
                source: "x-amzn-trace-id",
            })
        }
        "x-cloud-trace-context" => {
            // TRACE_ID[/SPAN_ID][;o=OPTIONS]
            let (ids, opts) = value.split_once(';').unwrap_or((value, ""));
            let (t, span) = ids.split_once('/').unwrap_or((ids, ""));
            if !is_hex(t, 32) {
                return None;
            }
            let span_id = span
                .parse::<u64>()
                .ok()
                .filter(|n| *n != 0)
                .map(|n| format!("{n:016x}"));
            Some(TraceRef {
                trace_id: norm_trace(t)?,
                span_id,
                sampled: opts.strip_prefix("o=").map(|o| o == "1"),
                source: "x-cloud-trace-context",
            })
        }
        "uber-trace-id" => {
            let p: Vec<&str> = value.split(':').collect();
            if p.len() != 4 {
                return None;
            }
            let span = format!("{:0>16}", p[1]);
            Some(TraceRef {
                trace_id: norm_trace(p[0])?,
                span_id: norm_span(&span),
                sampled: u8::from_str_radix(p[3], 16).ok().map(|f| f & 1 == 1),
                source: "uber-trace-id",
            })
        }
        _ => None,
    }
}

/// Trace ids carried by request or response headers: W3C `traceparent`, B3 (single and
/// multi header), AWS `X-Amzn-Trace-Id`, Google `X-Cloud-Trace-Context` and Jaeger
/// `uber-trace-id`. Header names are case-insensitive; the first of each distinct trace id wins.
pub fn trace_refs_from_headers<'a, I>(headers: I) -> Vec<TraceRef>
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let mut out: Vec<TraceRef> = Vec::new();
    for (name, value) in headers {
        let name = name.trim().to_ascii_lowercase();
        if let Some(r) = from_header(&name, value)
            && !out.iter().any(|o| o.trace_id == r.trace_id)
        {
            out.push(r);
        }
    }
    out
}

/// A read-only request that fetches one trace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceLookup {
    /// HTTP method (always `GET`).
    pub method: &'static str,
    /// The full URL.
    pub url: String,
}

/// The request that fetches [`trace_id`] from a Jaeger or Tempo server at [`base`].
pub fn trace_lookup(kind: &str, base: &str, trace_id: &str) -> Result<TraceLookup, String> {
    if !is_hex(trace_id, 32) && !is_hex(trace_id, 16) {
        return Err("a trace id is 16 or 32 hex digits".into());
    }
    let base = base.trim();
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err("the trace server address must start with http:// or https://".into());
    }
    // The address is never echoed: it may hold credentials.
    let parsed = url::Url::parse(base)
        .ok()
        .filter(|u| {
            u.host_str().is_some_and(|h| !h.is_empty())
                && u.query().is_none()
                && u.fragment().is_none()
                && u.username().is_empty()
                && u.password().is_none()
        })
        .ok_or("the trace server address is not a plain URL (no user, query or fragment)")?;
    let base = parsed.as_str().trim_end_matches('/');
    match kind.to_ascii_lowercase().as_str() {
        "jaeger" | "tempo" => Ok(TraceLookup {
            method: "GET",
            url: format!("{base}/api/traces/{}", trace_id.to_ascii_lowercase()),
        }),
        other => Err(format!(
            "trace lookup supports jaeger and tempo (not {other})"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_validation() {
        assert!(validate_correlation_id("  ").is_err());
        assert!(validate_correlation_id("a\nb").is_err());
        assert!(validate_correlation_id(&"x".repeat(129)).is_err());
        assert_eq!(validate_correlation_id(" abc-1 ").unwrap(), "abc-1");
        let e = validate_correlation_id("secret\u{7}").unwrap_err();
        assert!(!e.contains("secret"));
    }

    #[test]
    fn loki_query_escapes_the_id() {
        let q = loki_correlation_query("{app=\"api\"}", "id\" or {x=\"y\"} |= \"z").unwrap();
        assert_eq!(q, "{app=\"api\"} |= \"id\\\" or {x=\\\"y\\\"} |= \\\"z\"");
        let q = loki_correlation_query("{app=\"api\"}", "a\\b").unwrap();
        assert_eq!(q, "{app=\"api\"} |= \"a\\\\b\"");
    }

    #[test]
    fn loki_selector_must_be_one_selector() {
        for bad in [
            "",
            "{}",
            "app=api",
            "{app=\"api\"} | json",
            "{app=\"api\"}{b=\"c\"}",
            "{app=\"api\"",
            "{a=\"x}\"",
            "{a=\"x\"\n}",
        ] {
            assert!(loki_correlation_query(bad, "id").is_err(), "{bad:?}");
        }
        assert!(loki_correlation_query("{app=\"a}b\", env=~\"p.*\"}", "id").is_ok());
        assert!(loki_correlation_query("{app=\"a\\\"}\"}", "id").is_ok());
        assert!(loki_correlation_query("{app=`x}`}", "id").is_ok());
    }

    #[test]
    fn es_query_is_structured() {
        let q = es_correlation_query("abc\" OR *", &["trace.id"]).unwrap();
        let should = q.pointer("/bool/should").unwrap().as_array().unwrap();
        assert_eq!(should.len(), 2);
        assert_eq!(
            should[0],
            json!({"match_phrase": {"trace.id": "abc\" OR *"}})
        );
        assert_eq!(
            should[1],
            json!({"match_phrase": {"message": "abc\" OR *"}})
        );
        let d = es_correlation_query("x", &[]).unwrap();
        assert_eq!(
            d.pointer("/bool/should").unwrap().as_array().unwrap().len(),
            8
        );
        assert!(es_correlation_query("x", &["a b"]).is_err());
        assert!(es_correlation_query("x", &[""]).is_err());
    }

    #[test]
    fn rfc3339_parses() {
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_ms("2024-02-29T12:30:45.123Z"),
            Some(1_709_209_845_123)
        );
        assert_eq!(
            parse_rfc3339_ms("2024-02-29T14:30:45.123456789+02:00"),
            Some(1_709_209_845_123)
        );
        assert_eq!(
            parse_rfc3339_ms("2024-02-29T10:00:45.5-02:30"),
            Some(1_709_209_845_500)
        );
        assert_eq!(parse_rfc3339_ms("2024-13-01T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("garbage-garbage-garbage"), None);
        assert_eq!(parse_rfc3339_ms("1969-12-31T23:59:59Z"), None);
    }

    #[test]
    fn timestamps_by_magnitude() {
        let ms = 1_709_209_845_123u64;
        assert_eq!(timestamp_ms(&json!(ms)), Some(ms));
        assert_eq!(
            timestamp_ms(&json!(1_709_209_845u64)),
            Some(1_709_209_845_000)
        );
        assert_eq!(timestamp_ms(&json!(ms * 1000)), Some(ms));
        assert_eq!(timestamp_ms(&json!(ms * 1_000_000)), Some(ms));
        assert_eq!(timestamp_ms(&json!(ms.to_string())), Some(ms));
        assert_eq!(
            timestamp_ms(&json!(1_709_209_845.5f64)),
            Some(1_709_209_845_500)
        );
        assert_eq!(timestamp_ms(&json!(null)), None);
        assert_eq!(timestamp_ms(&json!("soon")), None);
        assert_eq!(timestamp_ms(&json!(-5)), None);
    }

    #[test]
    fn window_filters_lines() {
        let w = RunWindow::new(10_000_000_000_000, 10_000_000_100_000, 1000).unwrap();
        let line = |ts: Value| json!({"ts": ts, "line": "x"});
        let r = filter_to_window(
            vec![
                line(json!(9_999_999_998_999u64)),
                line(json!(9_999_999_999_000u64)),
                line(json!(10_000_000_050_000u64)),
                line(json!(10_000_000_101_000u64)),
                line(json!(10_000_000_101_001u64)),
                line(json!(null)),
                json!({"line": "no ts"}),
            ],
            &w,
        );
        assert_eq!(r.kept.len(), 3);
        assert_eq!((r.before, r.after, r.untimed), (1, 1, 2));
        assert_eq!(r.kept[0]["ts"], json!(9_999_999_999_000u64));
    }

    #[test]
    fn window_validates() {
        assert!(RunWindow::new(5, 4, 0).is_err());
        let w = RunWindow::new(5, 5, u64::MAX).unwrap();
        assert_eq!(w.slack_ms, MAX_SLACK_MS);
        assert_eq!(RunWindow::new(100, 200, 500).unwrap().bounds(), (0, 700));
        assert!(w.contains(5));
    }

    #[test]
    fn traceparent_w3c_example() {
        let r =
            parse_traceparent("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01").unwrap();
        assert_eq!(r.trace_id, "0af7651916cd43dd8448eb211c80319c");
        assert_eq!(r.span_id.as_deref(), Some("b7ad6b7169203331"));
        assert_eq!(r.sampled, Some(true));
        let n =
            parse_traceparent("00-0AF7651916CD43DD8448EB211C80319C-b7ad6b7169203331-00").unwrap();
        assert_eq!(n.trace_id, "0af7651916cd43dd8448eb211c80319c");
        assert_eq!(n.sampled, Some(false));
        // Future versions may add fields; version 00 may not.
        assert!(
            parse_traceparent("01-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01-extra")
                .is_some()
        );
        assert!(
            parse_traceparent("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01-extra")
                .is_none()
        );
    }

    #[test]
    fn traceparent_rejects_invalid() {
        for bad in [
            "",
            "ff-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
            "00-00000000000000000000000000000000-b7ad6b7169203331-01",
            "00-0af7651916cd43dd8448eb211c80319c-0000000000000000-01",
            "00-0af7651916cd43dd8448eb211c80319-b7ad6b7169203331-01",
            "00-0af7651916cd43dd8448eb211c80319g-b7ad6b7169203331-01",
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331",
        ] {
            assert!(parse_traceparent(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn other_header_formats() {
        let h = [
            ("X-B3-TraceId", "463ac35c9f6413ad"),
            ("b3", "80f198ee56343ba864fe8b2a57d3eff7-e457b5a2e4d86bd1-1"),
            (
                "X-Amzn-Trace-Id",
                "Root=1-5759e988-bd862e3fe1be46a994272793;Parent=53995c3f42cd8ad8;Sampled=1",
            ),
            (
                "X-Cloud-Trace-Context",
                "105445aa7843bc8bf206b12000100000/1;o=1",
            ),
            ("uber-trace-id", "6f1ad2c3:5e:0:1"),
            ("Content-Type", "application/json"),
        ];
        let r = trace_refs_from_headers(h);
        assert_eq!(r.len(), 5);
        assert_eq!(r[0].trace_id, "0000000000000000463ac35c9f6413ad");
        assert_eq!(r[1].span_id.as_deref(), Some("e457b5a2e4d86bd1"));
        assert_eq!(r[1].sampled, Some(true));
        assert_eq!(r[2].trace_id, "5759e988bd862e3fe1be46a994272793");
        assert_eq!(r[2].span_id.as_deref(), Some("53995c3f42cd8ad8"));
        assert_eq!(r[3].span_id.as_deref(), Some("0000000000000001"));
        assert_eq!(
            r[4].trace_id,
            "000000000000000000000000".to_owned() + "6f1ad2c3"
        );
        assert_eq!(r[4].span_id.as_deref(), Some("000000000000005e"));
    }

    #[test]
    fn duplicate_trace_ids_collapse() {
        let r = trace_refs_from_headers([
            (
                "traceparent",
                "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
            ),
            ("x-b3-traceid", "0af7651916cd43dd8448eb211c80319c"),
            ("x-b3-traceid", "nothex"),
        ]);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].source, "traceparent");
    }

    #[test]
    fn trace_lookup_urls() {
        let id = "0af7651916cd43dd8448eb211c80319c";
        let l = trace_lookup("Jaeger", "http://j:16686/", id).unwrap();
        assert_eq!(l.url, format!("http://j:16686/api/traces/{id}"));
        assert_eq!(l.method, "GET");
        assert!(trace_lookup("tempo", "https://t", id).is_ok());
        assert!(trace_lookup("tempo", "https://t", "../x").is_err());
        assert!(trace_lookup("zipkin", "https://t", id).is_err());
        assert!(trace_lookup("tempo", "ftp://t", id).is_err());
    }

    #[test]
    fn rfc3339_rejects_signs_and_impossible_dates() {
        for bad in [
            "2024-01-01T-5:-1:-9Z",
            "2024-01-01T+5:00:00Z",
            "2024-01-01T00:00:00+99:99",
            "2024-01-01T00:00:00+-1:00",
            "2024-02-31T00:00:00Z",
            "2023-02-29T00:00:00Z",
            "1900-02-29T00:00:00Z",
            "2024-04-31T00:00:00Z",
        ] {
            assert_eq!(parse_rfc3339_ms(bad), None, "{bad}");
        }
        assert!(parse_rfc3339_ms("2000-02-29T00:00:00Z").is_some());
    }

    #[test]
    fn float_epochs_keep_milliseconds() {
        assert_eq!(
            timestamp_ms(&json!(1_709_209_845.123f64)),
            Some(1_709_209_845_123)
        );
        assert_eq!(
            timestamp_ms(&json!(1_709_209_845_123.0f64)),
            Some(1_709_209_845_123)
        );
    }

    #[test]
    fn header_edge_cases() {
        let one = |n: &str, v: &str| trace_refs_from_headers([(n, v)]).pop();
        let amz = one(
            "x-amzn-trace-id",
            "Root=1-5759e988-bd862e3fe1be46a994272793;Sampled=1;",
        )
        .unwrap();
        assert_eq!(amz.sampled, Some(true));
        let id = "105445aa7843bc8bf206b12000100000";
        let g = one("x-cloud-trace-context", &format!("{id};o=1")).unwrap();
        assert_eq!((g.span_id, g.sampled), (None, Some(true)));
        let t = "80f198ee56343ba864fe8b2a57d3eff7";
        let s = "e457b5a2e4d86bd1";
        for bad in [
            format!("{t}-garbage-1"),
            format!("{t}-{s}-yes"),
            format!("{t}-{s}-1-nothex"),
            format!("{t}-{s}-1-{s}-x"),
            format!("{t}-"),
        ] {
            assert!(one("b3", &bad).is_none(), "{bad}");
        }
        assert!(one("b3", &format!("{t}-{s}-d-{s}")).is_some());
    }

    #[test]
    fn trace_lookup_rejects_malformed_addresses() {
        let id = "0af7651916cd43dd8448eb211c80319c";
        for bad in [
            "http://",
            "http://h?x=1",
            "http://h#frag",
            "http://user:pw@h",
            "http://h h",
            "http://h:99999",
        ] {
            let e = trace_lookup("tempo", bad, id).unwrap_err();
            assert!(!e.contains("pw"), "{e}");
        }
        assert_eq!(
            trace_lookup("tempo", "https://h/tempo/", id).unwrap().url,
            format!("https://h/tempo/api/traces/{id}")
        );
    }
}
