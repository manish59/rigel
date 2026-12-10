//! Pure logic of the Network log window: filters, the text attached to a
//! problem report, and turning a logged exchange back into a request or a
//! response for Restore and Compare.

use std::sync::Arc;

use rigel_engine::netlog::Exchange;
use rigel_engine::netlog::mask::Masker;
use rigel_model::{Body, KeyValue, Request};

use crate::exec::Resp;

/// Status filter chips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StatusClass {
    /// Everything.
    #[default]
    All,
    /// 2xx.
    S2,
    /// 3xx.
    S3,
    /// 4xx.
    S4,
    /// 5xx.
    S5,
    /// Transport errors and 4xx/5xx.
    Errors,
}

impl StatusClass {
    /// Chips in display order.
    pub const ALL: [(StatusClass, &'static str); 6] = [
        (StatusClass::All, "All"),
        (StatusClass::Errors, "Errors"),
        (StatusClass::S2, "2xx"),
        (StatusClass::S3, "3xx"),
        (StatusClass::S4, "4xx"),
        (StatusClass::S5, "5xx"),
    ];

    fn matches(self, ex: &Exchange) -> bool {
        let s = ex.status();
        match self {
            StatusClass::All => true,
            StatusClass::Errors => ex.failed(),
            StatusClass::S2 => s.is_some_and(|s| (200..300).contains(&s)),
            StatusClass::S3 => s.is_some_and(|s| (300..400).contains(&s)),
            StatusClass::S4 => s.is_some_and(|s| (400..500).contains(&s)),
            StatusClass::S5 => s.is_some_and(|s| (500..600).contains(&s)),
        }
    }
}

/// What the list shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// Case-insensitive text in the method, URL or status.
    pub query: String,
    /// Status class.
    pub status: StatusClass,
    /// Only this host.
    pub host: Option<String>,
    /// Only the attempts of this request key.
    pub key: Option<String>,
}

impl Filter {
    /// Whether `ex` passes.
    pub fn matches(&self, ex: &Exchange) -> bool {
        if let Some(k) = &self.key
            && ex.key.as_deref() != Some(k.as_str())
        {
            return false;
        }
        if !self.status.matches(ex) {
            return false;
        }
        if let Some(h) = &self.host
            && &ex.host() != h
        {
            return false;
        }
        let q = self.query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        ex.url.to_ascii_lowercase().contains(&q)
            || ex.method.to_ascii_lowercase() == q
            || ex.status().is_some_and(|s| s.to_string() == q)
            || ex
                .error
                .as_deref()
                .is_some_and(|e| e.to_ascii_lowercase().contains(&q))
    }
}

/// The most frequent hosts, most used first (at most `n`).
pub fn top_hosts<'a>(entries: impl Iterator<Item = &'a Exchange>, n: usize) -> Vec<String> {
    let mut counts: std::collections::HashMap<String, usize> = Default::default();
    for e in entries {
        let h = e.host();
        if !h.is_empty() {
            *counts.entry(h).or_default() += 1;
        }
    }
    let mut v: Vec<(String, usize)> = counts.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v.into_iter().take(n).map(|(h, _)| h).collect()
}

/// Largest body excerpt attached to a problem report.
const REPORT_BODY: usize = 4 * 1024;

/// A plain-text description of `ex` for a problem report, masked with
/// `masker` (bodies cut to a few KB).
pub fn report_text(ex: &Exchange, masker: &Masker) -> String {
    let m = masker.exchange(ex);
    let mut s = format!("{} {}\n", m.method, m.url);
    for h in &m.request_headers {
        s.push_str(&format!("{}: {}\n", h.key, h.value));
    }
    let body = |b: &rigel_engine::netlog::BodyData| -> String {
        let n = b.bytes.len().min(REPORT_BODY);
        let mut t = String::from_utf8_lossy(&b.bytes[..n]).into_owned();
        if (n as u64) < b.size {
            t.push_str(&format!("\n… ({} bytes in total)", b.size));
        }
        t
    };
    if !m.request_body.bytes.is_empty() {
        s.push('\n');
        s.push_str(&body(&m.request_body));
        s.push('\n');
    }
    for r in &m.redirects {
        s.push_str(&format!("-> redirect {r}\n"));
    }
    match (&m.response, &m.error) {
        (Some(r), _) => {
            s.push_str(&format!(
                "\n{} {} {} ({:.0} ms)\n",
                r.http_version, r.status, r.status_text, m.timings.total
            ));
            for h in &r.headers {
                s.push_str(&format!("{}: {}\n", h.key, h.value));
            }
            if !r.body.bytes.is_empty() {
                s.push('\n');
                s.push_str(&body(&r.body));
                s.push('\n');
            }
        }
        (None, Some(e)) => s.push_str(&format!("\nError: {e}\n")),
        (None, None) => {}
    }
    s
}

/// Headers the HTTP client adds by itself (left out of a reconstructed request).
const CLIENT_ONLY: &[&str] = &["host", "content-length", "accept-encoding", "connection"];

/// The request as it was sent, as an editable request: the editor's own
/// request when the log kept it (templates intact), else the wire form.
pub fn request_of(ex: &Exchange) -> Request {
    if let Some(r) = &ex.source_request {
        return (**r).clone();
    }
    wire_request(ex, None)
}

/// The wire form of the request (resolved values), masked with `masker` when given.
pub fn wire_request(ex: &Exchange, masker: Option<&Masker>) -> Request {
    let url = masker.map_or_else(|| ex.url.clone(), |m| m.url(&ex.url));
    let mut r = Request::new(
        format!("{} {}", ex.method, ex.host()),
        ex.method.clone(),
        url,
    );
    r.headers = ex
        .request_headers
        .iter()
        .filter(|h| !CLIENT_ONLY.contains(&h.key.to_ascii_lowercase().as_str()))
        .map(|h| {
            let v = masker.map_or_else(|| h.value.clone(), |m| m.header(&h.key, &h.value));
            KeyValue::new(h.key.clone(), v)
        })
        .collect();
    if ex.request_body.note.is_none() && !ex.request_body.bytes.is_empty() {
        let text = String::from_utf8_lossy(&ex.request_body.bytes).into_owned();
        let text = masker.map_or(text.clone(), |m| m.text(&text));
        let ct = ex.request_header("content-type").map(str::to_owned);
        r.body = Body::Raw {
            text,
            content_type: ct,
        };
    }
    r
}

/// The logged response as the response viewer's [`Resp`] (heavy: builds the
/// document; call off the UI thread). `None` without a response.
pub fn resp_of(ex: &Exchange) -> Option<Arc<Resp>> {
    let r = ex.response.as_ref()?;
    let looks_json = r.header("content-type").is_some_and(|c| c.contains("json"));
    let doc = crate::json::Doc::build_slice(&r.body.bytes, looks_json);
    Some(Arc::new(Resp {
        status: r.status,
        status_text: r.status_text.clone(),
        size: r.body.size,
        time_ms: ex.timings.total.round() as u64,
        ready_doc: std::sync::Mutex::new(Some(doc)),
        headers: r
            .headers
            .iter()
            .map(|h| (h.key.clone(), h.value.clone()))
            .collect(),
        body: r.body.bytes.clone().into(),
        tests: vec![],
        console: vec![],
        visualizer: None,
        timeline: Some(Box::new(timeline_of(ex))),
        vars: None,
        sent: None,
    }))
}

/// The Timeline tab's model for `ex`.
pub fn timeline_of(ex: &Exchange) -> crate::panels::response::timeline::Timeline {
    use crate::panels::response::timeline::{Phases, Timeline};
    let t = &ex.timings;
    Timeline {
        phases: Phases {
            dns: t.dns,
            connect: t.connect,
            tls: t.tls,
            ttfb: t.wait,
            download: t.receive,
            total: t.total,
            reused: t.reused,
        },
        http_version: ex
            .response
            .as_ref()
            .map(|r| r.http_version.clone())
            .unwrap_or_default(),
        request_url: ex.url.clone(),
        final_url: ex.final_url.clone(),
        steps: vec![],
        method: ex.method.clone(),
        status: ex.response.as_ref().map(|r| r.status),
        started_ms: ex.started_ms,
    }
}

/// `12:04:05.123` in local time.
pub fn clock(ms: u64, tz_offset_min: i32) -> String {
    let local = ms as i64 + i64::from(tz_offset_min) * 60_000;
    let day_ms = local.rem_euclid(86_400_000);
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        day_ms / 3_600_000,
        day_ms / 60_000 % 60,
        day_ms / 1000 % 60,
        day_ms % 1000
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use rigel_engine::netlog::mask::{Masker, STARS};
    use rigel_engine::netlog::{BodyData, ResponseData};
    use rigel_script::Header;

    fn ex(url: &str, status: Option<u16>) -> Exchange {
        Exchange {
            method: "POST".into(),
            url: url.into(),
            key: Some("k".into()),
            request_headers: vec![
                Header {
                    key: "Authorization".into(),
                    value: "Bearer tok-abcdef".into(),
                },
                Header {
                    key: "Host".into(),
                    value: "api.test".into(),
                },
            ],
            request_body: BodyData::full(Bytes::from_static(b"{\"a\":1}")),
            response: status.map(|s| ResponseData {
                status: s,
                headers: vec![Header {
                    key: "content-type".into(),
                    value: "application/json".into(),
                }],
                body: BodyData::full(Bytes::from_static(b"{\"ok\":true}")),
                ..Default::default()
            }),
            error: status.is_none().then(|| "connection refused".to_owned()),
            ..Default::default()
        }
    }

    #[test]
    fn filters_by_status_host_text_and_key() {
        let ok = ex("https://api.test/users", Some(200));
        let bad = ex("https://other.test/x", Some(503));
        let down = ex("https://api.test/down", None);
        let f = |status, host: Option<&str>, q: &str| Filter {
            query: q.into(),
            status,
            host: host.map(str::to_owned),
            key: None,
        };
        assert!(f(StatusClass::All, None, "").matches(&ok));
        assert!(!f(StatusClass::Errors, None, "").matches(&ok));
        assert!(f(StatusClass::Errors, None, "").matches(&bad));
        assert!(f(StatusClass::Errors, None, "").matches(&down));
        assert!(f(StatusClass::S5, None, "").matches(&bad));
        assert!(!f(StatusClass::S5, None, "").matches(&down));
        assert!(f(StatusClass::All, Some("api.test"), "").matches(&down));
        assert!(!f(StatusClass::All, Some("api.test"), "").matches(&bad));
        assert!(f(StatusClass::All, None, "USERS").matches(&ok));
        assert!(f(StatusClass::All, None, "503").matches(&bad));
        assert!(f(StatusClass::All, None, "refused").matches(&down));
        let keyed = Filter {
            key: Some("other".into()),
            ..Filter::default()
        };
        assert!(!keyed.matches(&ok));
        assert_eq!(
            top_hosts([&ok, &bad, &down].into_iter(), 5),
            vec!["api.test", "other.test"]
        );
    }

    #[test]
    fn report_text_is_masked() {
        let e = ex("https://api.test/users?key=tok-abcdef", Some(200));
        let t = report_text(&e, &Masker::new(&["tok-abcdef".into()], STARS));
        assert!(!t.contains("tok-abcdef"), "{t}");
        assert!(t.contains("POST https://api.test/users"));
        assert!(t.contains("{\"ok\":true}"));
    }

    #[test]
    fn wire_request_drops_client_headers_and_masks() {
        let e = ex("https://api.test/users", Some(200));
        let r = wire_request(&e, Some(&Masker::new(&[], STARS)));
        assert_eq!(r.method, "POST");
        assert!(r.headers.iter().all(|h| h.key != "Host"));
        assert_eq!(r.headers[0].value, "Bearer ***");
        assert!(matches!(r.body, Body::Raw { .. }));
        // With the editor's request kept, Restore uses it as written.
        let mut e2 = e.clone();
        e2.source_request = Some(Box::new(Request::new("Mine", "GET", "{{base}}/x")));
        assert_eq!(request_of(&e2).url, "{{base}}/x");
    }

    #[test]
    fn clock_is_local_time() {
        assert_eq!(clock(3_600_000 + 61_001, 0), "01:01:01.001");
        assert_eq!(clock(0, 120), "02:00:00.000");
    }
}
