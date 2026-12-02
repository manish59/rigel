//! The standard HTTP fixture app: an echo server with authentication checks,
//! redirects, cookies, compression, delays and flaky endpoints.
//!
//! Credentials (all fixed so collections can hard-code them):
//!
//! | Scheme | Endpoint | Credentials |
//! |---|---|---|
//! | basic | `/auth/basic` | `admin` / `s3cret` |
//! | bearer | `/auth/bearer` | token `tkn-123` |
//! | API key | `/auth/apikey` | header `X-API-Key: k-123` or query `api_key=k-123` |
//! | digest | `/auth/digest`, `/auth/digest-sha256` | `digest-user` / `digest-pass`, realm `rigel` |
//! | OAuth 2 | `POST /oauth/token`, `GET /auth/oauth2` | client `cid` / `csecret`; user `ada` / `lovelace`; refresh `rt-1` |
//! | AWS SigV4 | `/auth/sigv4` | `AKIDEXAMPLE` / `wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY` (signature is verified) |
//! | JWT | `/auth/jwt` | HMAC secret `jwt-secret` (HS256/384/512, signature verified) |
//! | other | `/auth/echo` | echoes the `Authorization` header (NTLM, Hawk, OAuth 1, Akamai, ASAP) |

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use md5::Md5;
use serde_json::{Value, json};
use sha2::{Digest, Sha256, Sha384, Sha512};

macro_rules! hmac_alg {
    ($d:ty, $data:expr) => {{
        let mut m = <Hmac<$d> as KeyInit>::new_from_slice(JWT_SECRET.as_bytes()).expect("hmac key");
        m.update($data.as_bytes());
        m.finalize().into_bytes().to_vec()
    }};
}

use crate::http::{HttpServer, Req, Resp};

/// Basic auth user.
pub const BASIC_USER: &str = "admin";
/// Basic auth password.
pub const BASIC_PASS: &str = "s3cret";
/// Bearer token accepted by `/auth/bearer`.
pub const BEARER: &str = "tkn-123";
/// API key value.
pub const API_KEY: &str = "k-123";
/// Digest user.
pub const DIGEST_USER: &str = "digest-user";
/// Digest password.
pub const DIGEST_PASS: &str = "digest-pass";
/// OAuth client id.
pub const CLIENT_ID: &str = "cid";
/// OAuth client secret.
pub const CLIENT_SECRET: &str = "csecret";
/// SigV4 access key.
pub const AWS_KEY: &str = "AKIDEXAMPLE";
/// SigV4 secret key.
pub const AWS_SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";
/// JWT HMAC secret.
pub const JWT_SECRET: &str = "jwt-secret";

#[derive(Default)]
struct State {
    counters: HashMap<String, u32>,
    tokens: u32,
}

/// The running fixture app.
pub struct Fixture {
    /// The server (URL, request log).
    pub http: HttpServer,
}

impl std::ops::Deref for Fixture {
    type Target = HttpServer;
    fn deref(&self) -> &HttpServer {
        &self.http
    }
}

impl Fixture {
    /// Start the app on a free port.
    pub fn start() -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        Self {
            http: HttpServer::start(move |r| route(r, &state)),
        }
    }
    /// Start the app behind TLS (see [`crate::tls`]).
    pub fn start_tls(acceptor: tokio_rustls::TlsAcceptor) -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        Self {
            http: HttpServer::start_with(Arc::new(move |r| route(r, &state)), Some(acceptor)),
        }
    }
}

fn md5hex(s: &str) -> String {
    hex::encode(Md5::digest(s.as_bytes()))
}
fn sha256hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

fn unauthorized(why: &str) -> Resp {
    Resp::json_status(401, &json!({"error": why}))
        .header("WWW-Authenticate", "Basic realm=\"rigel\"")
}

fn route(r: &Req, st: &Arc<Mutex<State>>) -> Resp {
    let p = r.path.as_str();
    if let Some(rest) = p.strip_prefix("/status/") {
        return Resp::status(rest.parse().unwrap_or(500)).body(format!("status {rest}"));
    }
    if let Some(rest) = p.strip_prefix("/delay/") {
        let ms: u64 = rest.parse().unwrap_or(0);
        return Resp::json(&json!({"delayed_ms": ms})).delayed(Duration::from_millis(ms));
    }
    if let Some(rest) = p.strip_prefix("/redirect/") {
        let n: u32 = rest.parse().unwrap_or(0);
        let code: u16 = r.q("code").and_then(|c| c.parse().ok()).unwrap_or(302);
        let to = if n <= 1 {
            "/echo?redirected=1".to_owned()
        } else {
            format!("/redirect/{}?code={code}", n - 1)
        };
        return Resp::status(code).header("Location", &to);
    }
    if let Some(rest) = p.strip_prefix("/bytes/") {
        let n: usize = rest.parse().unwrap_or(0);
        return Resp::ok(
            "application/octet-stream",
            (0..n).map(|i| (i % 256) as u8).collect::<Vec<u8>>(),
        );
    }
    match p {
        "/hang" => Resp::status(200).delayed(Duration::from_secs(120)),
        "/redirect-to" => Resp::status(r.q("code").and_then(|c| c.parse().ok()).unwrap_or(302))
            .header("Location", &r.q("to").unwrap_or_default()),
        "/text" => Resp::ok("text/plain; charset=utf-8", "plain text body"),
        "/html" => Resp::ok("text/html", "<html><body><h1>hi</h1></body></html>"),
        "/xml" => Resp::ok("application/xml", "<root><item id=\"1\">one</item></root>"),
        "/json" => Resp::json(&json!({"ok": true, "items": [1, 2, 3], "nested": {"a": "b"}})),
        "/empty" => Resp::status(204),
        "/headers/set" => {
            let mut resp = Resp::json(&json!({"set": r.query}));
            for (k, v) in r.query_pairs() {
                resp = resp.header(&k, &v);
            }
            resp
        }
        "/gzip" => Resp::ok(
            "application/json",
            gzip(br#"{"compressed":"gzip","ok":true}"#),
        )
        .header("Content-Encoding", "gzip"),
        "/deflate" => Resp::ok(
            "application/json",
            zlib(br#"{"compressed":"deflate","ok":true}"#),
        )
        .header("Content-Encoding", "deflate"),
        "/br" => Resp::ok(
            "application/json",
            brotli_stored(br#"{"compressed":"br","ok":true}"#),
        )
        .header("Content-Encoding", "br"),
        "/cookies/set" => {
            let mut resp = Resp::status(302).header("Location", "/cookies");
            for (k, v) in r.query_pairs() {
                resp = resp.header("Set-Cookie", &format!("{k}={v}; Path=/"));
            }
            resp
        }
        "/cookies/attrs" => Resp::json(&json!({"ok": true}))
            .header("Set-Cookie", "plain=1; Path=/")
            .header("Set-Cookie", "scoped=2; Path=/cookies")
            .header("Set-Cookie", "secure=3; Path=/; Secure")
            .header("Set-Cookie", "httponly=4; Path=/; HttpOnly"),
        "/cookies/clear" => Resp::json(&json!({"cleared": true}))
            .header("Set-Cookie", "a=; Path=/; Max-Age=0")
            .header(
                "Set-Cookie",
                "b=; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT",
            ),
        "/cookies" => {
            let raw = r.header("cookie").unwrap_or("").to_owned();
            let mut m = serde_json::Map::new();
            for kv in raw.split(';').filter(|s| !s.trim().is_empty()) {
                if let Some((k, v)) = kv.trim().split_once('=') {
                    m.insert(k.to_owned(), Value::String(v.to_owned()));
                }
            }
            Resp::json(&json!({"cookies": m, "raw": raw}))
        }
        "/counter" => {
            let key = r.q("key").unwrap_or_default();
            let mut s = st.lock().unwrap();
            let n = s.counters.entry(key).or_insert(0);
            *n += 1;
            Resp::json(&json!({"n": *n}))
        }
        "/flaky" => {
            // Fails with 503 `fail` times (per `key`), then succeeds.
            let key = r.q("key").unwrap_or_default();
            let fail: u32 = r.q("fail").and_then(|v| v.parse().ok()).unwrap_or(1);
            let mut s = st.lock().unwrap();
            let n = s.counters.entry(format!("flaky:{key}")).or_insert(0);
            *n += 1;
            if *n <= fail {
                Resp::json_status(503, &json!({"attempt": *n, "error": "try again"}))
            } else {
                Resp::json(&json!({"attempt": *n, "ok": true}))
            }
        }
        "/graphql" => graphql(r),
        "/tls-info" => Resp::json(&json!({"tls": r.tls, "client_cert": r.client_cert})),
        "/auth/basic" => auth_basic(r),
        "/auth/bearer" => match r.header("authorization") {
            Some(h) if h == format!("Bearer {BEARER}") => {
                Resp::json(&json!({"authenticated": true}))
            }
            _ => unauthorized("bad bearer"),
        },
        "/auth/apikey" => {
            let got = r
                .header("x-api-key")
                .map(str::to_owned)
                .or_else(|| r.q("api_key"));
            let via = if r.header("x-api-key").is_some() {
                "header"
            } else {
                "query"
            };
            if got.as_deref() == Some(API_KEY) {
                Resp::json(&json!({"authenticated": true, "via": via}))
            } else {
                unauthorized("bad api key")
            }
        }
        "/auth/digest" => digest(r, false),
        "/auth/digest-sha256" => digest(r, true),
        "/oauth/token" => oauth_token(r, st),
        "/auth/oauth2" => match r.header("authorization") {
            Some(h) if h.starts_with("Bearer at-") => {
                Resp::json(&json!({"authenticated": true, "token": &h[7..]}))
            }
            _ => unauthorized("no oauth token"),
        },
        "/auth/sigv4" => sigv4(r),
        "/auth/jwt" => jwt(r),
        "/auth/ntlm" => match r.header("authorization") {
            None => Resp::status(401).header("WWW-Authenticate", "NTLM"),
            Some(h) => Resp::json(&json!({"authorization": h})),
        },
        "/auth/echo" => Resp::json(&json!({"authorization": r.header("authorization")})),
        _ => echo(r),
    }
}

fn graphql(r: &Req) -> Resp {
    match serde_json::from_slice::<Value>(&r.body) {
        Ok(v) if v.get("query").is_some() => Resp::json(&json!({"data": {
            "query": v["query"], "variables": v.get("variables").cloned().unwrap_or(Value::Null),
            "operationName": v.get("operationName").cloned().unwrap_or(Value::Null),
            "contentType": r.header("content-type"),
        }})),
        _ => Resp::json_status(
            400,
            &json!({"errors": [{"message": "body is not a GraphQL request"}]}),
        ),
    }
}

fn auth_basic(r: &Req) -> Resp {
    let want = format!(
        "Basic {}",
        STANDARD.encode(format!("{BASIC_USER}:{BASIC_PASS}"))
    );
    match r.header("authorization") {
        Some(h) if h == want => Resp::json(&json!({"authenticated": true, "user": BASIC_USER})),
        _ => unauthorized("bad basic credentials"),
    }
}

fn echo(r: &Req) -> Resp {
    let mut headers = serde_json::Map::new();
    for (k, v) in &r.headers {
        let k = k.to_ascii_lowercase();
        let v = match headers.get(&k).and_then(Value::as_str) {
            Some(old) => format!("{old}, {v}"),
            None => v.clone(),
        };
        headers.insert(k, Value::String(v));
    }
    let mut query: serde_json::Map<String, Value> = serde_json::Map::new();
    for (k, v) in r.query_pairs() {
        query
            .entry(k)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .unwrap()
            .push(Value::String(v));
    }
    let ct = r.header("content-type").unwrap_or("").to_owned();
    let mut out = json!({
        "method": r.method, "path": r.path, "query": r.query, "query_params": query,
        "headers": headers, "headers_list": r.headers.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>(),
        "body_text": r.text(), "body_b64": STANDARD.encode(&r.body), "body_len": r.body.len(),
        "tls": r.tls, "client_cert": r.client_cert,
    });
    if let Ok(j) = serde_json::from_slice::<Value>(&r.body) {
        out["json"] = j;
    }
    if ct.starts_with("application/x-www-form-urlencoded") {
        let mut form: serde_json::Map<String, Value> = serde_json::Map::new();
        for (k, v) in url::form_urlencoded::parse(&r.body) {
            form.entry(k.into_owned())
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .unwrap()
                .push(Value::String(v.into_owned()));
        }
        out["form"] = Value::Object(form);
    }
    if let Some(b) = boundary(&ct) {
        out["parts"] = Value::Array(multipart(&r.body, &b));
    }
    Resp::json(&out)
}

fn boundary(ct: &str) -> Option<String> {
    if !ct.to_ascii_lowercase().starts_with("multipart/") {
        return None;
    }
    let i = ct.to_ascii_lowercase().find("boundary=")?;
    Some(
        ct[i + 9..]
            .split(';')
            .next()?
            .trim()
            .trim_matches('"')
            .to_owned(),
    )
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    hay.get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

/// Split a multipart body into `{name, filename, content_type, size, b64, text}` parts.
pub fn multipart(body: &[u8], boundary: &str) -> Vec<Value> {
    let delim = format!("--{boundary}").into_bytes();
    let mut parts = Vec::new();
    let mut pos = match find(body, &delim, 0) {
        Some(p) => p + delim.len(),
        None => return parts,
    };
    loop {
        if body[pos..].starts_with(b"--") {
            break;
        }
        pos += 2; // CRLF after the delimiter
        let Some(head_end) = find(body, b"\r\n\r\n", pos) else {
            break;
        };
        let head = String::from_utf8_lossy(&body[pos..head_end]).into_owned();
        let data_start = head_end + 4;
        let Some(next) = find(body, &delim, data_start) else {
            break;
        };
        let data = &body[data_start..next.saturating_sub(2)];
        let (mut name, mut filename, mut ct) = (Value::Null, Value::Null, Value::Null);
        for l in head.split("\r\n") {
            let lower = l.to_ascii_lowercase();
            if lower.starts_with("content-disposition:") {
                name = attr(l, "name").map_or(Value::Null, Value::String);
                filename = attr(l, "filename").map_or(Value::Null, Value::String);
            } else if lower.starts_with("content-type:") {
                ct = Value::String(l[13..].trim().to_owned());
            }
        }
        parts.push(json!({
            "name": name, "filename": filename, "content_type": ct, "size": data.len(),
            "b64": STANDARD.encode(data), "text": String::from_utf8_lossy(data),
        }));
        pos = next + delim.len();
    }
    parts
}

fn attr(line: &str, key: &str) -> Option<String> {
    let pat = format!("; {key}=\"");
    let i = line.find(&pat)? + pat.len();
    Some(line[i..].split('"').next()?.to_owned())
}

fn params(h: &str) -> HashMap<String, String> {
    let mut m = HashMap::new();
    let rest = h.split_once(' ').map_or("", |(_, r)| r);
    for part in rest.split(',') {
        if let Some((k, v)) = part.trim().split_once('=') {
            m.insert(
                k.trim().to_ascii_lowercase(),
                v.trim().trim_matches('"').to_owned(),
            );
        }
    }
    m
}

fn digest(r: &Req, sha256: bool) -> Resp {
    let algo = if sha256 { "SHA-256" } else { "MD5" };
    let hash = |s: &str| -> String {
        if sha256 {
            sha256hex(s.as_bytes())
        } else {
            md5hex(s)
        }
    };
    let challenge = || {
        Resp::json_status(401, &json!({"error": "digest required"})).header(
            "WWW-Authenticate",
            &format!("Digest realm=\"rigel\", nonce=\"dcd98b7102dd2f0e8b11d0f600bfb0c093\", qop=\"auth\", algorithm={algo}, opaque=\"5ccc069c403ebaf9f0171e9517f40e41\""),
        )
    };
    let Some(h) = r
        .header("authorization")
        .filter(|h| h.starts_with("Digest "))
    else {
        return challenge();
    };
    let p = params(h);
    let get = |k: &str| p.get(k).map_or("", String::as_str);
    let ha1 = hash(&format!(
        "{}:{}:{DIGEST_PASS}",
        get("username"),
        get("realm")
    ));
    let ha2 = hash(&format!("{}:{}", r.method, get("uri")));
    let want = if get("qop").is_empty() {
        hash(&format!("{ha1}:{}:{ha2}", get("nonce")))
    } else {
        hash(&format!(
            "{ha1}:{}:{}:{}:{}:{ha2}",
            get("nonce"),
            get("nc"),
            get("cnonce"),
            get("qop")
        ))
    };
    if get("username") == DIGEST_USER && get("response") == want {
        Resp::json(
            &json!({"authenticated": true, "user": DIGEST_USER, "algorithm": algo, "qop": get("qop"), "nc": get("nc")}),
        )
    } else {
        challenge()
    }
}

fn oauth_token(r: &Req, st: &Arc<Mutex<State>>) -> Resp {
    let form: HashMap<String, String> = url::form_urlencoded::parse(&r.body).into_owned().collect();
    let bad = |e: &str| Resp::json_status(400, &json!({"error": e}));
    // Client authentication: Basic header or body.
    let (id, secret, how) = match r
        .header("authorization")
        .and_then(|h| h.strip_prefix("Basic "))
    {
        Some(b) => {
            let d = String::from_utf8(STANDARD.decode(b).unwrap_or_default()).unwrap_or_default();
            let (i, s) = d.split_once(':').unwrap_or(("", ""));
            (i.to_owned(), s.to_owned(), "basic")
        }
        None => (
            form.get("client_id").cloned().unwrap_or_default(),
            form.get("client_secret").cloned().unwrap_or_default(),
            "body",
        ),
    };
    if id != CLIENT_ID || secret != CLIENT_SECRET {
        return Resp::json_status(401, &json!({"error": "invalid_client"}));
    }
    let grant = form.get("grant_type").map_or("", String::as_str);
    match grant {
        "client_credentials" => {}
        "password" => {
            if form.get("username").map(String::as_str) != Some("ada")
                || form.get("password").map(String::as_str) != Some("lovelace")
            {
                return bad("invalid_grant");
            }
        }
        "refresh_token" => {
            if form.get("refresh_token").map(String::as_str) != Some("rt-1") {
                return bad("invalid_grant");
            }
        }
        _ => return bad("unsupported_grant_type"),
    }
    let mut s = st.lock().unwrap();
    s.tokens += 1;
    Resp::json(&json!({
        "access_token": format!("at-{grant}-{}", s.tokens), "token_type": "Bearer", "expires_in": 3600,
        "scope": form.get("scope"), "refresh_token": "rt-1", "client_auth": how,
        "audience": form.get("audience"),
    }))
}

fn hmac256(key: &[u8], data: &str) -> Vec<u8> {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("hmac key");
    m.update(data.as_bytes());
    m.finalize().into_bytes().to_vec()
}

fn sigv4(r: &Req) -> Resp {
    let fail =
        |why: &str, extra: Value| Resp::json_status(403, &json!({"error": why, "detail": extra}));
    let Some(h) = r
        .header("authorization")
        .and_then(|h| h.strip_prefix("AWS4-HMAC-SHA256 "))
    else {
        return fail("missing AWS4-HMAC-SHA256 authorization", Value::Null);
    };
    let mut kv = HashMap::new();
    for part in h.split(',') {
        if let Some((k, v)) = part.trim().split_once('=') {
            kv.insert(k.to_owned(), v.to_owned());
        }
    }
    let cred = kv.get("Credential").cloned().unwrap_or_default();
    let signed = kv.get("SignedHeaders").cloned().unwrap_or_default();
    let sig = kv.get("Signature").cloned().unwrap_or_default();
    let c: Vec<&str> = cred.split('/').collect();
    if c.len() != 5 || c[0] != AWS_KEY {
        return fail("bad credential scope", json!(cred));
    }
    let (date, region, service) = (c[1], c[2], c[3]);
    let amz_date = r.header("x-amz-date").unwrap_or("").to_owned();
    let mut chead = String::new();
    for name in signed.split(';') {
        let v = r.header(name).unwrap_or("");
        chead.push_str(&format!(
            "{name}:{}\n",
            v.split_whitespace().collect::<Vec<_>>().join(" ")
        ));
    }
    let payload = r
        .header("x-amz-content-sha256")
        .map_or_else(|| sha256hex(&r.body), str::to_owned);
    let mut q: Vec<&str> = r.query.split('&').filter(|s| !s.is_empty()).collect();
    q.sort_unstable();
    let ckey = hmac256(
        &hmac256(
            &hmac256(
                &hmac256(format!("AWS4{AWS_SECRET}").as_bytes(), date),
                region,
            ),
            service,
        ),
        "aws4_request",
    );
    // Services other than S3 double-encode the path; accept either form.
    let enc_twice: String = r
        .path
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect();
    let mut tried = Vec::new();
    for uri in [r.path.clone(), enc_twice] {
        let canon = format!(
            "{}\n{uri}\n{}\n{chead}\n{signed}\n{payload}",
            r.method,
            q.join("&")
        );
        let sts = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{date}/{region}/{service}/aws4_request\n{}",
            sha256hex(canon.as_bytes())
        );
        let want = hex::encode(hmac256(&ckey, &sts));
        if want == sig {
            return Resp::json(
                &json!({"authenticated": true, "access_key": AWS_KEY, "region": region, "service": service, "signed_headers": signed, "payload_hash": payload}),
            );
        }
        tried.push(canon);
    }
    fail("signature mismatch", json!(tried))
}

fn jwt(r: &Req) -> Resp {
    let tok = r
        .header("authorization")
        .and_then(|h| h.strip_prefix("Bearer "))
        .map(str::to_owned)
        .or_else(|| r.q("token"));
    let Some(tok) = tok else {
        return unauthorized("no token");
    };
    let parts: Vec<&str> = tok.split('.').collect();
    if parts.len() != 3 {
        return unauthorized("not a jwt");
    }
    let dec = |s: &str| -> Value {
        URL_SAFE_NO_PAD
            .decode(s)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null)
    };
    let (header, claims) = (dec(parts[0]), dec(parts[1]));
    let signing = format!("{}.{}", parts[0], parts[1]);
    let sig = match header["alg"].as_str() {
        Some("HS256") => hmac_alg!(Sha256, &signing),
        Some("HS384") => hmac_alg!(Sha384, &signing),
        Some("HS512") => hmac_alg!(Sha512, &signing),
        _ => return unauthorized("unsupported alg"),
    };
    if URL_SAFE_NO_PAD.encode(sig) == parts[2] {
        Resp::json(&json!({"authenticated": true, "header": header, "claims": claims}))
    } else {
        unauthorized("bad signature")
    }
}

// ---------------------------------------------------------------------------
// Compression encoders (stored blocks: valid streams without a compressor).
// ---------------------------------------------------------------------------

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

fn stored_deflate(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let chunks: Vec<&[u8]> = if data.is_empty() {
        vec![&[][..]]
    } else {
        data.chunks(65535).collect()
    };
    for (i, c) in chunks.iter().enumerate() {
        out.push(u8::from(i + 1 == chunks.len()));
        out.extend_from_slice(&(c.len() as u16).to_le_bytes());
        out.extend_from_slice(&(!(c.len() as u16)).to_le_bytes());
        out.extend_from_slice(c);
    }
    out
}

/// A gzip stream of `data` (stored blocks).
pub fn gzip(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];
    out.extend(stored_deflate(data));
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

/// A zlib (`Content-Encoding: deflate`) stream of `data`.
pub fn zlib(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    out.extend(stored_deflate(data));
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + u32::from(x)) % 65521;
        b = (b + a) % 65521;
    }
    out.extend_from_slice(&((b << 16) | a).to_be_bytes());
    out
}

/// A Brotli stream of `data` (one uncompressed meta-block, at most 65536 bytes).
pub fn brotli_stored(data: &[u8]) -> Vec<u8> {
    assert!(!data.is_empty() && data.len() <= 65536);
    let v: u32 = (((data.len() - 1) as u32) << 4) | (1 << 20);
    let mut out = vec![v as u8, (v >> 8) as u8, (v >> 16) as u8];
    out.extend_from_slice(data);
    out.push(0x03);
    out
}
