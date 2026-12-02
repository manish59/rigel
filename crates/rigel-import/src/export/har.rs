//! Export to HAR 1.2.
//!
//! [`har`] writes captured traffic (history export); [`har_collection`]
//! writes a collection's requests with empty responses.

use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use rigel_engine::http::{HttpResponse, PreparedBody, PreparedRequest};
use rigel_model::{Body, Collection};
use serde_json::{Map, Value, json};

/// Serialize request/response pairs as a HAR 1.2 document (timestamped now).
pub fn har(entries: &[(PreparedRequest, HttpResponse)]) -> String {
    har_at(entries, now_ms())
}

/// Like [`har`] with an explicit start time (Unix epoch milliseconds).
pub fn har_at(entries: &[(PreparedRequest, HttpResponse)], started_ms: u64) -> String {
    let started = iso8601(started_ms);
    let list: Vec<Value> = entries
        .iter()
        .map(|(req, res)| entry(req, res, &started))
        .collect();
    document(list)
}

/// Serialize a collection's requests as HAR entries with empty responses.
///
/// `{{variables}}` stay unresolved; disabled headers and params are skipped.
pub fn har_collection(c: &Collection) -> String {
    let started = iso8601(now_ms());
    let list: Vec<Value> = c
        .flatten()
        .into_iter()
        .map(|(_, item)| {
            let r = &item.request;
            let mut url = r.url.clone();
            let q: Vec<String> = r
                .params
                .iter()
                .filter(|p| p.enabled)
                .map(|p| format!("{}={}", p.key, p.value))
                .collect();
            if !q.is_empty() {
                url.push('?');
                url.push_str(&q.join("&"));
            }
            let headers: Vec<Value> = r
                .headers
                .iter()
                .filter(|h| h.enabled)
                .map(|h| json!({"name": h.key, "value": h.value}))
                .collect();
            let post = match &r.body {
                Body::None => None,
                Body::Json { text } => Some(json!({"mimeType": "application/json", "text": text})),
                Body::Raw { text, content_type } => Some(json!({
                    "mimeType": content_type.as_deref().unwrap_or("text/plain"),
                    "text": text,
                })),
                Body::FormUrlencoded { fields } => {
                    let params: Vec<Value> = fields
                        .iter()
                        .filter(|f| f.enabled)
                        .map(|f| json!({"name": f.key, "value": f.value}))
                        .collect();
                    Some(json!({"mimeType": "application/x-www-form-urlencoded", "params": params}))
                }
                Body::Multipart { parts } => {
                    let params: Vec<Value> = parts
                        .iter()
                        .filter(|p| p.enabled)
                        .flat_map(|p| -> Vec<Value> {
                            let ct = p.content_type.as_deref();
                            let one = |mut v: Value| {
                                if let Some(ct) = ct {
                                    v["contentType"] = ct.into();
                                }
                                v
                            };
                            if p.file.is_none() {
                                return vec![one(json!({"name": p.key, "value": p.value}))];
                            }
                            p.all_files()
                                .map(|f| {
                                    let name = p.file_name.as_deref().unwrap_or(f);
                                    one(json!({"name": p.key, "fileName": name}))
                                })
                                .collect()
                        })
                        .collect();
                    Some(json!({"mimeType": "multipart/form-data", "params": params}))
                }
                Body::Graphql { query, variables } => {
                    let vars: Value = variables
                        .as_deref()
                        .and_then(|v| serde_json::from_str(v).ok())
                        .unwrap_or(Value::Null);
                    let text = json!({"query": query, "variables": vars}).to_string();
                    Some(json!({"mimeType": "application/json", "text": text}))
                }
                Body::Binary { path, content_type } => Some(json!({
                    "mimeType": content_type.as_deref().unwrap_or("application/octet-stream"),
                    "text": "",
                    "comment": format!("file: {path}"),
                })),
            };
            let mut req = Map::new();
            req.insert("method".into(), r.method.clone().into());
            req.insert("url".into(), url.clone().into());
            req.insert("httpVersion".into(), "HTTP/1.1".into());
            req.insert("cookies".into(), json!([]));
            req.insert("headers".into(), Value::Array(headers));
            req.insert("queryString".into(), query_string(&url));
            req.insert("headersSize".into(), (-1).into());
            req.insert("bodySize".into(), (-1).into());
            if let Some(p) = post {
                req.insert("postData".into(), p);
            }
            json!({
                "startedDateTime": started,
                "time": 0,
                "request": req,
                "response": {
                    "status": 0, "statusText": "", "httpVersion": "HTTP/1.1",
                    "cookies": [], "headers": [],
                    "content": {"size": 0, "mimeType": "x-unknown"},
                    "redirectURL": "", "headersSize": -1, "bodySize": -1,
                },
                "cache": {},
                "timings": {"send": -1, "wait": -1, "receive": -1},
                "comment": r.name,
            })
        })
        .collect();
    document(list)
}

fn document(entries: Vec<Value>) -> String {
    let doc = json!({"log": {
        "version": "1.2",
        "creator": {"name": "Rigel", "version": env!("CARGO_PKG_VERSION")},
        "entries": entries,
    }});
    serde_json::to_string_pretty(&doc).unwrap_or_default()
}

fn entry(req: &PreparedRequest, res: &HttpResponse, started: &str) -> Value {
    let content_type = header(&req.headers, "content-type");
    let mut r = Map::new();
    r.insert("method".into(), req.method.clone().into());
    r.insert("url".into(), req.url.clone().into());
    r.insert("httpVersion".into(), version(&res.http_version).into());
    r.insert("cookies".into(), request_cookies(&req.headers));
    r.insert("headers".into(), headers(&req.headers));
    r.insert("queryString".into(), query_string(&req.url));
    r.insert("headersSize".into(), (-1).into());
    let body_size = match &req.body {
        PreparedBody::None => 0,
        PreparedBody::Bytes(b) => b.len() as i64,
        PreparedBody::Multipart(parts) => parts.iter().map(|p| p.size() as i64).sum(),
        PreparedBody::File { len, .. } => *len as i64,
    };
    r.insert("bodySize".into(), body_size.into());
    match &req.body {
        PreparedBody::None => {}
        PreparedBody::File { path, .. } => {
            let mut pd = Map::new();
            pd.insert(
                "mimeType".into(),
                content_type.unwrap_or("application/octet-stream").into(),
            );
            pd.insert("text".into(), String::new().into());
            pd.insert("comment".into(), format!("file: {}", path.display()).into());
            r.insert("postData".into(), Value::Object(pd));
        }
        PreparedBody::Bytes(b) => {
            let mime = content_type.unwrap_or("");
            let text = String::from_utf8_lossy(b);
            let mut pd = Map::new();
            pd.insert("mimeType".into(), mime.into());
            if mime.starts_with("application/x-www-form-urlencoded") {
                let params: Vec<Value> = url::form_urlencoded::parse(b)
                    .map(|(k, v)| json!({"name": k, "value": v}))
                    .collect();
                pd.insert("params".into(), Value::Array(params));
            }
            pd.insert("text".into(), text.into_owned().into());
            r.insert("postData".into(), Value::Object(pd));
        }
        PreparedBody::Multipart(parts) => {
            let params: Vec<Value> = parts
                .iter()
                .map(|p| {
                    let mut m = Map::new();
                    m.insert("name".into(), p.key.clone().into());
                    if let Some(f) = &p.file_name {
                        m.insert("fileName".into(), f.clone().into());
                    }
                    if let Some(ct) = &p.content_type {
                        m.insert("contentType".into(), ct.clone().into());
                    }
                    if let Ok(s) = std::str::from_utf8(&p.value) {
                        m.insert("value".into(), s.into());
                    }
                    Value::Object(m)
                })
                .collect();
            r.insert(
                "postData".into(),
                json!({
                    "mimeType": content_type.unwrap_or("multipart/form-data"),
                    "params": params,
                }),
            );
        }
    }

    let mime = header(&res.headers, "content-type").unwrap_or("");
    let mut content = Map::new();
    content.insert("size".into(), res.body.len().into());
    content.insert("mimeType".into(), mime.into());
    match std::str::from_utf8(&res.body) {
        Ok(s) => {
            content.insert("text".into(), s.into());
        }
        Err(_) => {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&res.body);
            content.insert("text".into(), b64.into());
            content.insert("encoding".into(), "base64".into());
        }
    }
    let total = res.timing.total_ms;
    let wait = res.timing.headers_ms.min(total);
    json!({
        "startedDateTime": started,
        "time": total,
        "request": r,
        "response": {
            "status": res.status,
            "statusText": res.status_text,
            "httpVersion": version(&res.http_version),
            "cookies": response_cookies(&res.headers),
            "headers": headers(&res.headers),
            "content": content,
            "redirectURL": header(&res.headers, "location").unwrap_or(""),
            "headersSize": -1,
            "bodySize": res.body.len(),
        },
        "cache": {},
        "timings": {
            "blocked": -1, "dns": -1, "connect": -1, "ssl": -1,
            "send": 0, "wait": wait, "receive": total - wait,
        },
    })
}

fn version(v: &str) -> &str {
    if v.is_empty() { "HTTP/1.1" } else { v }
}

fn header<'a>(list: &'a [rigel_script::Header], name: &str) -> Option<&'a str> {
    list.iter()
        .find(|h| h.key.eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

fn headers(list: &[rigel_script::Header]) -> Value {
    Value::Array(
        list.iter()
            .map(|h| json!({"name": h.key, "value": h.value}))
            .collect(),
    )
}

fn request_cookies(list: &[rigel_script::Header]) -> Value {
    let mut out = Vec::new();
    for h in list.iter().filter(|h| h.key.eq_ignore_ascii_case("cookie")) {
        for pair in h.value.split(';') {
            if let Some((k, v)) = pair.trim().split_once('=') {
                out.push(json!({"name": k, "value": v}));
            }
        }
    }
    Value::Array(out)
}

fn response_cookies(list: &[rigel_script::Header]) -> Value {
    let mut out = Vec::new();
    for h in list
        .iter()
        .filter(|h| h.key.eq_ignore_ascii_case("set-cookie"))
    {
        let first = h.value.split(';').next().unwrap_or("");
        if let Some((k, v)) = first.trim().split_once('=') {
            out.push(json!({"name": k, "value": v}));
        }
    }
    Value::Array(out)
}

fn query_string(url: &str) -> Value {
    let q = url
        .split('#')
        .next()
        .and_then(|u| u.split_once('?'))
        .map_or("", |(_, q)| q);
    Value::Array(
        url::form_urlencoded::parse(q.as_bytes())
            .map(|(k, v)| json!({"name": k, "value": v}))
            .collect(),
    )
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// `2024-01-02T03:04:05.678Z` from Unix epoch milliseconds.
fn iso8601(ms: u64) -> String {
    let secs = ms / 1000;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        ms % 1000
    )
}

#[cfg(test)]
mod tests {
    use super::iso8601;

    #[test]
    fn timestamps() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso8601(1_709_164_800_123), "2024-02-29T00:00:00.123Z");
    }
}
