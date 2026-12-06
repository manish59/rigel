//! HAR 1.2 importer: browser/proxy captures become requests grouped by host.
//! Each entry's response becomes a saved example (so `rigel mock` can replay
//! the capture); `Set-Cookie` and other credential headers are not kept.

use base64::Engine;
use rigel_model::{Body, Example, Folder, Item, KeyValue, MultipartPart, Request, RequestItem};
use serde_json::Value;

use crate::{ImportError, Imported, Importer, empty_collection};

/// Importer for HAR 1.2 files (default options: keep everything).
pub struct HarImporter;

/// Options for [`import_with`].
#[derive(Debug, Clone, Copy, Default)]
pub struct HarOptions {
    /// Skip images, fonts, stylesheets, scripts and media (by response
    /// mime type or URL extension).
    pub drop_static: bool,
}

impl Importer for HarImporter {
    fn id(&self) -> &'static str {
        "har"
    }

    fn detect(&self, input: &str) -> bool {
        let head: String = input.chars().take(8192).collect();
        let t = head.trim_start();
        // A full HAR log, or a single HAR entry / request object (as browsers
        // and other tools copy them).
        (t.starts_with('{')
            && head.contains("\"log\"")
            && (head.contains("\"entries\"") || head.contains("\"creator\"")))
            || ((t.starts_with('{') || t.starts_with('['))
                && head.contains("\"httpVersion\"")
                && head.contains("\"method\"")
                && head.contains("\"url\""))
    }

    fn import(&self, input: &str) -> Result<Imported, ImportError> {
        import_with(input, HarOptions::default())
    }
}

fn invalid(message: impl Into<String>) -> ImportError {
    ImportError::Invalid {
        format: "har",
        message: message.into(),
    }
}

/// Hop-by-hop and connection-managed headers never worth replaying.
const SKIPPED_HEADERS: &[&str] = &[
    "host",
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "content-length",
];

const STATIC_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "svg", "ico", "webp", "avif", "bmp", "css", "js", "mjs", "map",
    "woff", "woff2", "ttf", "otf", "eot", "mp3", "mp4", "webm", "ogg", "wav", "wasm",
];

fn is_static(mime: &str, url: &str) -> bool {
    let mime = mime.split(';').next().unwrap_or("").trim().to_lowercase();
    if mime.starts_with("image/")
        || mime.starts_with("font/")
        || mime.starts_with("audio/")
        || mime.starts_with("video/")
        || matches!(
            mime.as_str(),
            "text/css"
                | "text/javascript"
                | "application/javascript"
                | "application/x-javascript"
                | "application/wasm"
                | "application/font-woff"
                | "application/font-woff2"
                | "application/vnd.ms-fontobject"
        )
    {
        return true;
    }
    let path = url.split(['?', '#']).next().unwrap_or("");
    path.rsplit('/')
        .next()
        .and_then(|f| f.rsplit_once('.'))
        .is_some_and(|(_, ext)| STATIC_EXTENSIONS.contains(&ext.to_lowercase().as_str()))
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Import HAR `input` with explicit options.
/// The entries of a HAR log, or a single entry, request or list of them wrapped as entries.
fn har_entries(doc: &Value) -> Result<Vec<Value>, ImportError> {
    let as_entry = |v: &Value| -> Option<Value> {
        if v.get("request").is_some() {
            Some(v.clone())
        } else if v.get("method").is_some() && v.get("url").is_some() {
            Some(serde_json::json!({ "request": v }))
        } else {
            None
        }
    };
    if let Some(e) = doc
        .get("log")
        .and_then(|l| l.get("entries"))
        .and_then(Value::as_array)
    {
        return Ok(e.clone());
    }
    if let Some(list) = doc.as_array() {
        let out: Vec<Value> = list.iter().filter_map(as_entry).collect();
        if !out.is_empty() {
            return Ok(out);
        }
    }
    as_entry(doc)
        .map(|e| vec![e])
        .ok_or_else(|| invalid("missing `log.entries` array"))
}

pub fn import_with(input: &str, opts: HarOptions) -> Result<Imported, ImportError> {
    let doc: Value = serde_json::from_str(input).map_err(|e| invalid(e.to_string()))?;
    let entries = har_entries(&doc)?;
    let entries = &entries;

    let mut warnings = Vec::new();
    let mut dropped_static = 0usize;
    let mut hosts: Vec<(String, Vec<Request>)> = Vec::new();
    for (n, e) in entries.iter().enumerate() {
        let Some(req) = e.get("request") else {
            warnings.push(format!("entry {}: no request, skipped", n + 1));
            continue;
        };
        let url = text(req, "url");
        let mime = e
            .get("response")
            .and_then(|r| r.get("content"))
            .map_or("", |c| text(c, "mimeType"));
        if opts.drop_static && is_static(mime, url) {
            dropped_static += 1;
            continue;
        }
        let host = url::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_else(|| "unknown".to_owned());
        let mut request = convert(req, url, n + 1, &mut warnings);
        if let Some(ex) = e.get("response").and_then(response_example) {
            request.examples.push(ex);
        }
        match hosts.iter_mut().find(|(h, _)| *h == host) {
            Some((_, list)) => list.push(request),
            None => hosts.push((host, vec![request])),
        }
    }
    if dropped_static > 0 {
        warnings.push(format!("{dropped_static} static asset request(s) skipped"));
    }

    let name = doc
        .get("log")
        .and_then(|l| l.get("pages"))
        .and_then(Value::as_array)
        .and_then(|p| p.first())
        .map(|p| text(p, "title"))
        .filter(|t| !t.is_empty())
        .unwrap_or("HAR import");
    let mut collection = empty_collection(name);
    for (i, (host, mut list)) in hosts.into_iter().enumerate() {
        for (j, r) in list.iter_mut().enumerate() {
            r.seq = j as u32 + 1;
        }
        collection.root.items.push(Item::Folder(Folder {
            name: host,
            seq: i as u32 + 1,
            path: String::new(),
            auth: rigel_model::Auth::Inherit,
            scripts: Default::default(),
            items: list
                .into_iter()
                .map(|request| {
                    Item::Request(RequestItem {
                        path: String::new(),
                        request,
                    })
                })
                .collect(),
        }));
    }
    Ok(Imported {
        variables: Vec::new(),
        collection,
        warnings,
    })
}

/// Response headers never kept in an example (credentials, framing).
const DROPPED_RESPONSE_HEADERS: &[&str] = &[
    "set-cookie",
    "set-cookie2",
    "authorization",
    "proxy-authorization",
    "cookie",
    "content-length",
    "content-encoding",
    "transfer-encoding",
    "connection",
    "keep-alive",
];

/// The captured response as an example; `None` for failed entries (status 0).
fn response_example(resp: &Value) -> Option<Example> {
    let status = resp
        .get("status")
        .and_then(Value::as_u64)
        .and_then(|s| u16::try_from(s).ok())
        .filter(|s| (100..=599).contains(s))?;
    let content = resp.get("content");
    let raw = content.map_or("", |c| text(c, "text"));
    let body = match content.map(|c| text(c, "encoding")) {
        Some("base64") => base64::engine::general_purpose::STANDARD
            .decode(raw.trim())
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .unwrap_or_default(),
        _ => raw.to_owned(),
    };
    let mime = content.map_or("", |c| text(c, "mimeType"));
    let mut headers: Vec<KeyValue> = resp
        .get("headers")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter(|h| {
                    let k = text(h, "name").to_ascii_lowercase();
                    !k.is_empty()
                        && !k.starts_with(':')
                        && !DROPPED_RESPONSE_HEADERS.contains(&k.as_str())
                })
                .map(|h| KeyValue::new(text(h, "name"), text(h, "value")))
                .collect()
        })
        .unwrap_or_default();
    // The type lives in a header (as Postman keeps it) so exports round-trip.
    let content_type = headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case("content-type"))
        .map(|h| h.value.clone())
        .or_else(|| {
            (!mime.is_empty()).then(|| {
                headers.push(KeyValue::new("Content-Type", mime));
                mime.to_owned()
            })
        });
    Some(Example {
        name: status.to_string(),
        status,
        headers,
        body,
        content_type,
        ..Default::default()
    })
}

fn convert(req: &Value, url: &str, n: usize, warnings: &mut Vec<String>) -> Request {
    let method = match text(req, "method") {
        "" => "GET".to_owned(),
        m => m.to_uppercase(),
    };
    let no_frag = url.split('#').next().unwrap_or(url);
    let (base, query) = match no_frag.split_once('?') {
        Some((b, q)) => (b, q),
        None => (no_frag, ""),
    };
    let params: Vec<KeyValue> = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => KeyValue::new(k, v),
            None => KeyValue::new(p, ""),
        })
        .collect();

    let path = url::Url::parse(url)
        .ok()
        .map(|u| u.path().to_owned())
        .unwrap_or_default();
    let name = format!("{method} {}", if path.is_empty() { "/" } else { &path });
    let mut r = Request::new(name, method, base);
    r.params = params;

    let mut has_cookie_header = false;
    if let Some(list) = req.get("headers").and_then(Value::as_array) {
        for h in list {
            let key = text(h, "name");
            let lower = key.to_ascii_lowercase();
            if key.is_empty() || key.starts_with(':') || SKIPPED_HEADERS.contains(&lower.as_str()) {
                continue;
            }
            has_cookie_header |= lower == "cookie";
            r.headers.push(KeyValue::new(key, text(h, "value")));
        }
    }
    if !has_cookie_header
        && let Some(cookies) = req.get("cookies").and_then(Value::as_array)
        && !cookies.is_empty()
    {
        let joined: Vec<String> = cookies
            .iter()
            .map(|c| format!("{}={}", text(c, "name"), text(c, "value")))
            .collect();
        r.headers.push(KeyValue::new("Cookie", joined.join("; ")));
    }

    if let Some(pd) = req.get("postData").filter(|p| p.is_object()) {
        let mime = text(pd, "mimeType");
        let lower = mime.to_ascii_lowercase();
        let params = pd.get("params").and_then(Value::as_array);
        let has_ct = r
            .headers
            .iter()
            .any(|h| h.key.eq_ignore_ascii_case("content-type"));
        r.body = if lower.starts_with("multipart/form-data") && params.is_some() {
            let parts = params
                .into_iter()
                .flatten()
                .map(|p| {
                    let file = p.get("fileName").and_then(Value::as_str);
                    if file.is_some() {
                        warnings.push(format!(
                            "entry {n}: file upload \"{}\" has no local file; the part references the recorded file name",
                            text(p, "name")
                        ));
                    }
                    let mut part = MultipartPart::text(text(p, "name"), text(p, "value"));
                    part.file = file.map(str::to_owned);
                    part.content_type = p
                        .get("contentType")
                        .and_then(Value::as_str)
                        .filter(|c| !c.is_empty())
                        .map(str::to_owned);
                    part
                })
                .collect();
            Body::Multipart { parts }
        } else if lower.starts_with("application/x-www-form-urlencoded") && params.is_some() {
            Body::FormUrlencoded {
                fields: params
                    .into_iter()
                    .flatten()
                    .map(|p| KeyValue::new(text(p, "name"), text(p, "value")))
                    .collect(),
            }
        } else {
            let body = text(pd, "text");
            if body.is_empty() && params.is_none() {
                Body::None
            } else if lower.contains("json") {
                Body::Json { text: body.into() }
            } else {
                Body::Raw {
                    text: body.into(),
                    content_type: (!has_ct && !mime.is_empty()).then(|| mime.to_owned()),
                }
            }
        };
        if matches!(r.body, Body::Multipart { .. }) {
            // The recorded header carries a stale boundary; the engine sets its own.
            r.headers
                .retain(|h| !h.key.eq_ignore_ascii_case("content-type"));
        }
    }
    r
}
