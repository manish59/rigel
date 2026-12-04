//! HAR 1.2 export (<http://www.softwareishard.com/blog/har-12-spec/>).
//!
//! Exports are always masked (see [`super::mask`]). Text bodies are written
//! as text, binary ones base64-encoded (`content.encoding = "base64"`).
//! Rigel-specific fields use the spec's `_` prefix (`_error`, `_source`,
//! `_truncated`).

use base64::Engine as _;
use serde_json::{Value, json};

use super::mask::{Masker, STARS};
use super::{BodyData, Exchange};

/// Value of `log.creator.name`.
pub const CREATOR: &str = "Rigel";

fn headers_json(h: &[rigel_script::Header]) -> Value {
    Value::Array(
        h.iter()
            .map(|h| json!({ "name": h.key, "value": h.value }))
            .collect(),
    )
}

fn mime_of(headers: &[rigel_script::Header]) -> String {
    headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case("content-type"))
        .map(|h| h.value.clone())
        .unwrap_or_default()
}

fn query_of(url: &str) -> Value {
    let pairs = url::Url::parse(url)
        .map(|u| {
            u.query_pairs()
                .map(|(k, v)| json!({ "name": k, "value": v }))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Value::Array(pairs)
}

/// `(text, encoding)` of a body: UTF-8 as is, anything else base64.
fn body_text(b: &BodyData) -> (String, Option<&'static str>) {
    match std::str::from_utf8(&b.bytes) {
        Ok(t) => (t.to_owned(), None),
        Err(_) => (
            base64::engine::general_purpose::STANDARD.encode(&b.bytes),
            Some("base64"),
        ),
    }
}

fn ms(v: f64) -> f64 {
    (v.max(0.0) * 1000.0).round() / 1000.0
}

/// One HAR entry for an (already masked) exchange.
fn entry(ex: &Exchange) -> Value {
    let req_mime = mime_of(&ex.request_headers);
    let mut request = json!({
        "method": ex.method,
        "url": ex.url,
        "httpVersion": ex.response.as_ref().map_or("HTTP/1.1".to_owned(), |r| r.http_version.clone()),
        "cookies": [],
        "headers": headers_json(&ex.request_headers),
        "queryString": query_of(&ex.url),
        "headersSize": -1,
        "bodySize": if ex.request_body.size == 0 && ex.request_body.bytes.is_empty() { 0 } else { ex.request_body.size as i64 },
    });
    if ex.request_body.size > 0 || !ex.request_body.bytes.is_empty() {
        let (text, _) = body_text(&ex.request_body);
        request["postData"] = json!({ "mimeType": req_mime, "params": [], "text": text });
        if let Some(n) = &ex.request_body.note {
            request["postData"]["comment"] = json!(n);
        }
    }
    let t = &ex.timings;
    let (dns, connect, ssl) = if t.reused {
        (-1.0, -1.0, -1.0)
    } else {
        (ms(t.dns), ms(t.connect + t.tls), ms(t.tls))
    };
    let receive = ms(t.receive);
    let pre = dns.max(0.0) + connect.max(0.0);
    let wait = ms((t.total - pre - receive).max(0.0));
    let time = ms(pre + wait + receive);
    let response = match &ex.response {
        Some(r) => {
            let (text, enc) = body_text(&r.body);
            let mut content = json!({
                "size": r.body.size,
                "mimeType": mime_of(&r.headers),
                "text": text,
            });
            if let Some(e) = enc {
                content["encoding"] = json!(e);
            }
            if r.body.truncated() {
                content["_truncated"] = json!(true);
                content["comment"] = json!(format!(
                    "body truncated to {} of {} bytes",
                    r.body.bytes.len(),
                    r.body.size
                ));
            }
            json!({
                "status": r.status,
                "statusText": r.status_text,
                "httpVersion": r.http_version,
                "cookies": [],
                "headers": headers_json(&r.headers),
                "content": content,
                "redirectURL": r.header("location").unwrap_or(""),
                "headersSize": -1,
                "bodySize": r.body.size,
            })
        }
        None => json!({
            "status": 0,
            "statusText": "",
            "httpVersion": "",
            "cookies": [],
            "headers": [],
            "content": { "size": 0, "mimeType": "x-unknown", "text": "" },
            "redirectURL": "",
            "headersSize": -1,
            "bodySize": -1,
        }),
    };
    let mut e = json!({
        "startedDateTime": crate::vars::iso8601(ex.started_ms as i64),
        "time": time,
        "request": request,
        "response": response,
        "cache": {},
        "timings": {
            "blocked": -1,
            "dns": dns,
            "connect": connect,
            "send": 0,
            "wait": wait,
            "receive": receive,
            "ssl": ssl,
        },
        "_source": ex.source.label(),
    });
    if let Some(err) = &ex.error {
        e["_error"] = json!(err);
    }
    if !ex.redirects.is_empty() {
        e["_redirects"] = json!(ex.redirects);
    }
    e
}

/// A HAR 1.2 document for `exchanges`, masked with each exchange's known
/// secrets plus `extra_secrets` (exports are never unmasked).
pub fn to_har(exchanges: &[Exchange], extra_secrets: &[String]) -> Value {
    let entries: Vec<Value> = exchanges
        .iter()
        .map(|ex| {
            let mut secrets = ex.secrets.clone();
            secrets.extend(extra_secrets.iter().cloned());
            entry(&Masker::new(&secrets, STARS).exchange(ex))
        })
        .collect();
    json!({
        "log": {
            "version": "1.2",
            "creator": { "name": CREATOR, "version": env!("CARGO_PKG_VERSION") },
            "pages": [],
            "entries": entries,
        }
    })
}

/// Write [`to_har`] to `path` (atomically: a temp file, then rename).
pub fn write_har(
    path: &std::path::Path,
    exchanges: &[Exchange],
    extra_secrets: &[String],
) -> std::io::Result<()> {
    let doc = to_har(exchanges, extra_secrets);
    let tmp = path.with_extension("har.tmp");
    {
        let f = std::fs::File::create(&tmp)?;
        let mut w = std::io::BufWriter::new(f);
        serde_json::to_writer_pretty(&mut w, &doc)?;
        std::io::Write::flush(&mut w)?;
    }
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::super::{ResponseData, Timings};
    use super::*;
    use bytes::Bytes;
    use rigel_script::Header;

    fn h(k: &str, v: &str) -> Header {
        Header {
            key: k.into(),
            value: v.into(),
        }
    }

    fn sample() -> Exchange {
        Exchange {
            id: 1,
            started_ms: 1_700_000_000_123,
            method: "POST".into(),
            url: "https://api.test/users?page=2&q=a%20b".into(),
            final_url: "https://api.test/users?page=2&q=a%20b".into(),
            request_headers: vec![
                h("Content-Type", "application/json"),
                h("Authorization", "Bearer secret-token-1"),
            ],
            request_body: BodyData::full(Bytes::from_static(br#"{"name":"ann"}"#)),
            response: Some(ResponseData {
                status: 201,
                status_text: "Created".into(),
                http_version: "HTTP/1.1".into(),
                headers: vec![h("Content-Type", "application/json")],
                body: BodyData::full(Bytes::from_static(br#"{"id":7}"#)),
            }),
            timings: Timings {
                dns: 1.0,
                connect: 2.0,
                tls: 3.0,
                wait: 10.0,
                receive: 4.0,
                total: 20.0,
                reused: false,
            },
            ..Default::default()
        }
    }

    #[test]
    fn har_has_every_required_field() {
        let doc = to_har(&[sample()], &[]);
        let log = &doc["log"];
        assert_eq!(log["version"], "1.2");
        assert_eq!(log["creator"]["name"], "Rigel");
        assert!(log["creator"]["version"].is_string());
        let e = &log["entries"][0];
        assert_eq!(e["startedDateTime"], "2023-11-14T22:13:20.123Z");
        assert!(e["time"].is_number());
        for k in [
            "method",
            "url",
            "httpVersion",
            "cookies",
            "headers",
            "queryString",
            "headersSize",
            "bodySize",
        ] {
            assert!(!e["request"][k].is_null(), "request.{k}");
        }
        assert_eq!(e["request"]["queryString"][1]["value"], "a b");
        assert_eq!(e["request"]["postData"]["mimeType"], "application/json");
        assert_eq!(e["request"]["postData"]["text"], r#"{"name":"ann"}"#);
        for k in [
            "status",
            "statusText",
            "httpVersion",
            "cookies",
            "headers",
            "content",
            "redirectURL",
            "headersSize",
            "bodySize",
        ] {
            assert!(!e["response"][k].is_null(), "response.{k}");
        }
        let c = &e["response"]["content"];
        assert_eq!(c["size"], 8);
        assert_eq!(c["mimeType"], "application/json");
        assert_eq!(c["text"], r#"{"id":7}"#);
        let t = &e["timings"];
        for k in [
            "blocked", "dns", "connect", "send", "wait", "receive", "ssl",
        ] {
            assert!(t[k].is_number(), "timings.{k}");
        }
        // `time` is the sum of the non-negative phases.
        let sum: f64 = ["dns", "connect", "send", "wait", "receive"]
            .iter()
            .map(|k| t[k].as_f64().unwrap().max(0.0))
            .sum();
        assert!((e["time"].as_f64().unwrap() - sum).abs() < 0.01);
        assert!(e["cache"].is_object());
    }

    #[test]
    fn har_is_masked_and_encodes_binary() {
        let mut ex = sample();
        ex.response.as_mut().unwrap().body = BodyData::full(Bytes::from_static(&[0xff, 0, 1]));
        ex.secrets = vec!["ann-secret".into()];
        ex.request_body = BodyData::full(Bytes::from_static(br#"{"pw":"ann-secret"}"#));
        let doc = to_har(&[ex], &[]);
        let s = doc.to_string();
        assert!(!s.contains("secret-token-1"), "{s}");
        assert!(!s.contains("ann-secret"), "{s}");
        let c = &doc["log"]["entries"][0]["response"]["content"];
        assert_eq!(c["encoding"], "base64");
        assert_eq!(c["text"], "/wAB");
    }

    #[test]
    fn failed_exchange_has_a_placeholder_response() {
        let mut ex = sample();
        ex.response = None;
        ex.error = Some("connection refused".into());
        let doc = to_har(&[ex], &[]);
        let e = &doc["log"]["entries"][0];
        assert_eq!(e["response"]["status"], 0);
        assert_eq!(e["_error"], "connection refused");
        assert!(e["response"]["content"]["size"].is_number());
    }
}
