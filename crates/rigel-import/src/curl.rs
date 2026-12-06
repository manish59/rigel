//! cURL command lines (as copied from browser dev tools or docs).
//!
//! SPEC: docs/tasks/import-curl.md

use std::collections::HashSet;

use rigel_model::{Auth, Body, Item, KeyValue, MultipartPart, Request, RequestItem, fs::slugify};

use crate::{ImportError, Imported, Importer, empty_collection};

/// Importer for one or more `curl` command lines.
pub struct CurlImporter;

impl Importer for CurlImporter {
    fn id(&self) -> &'static str {
        "curl"
    }

    fn detect(&self, input: &str) -> bool {
        // Skip leading comment lines (`#!/bin/sh`, exported headers).
        let mut s = input.trim_start();
        while s.starts_with('#') {
            s = s.split_once('\n').map_or("", |(_, rest)| rest.trim_start());
        }
        let s = s.strip_prefix("$ ").unwrap_or(s);
        s.starts_with("curl ") || s.starts_with("curl.exe ")
    }

    fn import(&self, input: &str) -> Result<Imported, ImportError> {
        let (text, cmd_mode) = join_continuations(input);
        let tokens = tokenize(&text, cmd_mode);
        let mut warnings = Vec::new();
        let mut collection = empty_collection("Imported from cURL");
        let mut used = HashSet::new();

        for segment in tokens.split(|t| matches!(t, Tok::Sep)) {
            let mut words: Vec<&str> = segment
                .iter()
                .filter_map(|t| match t {
                    Tok::Word(w) => Some(w.as_str()),
                    Tok::Sep => None,
                })
                .collect();
            if words.first() == Some(&"$") {
                words.remove(0);
            }
            if !matches!(words.first(), Some(&"curl") | Some(&"curl.exe")) {
                continue;
            }
            let Some(mut request) = parse_command(&words[1..], &mut warnings) else {
                continue;
            };
            request.seq = collection.root.items.len() as u32;
            let base = slugify(&request.name);
            let base = if base.is_empty() {
                "request".to_string()
            } else {
                base
            };
            let mut path = format!("{base}.req.toml");
            let mut n = 2;
            while !used.insert(path.clone()) {
                path = format!("{base}-{n}.req.toml");
                n += 1;
            }
            collection
                .root
                .items
                .push(Item::Request(RequestItem { path, request }));
        }

        if collection.root.items.is_empty() {
            return Err(ImportError::Invalid {
                format: "curl",
                message: "no curl command found".into(),
            });
        }
        Ok(Imported {
            variables: Vec::new(),
            collection,
            warnings,
        })
    }
}

// ---------------------------------------------------------------------------
// Text pre-processing and tokenizing
// ---------------------------------------------------------------------------

/// Join line continuations (`\`, `^`, `` ` `` before a newline).
/// Returns the text and whether it looks like Windows cmd syntax.
fn join_continuations(input: &str) -> (String, bool) {
    let mut text = input.replace("\r\n", "\n");
    let cmd_mode = text.contains("^\n") || text.contains("^\"");
    if cmd_mode {
        // Chrome/Firefox "Copy as cURL (cmd)" escape sequences.
        text = text.replace("^\\^\"", "\\\"").replace("^\"", "\"");
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match (c, chars.get(i + 1).copied()) {
            ('\\', Some('\n')) => i += 2,
            ('\\', Some('\\')) => {
                out.push_str("\\\\");
                i += 2;
            }
            ('^' | '`', Some('\n')) => {
                out.push(' ');
                i += 2;
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    (out, cmd_mode)
}

#[derive(Debug, PartialEq)]
enum Tok {
    Word(String),
    /// Newline or an unquoted shell operator: ends the current command.
    Sep,
}

fn flush(toks: &mut Vec<Tok>, cur: &mut String, in_tok: &mut bool) {
    if *in_tok {
        toks.push(Tok::Word(std::mem::take(cur)));
        *in_tok = false;
    }
}

fn tokenize(text: &str, cmd: bool) -> Vec<Tok> {
    let chars: Vec<char> = text.chars().collect();
    let mut toks = Vec::new();
    let mut cur = String::new();
    let mut in_tok = false;
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        match c {
            '\n' | '|' | ';' | '&' | '>' => {
                flush(&mut toks, &mut cur, &mut in_tok);
                toks.push(Tok::Sep);
                i += 1;
            }
            c if c.is_whitespace() => {
                flush(&mut toks, &mut cur, &mut in_tok);
                i += 1;
            }
            '#' if !in_tok => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '\'' => {
                in_tok = true;
                i += 1;
                while i < chars.len() && chars[i] != '\'' {
                    cur.push(chars[i]);
                    i += 1;
                }
                i += 1;
            }
            '"' => {
                in_tok = true;
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    let d = chars[i];
                    match (d, chars.get(i + 1).copied()) {
                        ('\\', Some(e @ ('"' | '\\' | '$' | '`'))) => {
                            cur.push(e);
                            i += 2;
                        }
                        ('^', Some(e)) if cmd => {
                            cur.push(e);
                            i += 2;
                        }
                        _ => {
                            cur.push(d);
                            i += 1;
                        }
                    }
                }
                i += 1;
            }
            '$' if chars.get(i + 1) == Some(&'\'') => {
                in_tok = true;
                i = ansi_c(&chars, i + 2, &mut cur);
            }
            '\\' | '^' if (c == '^') == cmd => {
                // Shell backslash escape (bash) or cmd caret escape.
                in_tok = true;
                if let Some(&n) = chars.get(i + 1) {
                    cur.push(n);
                }
                i += 2;
            }
            _ => {
                in_tok = true;
                cur.push(c);
                i += 1;
            }
        }
    }
    flush(&mut toks, &mut cur, &mut in_tok);
    toks
}

/// Parse a `$'...'` body starting after the opening quote; returns the index
/// after the closing quote.
fn ansi_c(chars: &[char], mut i: usize, out: &mut String) -> usize {
    let digits = |start: usize, max: usize, radix: u32| -> (u32, usize) {
        let mut v = 0u32;
        let mut n = 0;
        while n < max {
            match chars.get(start + n).and_then(|c| c.to_digit(radix)) {
                Some(d) => {
                    v = v.wrapping_mul(radix).wrapping_add(d);
                    n += 1;
                }
                None => break,
            }
        }
        (v, n)
    };
    while i < chars.len() && chars[i] != '\'' {
        if chars[i] != '\\' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let Some(&e) = chars.get(i + 1) else {
            i += 1;
            continue;
        };
        i += 2;
        match e {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            'a' => out.push('\x07'),
            'b' => out.push('\x08'),
            'e' | 'E' => out.push('\x1b'),
            'f' => out.push('\x0c'),
            'v' => out.push('\x0b'),
            '\\' | '\'' | '"' | '?' => out.push(e),
            'x' | 'u' | 'U' => {
                let max = match e {
                    'x' => 2,
                    'u' => 4,
                    _ => 8,
                };
                let (v, n) = digits(i, max, 16);
                match (n > 0).then(|| char::from_u32(v)).flatten() {
                    Some(ch) => {
                        out.push(ch);
                        i += n;
                    }
                    None => {
                        out.push('\\');
                        out.push(e);
                    }
                }
            }
            '0'..='7' => {
                let (v, n) = digits(i, 2, 8);
                let v = e.to_digit(8).unwrap_or(0) * 8u32.pow(n as u32) + v;
                i += n;
                out.push(char::from_u32(v).unwrap_or('\u{fffd}'));
            }
            other => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    i + 1
}

// ---------------------------------------------------------------------------
// Command parsing
// ---------------------------------------------------------------------------

/// Short options that take a value.
const SHORT_VALUE: &str = "XHdFuAebmocwxTDEKQrzCtyYU";

/// Long options that take a value.
const LONG_VALUE: &[&str] = &[
    "request",
    "header",
    "data",
    "data-raw",
    "data-ascii",
    "data-binary",
    "data-urlencode",
    "json",
    "form",
    "form-string",
    "user",
    "user-agent",
    "referer",
    "cookie",
    "max-time",
    "url",
    "output",
    "cookie-jar",
    "proxy",
    "cert",
    "key",
    "cacert",
    "write-out",
    "connect-timeout",
    "retry",
    "upload-file",
    "dump-header",
    "config",
    "range",
    "resolve",
    "interface",
    "proxy-user",
    "oauth2-bearer",
    "max-redirs",
    "retry-delay",
    "retry-max-time",
    "limit-rate",
    "noproxy",
    "connect-to",
    "capath",
    "cert-type",
    "key-type",
];

/// Flags that are silently ignored.
const SILENT_SHORT: &str = "LsSviOfg";
const SILENT_LONG: &[&str] = &[
    "location",
    "compressed",
    "silent",
    "show-error",
    "verbose",
    "include",
    "http1.1",
    "http2",
    "remote-name",
    "fail",
    "globoff",
];

enum DataPiece {
    Raw(String),
    Field(String, String),
}

#[derive(Default)]
struct Parsed {
    url: Option<String>,
    extra_urls: Vec<String>,
    method: Option<String>,
    headers: Vec<KeyValue>,
    pieces: Vec<DataPiece>,
    binary_file: Option<String>,
    json: Option<String>,
    form: Vec<MultipartPart>,
    user: Option<String>,
    get: bool,
    head: bool,
    user_agent: Option<String>,
    referer: Option<String>,
    cookies: Vec<String>,
    insecure: bool,
    timeout_ms: Option<u64>,
}

fn parse_command(args: &[&str], warnings: &mut Vec<String>) -> Option<Request> {
    let mut p = Parsed::default();
    let mut i = 0;
    let mut only_args = false;
    while i < args.len() {
        let arg = args[i];
        i += 1;
        if only_args || arg == "-" || !arg.starts_with('-') {
            set_url(&mut p, arg, warnings);
            continue;
        }
        if arg == "--" {
            only_args = true;
            continue;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((n, v)) if LONG_VALUE.contains(&n) => (n, Some(v.to_string())),
                _ => (long, None),
            };
            if LONG_VALUE.contains(&name) {
                let value = match inline {
                    Some(v) => v,
                    None => match args.get(i) {
                        Some(v) => {
                            i += 1;
                            (*v).to_string()
                        }
                        None => {
                            warnings.push(format!("option --{name} is missing its value"));
                            continue;
                        }
                    },
                };
                apply_option(&mut p, name, value, warnings);
            } else {
                match name {
                    "get" => p.get = true,
                    "head" => p.head = true,
                    "insecure" => p.insecure = true,
                    n if SILENT_LONG.contains(&n) => {}
                    _ => warnings.push(format!("ignored option --{name}")),
                }
            }
            continue;
        }
        // Short option cluster, e.g. `-sSL`, `-XPOST`, `-HAccept:x`.
        let cluster: Vec<char> = arg[1..].chars().collect();
        let mut k = 0;
        while k < cluster.len() {
            let c = cluster[k];
            k += 1;
            if SHORT_VALUE.contains(c) {
                let rest: String = cluster[k..].iter().collect();
                let value = if !rest.is_empty() {
                    rest
                } else if let Some(v) = args.get(i) {
                    i += 1;
                    (*v).to_string()
                } else {
                    warnings.push(format!("option -{c} is missing its value"));
                    break;
                };
                match short_to_long(c) {
                    Some(name) => apply_option(&mut p, name, value, warnings),
                    None => warnings.push(format!("ignored option -{c}")),
                }
                break;
            }
            match c {
                'G' => p.get = true,
                'I' => p.head = true,
                'k' => p.insecure = true,
                c if SILENT_SHORT.contains(c) => {}
                c => warnings.push(format!("ignored option -{c}")),
            }
        }
    }
    build_request(p, warnings)
}

fn short_to_long(c: char) -> Option<&'static str> {
    Some(match c {
        'X' => "request",
        'H' => "header",
        'd' => "data",
        'F' => "form",
        'u' => "user",
        'A' => "user-agent",
        'e' => "referer",
        'b' => "cookie",
        'm' => "max-time",
        'o' => "output",
        _ => return None,
    })
}

fn set_url(p: &mut Parsed, url: &str, _warnings: &mut [String]) {
    if p.url.is_none() {
        p.url = Some(url.to_string());
    } else {
        p.extra_urls.push(url.to_string());
    }
}

fn looks_like_url(s: &str) -> bool {
    s.contains("://") || s.contains('.') || s.contains('/')
}

fn apply_option(p: &mut Parsed, name: &str, value: String, w: &mut Vec<String>) {
    match name {
        "request" => p.method = Some(value.to_uppercase()),
        "url" => set_url(p, &value, w),
        "header" => add_header(p, &value, w),
        "data" | "data-ascii" => match value.strip_prefix('@') {
            Some(f) => w.push(format!("ignored data file @{f} (file data not imported)")),
            None => p.pieces.push(DataPiece::Raw(value)),
        },
        "data-raw" => p.pieces.push(DataPiece::Raw(value)),
        "data-binary" => match value.strip_prefix('@') {
            Some(f) => p.binary_file = Some(f.to_string()),
            None => p.pieces.push(DataPiece::Raw(value)),
        },
        "data-urlencode" => {
            if let Some((k, v)) = value.split_once('=') {
                p.pieces
                    .push(DataPiece::Field(k.to_string(), v.to_string()));
            } else if value.contains('@') {
                w.push(format!("ignored --data-urlencode file reference {value}"));
            } else {
                p.pieces.push(DataPiece::Field(String::new(), value));
            }
        }
        "json" => {
            if value.starts_with('@') {
                w.push(format!("ignored --json file reference {value}"));
            } else {
                p.json.get_or_insert_with(String::new).push_str(&value);
            }
        }
        "form" | "form-string" => add_form(p, &value, name == "form", w),
        "user" => p.user = Some(value),
        "user-agent" => p.user_agent = Some(value),
        "referer" => p.referer = Some(value),
        "cookie" => {
            if value.contains('=') {
                p.cookies.push(value);
            } else {
                w.push(format!("ignored cookie file {value}"));
            }
        }
        "max-time" => match value.parse::<f64>() {
            Ok(s) if s.is_finite() && s >= 0.0 => p.timeout_ms = Some((s * 1000.0).round() as u64),
            _ => w.push(format!("invalid --max-time value {value}")),
        },
        "output" => {}
        other => w.push(format!("ignored option --{other}")),
    }
}

fn add_header(p: &mut Parsed, raw: &str, w: &mut Vec<String>) {
    if let Some((k, v)) = raw.split_once(':') {
        p.headers.push(KeyValue::new(k.trim(), v.trim()));
    } else if let Some(k) = raw.strip_suffix(';') {
        p.headers.push(KeyValue::new(k.trim(), ""));
    } else {
        w.push(format!("ignored malformed header {raw:?}"));
    }
}

fn add_form(p: &mut Parsed, raw: &str, interpret: bool, w: &mut Vec<String>) {
    let Some((key, value)) = raw.split_once('=') else {
        w.push(format!("ignored malformed form field {raw:?}"));
        return;
    };
    let mut value = value.to_string();
    let mut content_type = None;
    let mut file_name = None;
    let mut headers = Vec::new();
    if interpret {
        let cut = [";type=", ";filename=", ";headers=", ";encoder="]
            .iter()
            .filter_map(|m| value.find(m))
            .min();
        if let Some(pos) = cut {
            let opts = value.split_off(pos);
            for opt in opts.split(';').filter(|o| !o.is_empty()) {
                match opt.split_once('=') {
                    Some(("type", v)) => content_type = Some(v.trim_matches('"').to_owned()),
                    Some(("filename", v)) => file_name = Some(v.trim_matches('"').to_owned()),
                    Some(("headers", v)) => {
                        if let Some((k, hv)) = v.trim_matches('"').split_once(':') {
                            headers.push(KeyValue::new(k.trim(), hv.trim()));
                        }
                    }
                    _ => w.push(format!("ignored form field option {opt:?}")),
                }
            }
        }
    }
    let file = if interpret {
        value
            .strip_prefix('@')
            .or_else(|| value.strip_prefix('<'))
            .map(str::to_string)
    } else {
        None
    };
    let mut part = MultipartPart::text(key, if file.is_some() { String::new() } else { value });
    if let Some(list) = file {
        // curl accepts `@a.png,b.png` for several files under one key.
        let mut files = list.split(',').map(str::to_owned);
        part.file = files.next();
        part.more_files = files.collect();
    }
    part.content_type = content_type;
    part.file_name = file_name;
    part.headers = headers;
    p.form.push(part);
}

fn has_header(headers: &[KeyValue], name: &str) -> bool {
    headers.iter().any(|h| h.key.eq_ignore_ascii_case(name))
}

fn build_request(mut p: Parsed, warnings: &mut Vec<String>) -> Option<Request> {
    let Some(mut url) = p.url.take() else {
        warnings.push("curl command without a URL was skipped".into());
        return None;
    };
    let mut extras = std::mem::take(&mut p.extra_urls);
    if !looks_like_url(&url)
        && let Some(pos) = extras.iter().position(|u| looks_like_url(u))
    {
        std::mem::swap(&mut url, &mut extras[pos]);
    }
    for u in extras {
        warnings.push(format!("ignored extra URL {u}"));
    }

    let content_type = p
        .headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case("content-type"))
        .map(|h| h.value.to_ascii_lowercase());

    let mut params = Vec::new();
    let mut body = Body::None;

    if p.get {
        for piece in std::mem::take(&mut p.pieces) {
            match piece {
                DataPiece::Raw(s) => params.extend(split_pairs(&s, str::to_string)),
                DataPiece::Field(k, v) => {
                    params.push(KeyValue::new(percent_encode(&k), percent_encode(&v)))
                }
            }
        }
    } else if !p.form.is_empty() {
        body = Body::Multipart {
            parts: std::mem::take(&mut p.form),
        };
    } else if let Some(text) = p.json.take() {
        body = Body::Json { text };
        if !has_header(&p.headers, "content-type") {
            p.headers
                .push(KeyValue::new("Content-Type", "application/json"));
        }
        if !has_header(&p.headers, "accept") {
            p.headers.push(KeyValue::new("Accept", "application/json"));
        }
    } else if let Some(path) = p.binary_file.take() {
        let ct = p
            .headers
            .iter()
            .position(|h| h.key.eq_ignore_ascii_case("content-type"))
            .map(|n| p.headers.remove(n).value);
        body = Body::Binary {
            path,
            content_type: ct,
        };
    } else if !p.pieces.is_empty() {
        body = data_body(std::mem::take(&mut p.pieces), content_type.as_deref());
    }

    let method = if let Some(m) = p.method.take() {
        m
    } else if p.head {
        "HEAD".into()
    } else if p.get || body.is_none() {
        "GET".into()
    } else {
        "POST".into()
    };

    // Split the query string (dropping any fragment) into params.
    let url_no_frag = url.split('#').next().unwrap_or("");
    let (base, mut url_params) = match url_no_frag.split_once('?') {
        Some((b, q)) => (b.to_string(), split_pairs(q, str::to_string)),
        None => (url_no_frag.to_string(), Vec::new()),
    };
    url_params.append(&mut params);

    let auth = match p.user.take() {
        Some(user) => {
            let (username, password) = user.split_once(':').unwrap_or((user.as_str(), ""));
            Auth::Basic {
                username: username.to_string(),
                password: password.to_string(),
            }
        }
        None => Auth::Inherit,
    };

    if let Some(ua) = p.user_agent.take()
        && !has_header(&p.headers, "user-agent")
    {
        p.headers.push(KeyValue::new("User-Agent", ua));
    }
    if let Some(r) = p.referer.take()
        && !has_header(&p.headers, "referer")
    {
        p.headers.push(KeyValue::new("Referer", r));
    }
    if !p.cookies.is_empty() && !has_header(&p.headers, "cookie") {
        p.headers
            .push(KeyValue::new("Cookie", p.cookies.join("; ")));
    }

    let name = format!("{} {}", method, url_path(&base));
    let mut req = Request::new(name, method, base);
    req.params = url_params;
    req.headers = p.headers;
    req.body = body;
    req.auth = auth;
    req.settings.verify_tls = !p.insecure;
    req.settings.timeout_ms = p.timeout_ms;
    Some(req)
}

fn url_path(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    match rest.find('/') {
        Some(i) => rest[i..].to_string(),
        None => "/".into(),
    }
}

/// Split `a=1&b=2` into key/values, applying `decode` to both sides.
fn split_pairs(s: &str, decode: fn(&str) -> String) -> Vec<KeyValue> {
    s.split('&')
        .filter(|part| !part.is_empty())
        .map(|part| match part.split_once('=') {
            Some((k, v)) => KeyValue::new(decode(k), decode(v)),
            None => KeyValue::new(decode(part), ""),
        })
        .collect()
}

fn data_body(pieces: Vec<DataPiece>, content_type: Option<&str>) -> Body {
    if pieces.iter().all(|p| matches!(p, DataPiece::Raw(_))) {
        let joined = pieces
            .into_iter()
            .filter_map(|p| match p {
                DataPiece::Raw(s) => Some(s),
                DataPiece::Field(..) => None,
            })
            .collect::<Vec<_>>()
            .join("&");
        let is_json_ct = content_type.is_some_and(|c| c.contains("json"));
        let looks_json = matches!(
            serde_json::from_str::<serde_json::Value>(&joined),
            Ok(serde_json::Value::Object(_) | serde_json::Value::Array(_))
        );
        if is_json_ct || looks_json {
            return Body::Json { text: joined };
        }
        if !joined.is_empty() && joined.split('&').all(|p| p.contains('=')) {
            return Body::FormUrlencoded {
                fields: split_pairs(&joined, form_decode),
            };
        }
        return Body::Raw {
            text: joined,
            content_type: None,
        };
    }
    let mut fields = Vec::new();
    for piece in pieces {
        match piece {
            DataPiece::Raw(s) => fields.extend(split_pairs(&s, form_decode)),
            DataPiece::Field(k, v) => fields.push(KeyValue::new(k, v)),
        }
    }
    Body::FormUrlencoded { fields }
}

/// Percent-decode; malformed sequences are kept as-is.
fn percent_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let (Some(x), Some(y)) = (
                b.get(i + 1).and_then(|c| (*c as char).to_digit(16)),
                b.get(i + 2).and_then(|c| (*c as char).to_digit(16)),
            )
        {
            out.push((x * 16 + y) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Decode `application/x-www-form-urlencoded` text (`+` is a space).
fn form_decode(s: &str) -> String {
    percent_decode(&s.replace('+', " "))
}

/// Percent-encode everything except RFC 3986 unreserved characters.
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
