//! S3-compatible object storage for `pm.storage`.
//!
//! Requests are signed with the engine's SigV4 code (`rigel_engine::auth::sigv4`), so AWS S3,
//! MinIO, Cloudflare R2 and Google Cloud Storage (interoperability, HMAC keys) all work.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use rigel_engine::{PreparedBody, PreparedRequest};
use rigel_model::AwsSigV4Auth;
use rigel_script::Header;
use serde_json::{Value, json};

use crate::config::{Context, StorageConfig};

/// A resolved connection to an S3-compatible store.
#[derive(Debug, Clone)]
pub struct S3 {
    base: url::Url,
    path_style: bool,
    sig: AwsSigV4Auth,
    http: reqwest::Client,
    allow_writes: bool,
    max_bytes: u64,
}

fn enc(s: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b'/' if keep_slash => out.push('/'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A bucket name that cannot change the request's host or path. Virtual-hosted style puts it in
/// the host name, so it is held to DNS characters there.
pub(crate) fn valid_bucket(bucket: &str, path_style: bool) -> bool {
    let b = bucket.as_bytes();
    let inner = |c: &u8| {
        c.is_ascii_lowercase()
            || c.is_ascii_digit()
            || matches!(c, b'.' | b'-')
            || (path_style && (c.is_ascii_uppercase() || *c == b'_'))
    };
    !b.is_empty()
        && b.len() <= 222
        && b.iter().all(inner)
        && b[0].is_ascii_alphanumeric()
        && b[b.len() - 1].is_ascii_alphanumeric()
        && !bucket.contains("..")
}

/// One `ListObjectsV2` reply.
pub(crate) struct Listing {
    /// `{key, size, etag, lastModified}` entries.
    pub(crate) entries: Vec<Value>,
    /// `IsTruncated`, when the server sent it.
    pub(crate) truncated: Option<bool>,
    /// `NextContinuationToken`, when the server sent one.
    pub(crate) next_token: Option<String>,
}

impl S3 {
    /// Whether `bucket` is a name this connection can address safely.
    pub(crate) fn valid_bucket(&self, bucket: &str) -> bool {
        valid_bucket(bucket, self.path_style)
    }

    /// List one page of at most `max_keys` keys, resumed by `token` or else after `after`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn list_page(
        &self,
        ctx: &Context,
        bucket: &str,
        prefix: &str,
        max_keys: u64,
        after: &str,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<Listing, String> {
        let mut q: Vec<(&str, String)> = vec![("list-type", "2".into())];
        q.push(("max-keys", max_keys.to_string()));
        if !prefix.is_empty() {
            q.push(("prefix", prefix.to_owned()));
        }
        if let Some(t) = token {
            q.push(("continuation-token", t.to_owned()));
        } else if !after.is_empty() {
            q.push(("start-after", after.to_owned()));
        }
        q.sort_by(|a, b| a.0.cmp(b.0));
        let res = self
            .send(
                ctx,
                "GET",
                self.url(bucket, None, &q),
                vec![],
                vec![],
                timeout,
            )
            .await?;
        let status = res.status();
        let body = res.text().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(error_of(
                "list",
                &format!("s3://{bucket}"),
                status.as_u16(),
                Some(body),
            ));
        }
        Ok(Listing {
            entries: parse_list(&body),
            truncated: tag(&body, "IsTruncated").map(|t| t.trim() == "true"),
            next_token: tag(&body, "NextContinuationToken").filter(|t| !t.is_empty()),
        })
    }

    /// The metadata of one object, or `None` when the store says 404.
    pub(crate) async fn head(
        &self,
        ctx: &Context,
        bucket: &str,
        key: &str,
        timeout: Duration,
    ) -> Result<Option<Value>, String> {
        check_key("head", key)?;
        let res = self
            .send(
                ctx,
                "HEAD",
                self.url(bucket, Some(key), &[]),
                vec![],
                vec![],
                timeout,
            )
            .await?;
        let status = res.status().as_u16();
        if status == 404 {
            return Ok(None);
        }
        if !res.status().is_success() {
            return Err(error_of(
                "head",
                &format!("s3://{bucket}/{key}"),
                status,
                None,
            ));
        }
        Ok(Some(meta_of(&res, key)))
    }

    /// Resolve `{{vars}}` and secrets of `cfg` into a client.
    pub fn new(cfg: &StorageConfig, ctx: &Context) -> Result<Self, String> {
        let kind = cfg.kind.to_ascii_lowercase();
        if !["s3", "minio", "r2", "gcs"].contains(&kind.as_str()) {
            return Err(format!(
                "unknown storage kind `{}` (use s3, minio, r2 or gcs)",
                cfg.kind
            ));
        }
        let region = cfg
            .region
            .as_deref()
            .map(|r| ctx.interp(r))
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| {
                if matches!(kind.as_str(), "r2" | "gcs") {
                    "auto".into()
                } else {
                    "us-east-1".into()
                }
            });
        let endpoint = match cfg.endpoint.as_deref().map(|e| ctx.interp(e)) {
            Some(e) if !e.is_empty() => e,
            _ if kind == "gcs" => "https://storage.googleapis.com".into(),
            _ if kind == "s3" => format!("https://s3.{region}.amazonaws.com"),
            _ => return Err("this storage connection needs an `endpoint`".into()),
        };
        let custom_endpoint = cfg.endpoint.is_some() || kind != "s3";
        let base = url::Url::parse(endpoint.trim_end_matches('/'))
            .map_err(|e| format!("invalid storage endpoint `{endpoint}`: {e}"))?;
        let access_key = match (&cfg.access_key, &cfg.access_key_var) {
            (Some(k), _) => ctx.interp(k),
            (None, Some(v)) => ctx.require_secret(v)?,
            _ => return Err("storage connection needs `access_key` or `access_key_var`".into()),
        };
        let secret_key = match &cfg.secret_key_var {
            Some(v) => ctx.require_secret(v)?,
            None => return Err("storage connection needs `secret_key_var`".into()),
        };
        let session_token = match &cfg.session_token_var {
            Some(v) => Some(ctx.require_secret(v)?),
            None => None,
        };
        let http = reqwest::Client::builder()
            .timeout(Duration::from_millis(cfg.timeout_ms))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            base,
            path_style: cfg.path_style.unwrap_or(custom_endpoint),
            sig: AwsSigV4Auth {
                access_key,
                secret_key,
                region,
                service: "s3".into(),
                session_token,
            },
            http,
            allow_writes: cfg.allow_writes,
            max_bytes: cfg.max_bytes,
        })
    }

    /// Whether `put` / `delete` are permitted on this connection.
    pub fn allow_writes(&self) -> bool {
        self.allow_writes
    }

    /// The URL of `bucket`/`key` with `query` (already sorted by the caller if it matters).
    pub fn url(&self, bucket: &str, key: Option<&str>, query: &[(&str, String)]) -> String {
        let scheme = self.base.scheme();
        let host = self.base.host_str().unwrap_or("");
        let port = self
            .base
            .port()
            .map(|p| format!(":{p}"))
            .unwrap_or_default();
        let prefix = self.base.path().trim_end_matches('/');
        let path = match (self.path_style, key) {
            (true, Some(k)) => format!("{prefix}/{}/{}", enc(bucket, false), enc(k, true)),
            (true, None) => format!("{prefix}/{}", enc(bucket, false)),
            (false, Some(k)) => format!("{prefix}/{}", enc(k, true)),
            (false, None) => format!("{prefix}/"),
        };
        let host = if self.path_style {
            host.to_owned()
        } else {
            format!("{bucket}.{host}")
        };
        let mut url = format!("{scheme}://{host}{port}{path}");
        if !query.is_empty() {
            let q: Vec<String> = query
                .iter()
                .map(|(k, v)| format!("{}={}", enc(k, false), enc(v, false)))
                .collect();
            url.push('?');
            url.push_str(&q.join("&"));
        }
        url
    }

    /// Build and sign a request as of `now` (injectable for test vectors).
    pub fn signed(
        &self,
        method: &str,
        url: String,
        headers: Vec<Header>,
        body: Vec<u8>,
        now: SystemTime,
    ) -> Result<PreparedRequest, String> {
        let mut req = PreparedRequest {
            method: method.to_owned(),
            url,
            headers,
            body: if body.is_empty() {
                PreparedBody::None
            } else {
                PreparedBody::Bytes(body.into())
            },
        };
        rigel_engine::auth::sigv4::sign(&self.sig, &mut req, now).map_err(|e| e.to_string())?;
        Ok(req)
    }

    async fn send(
        &self,
        ctx: &Context,
        method: &str,
        url: String,
        headers: Vec<Header>,
        body: Vec<u8>,
        timeout: Duration,
    ) -> Result<reqwest::Response, String> {
        ctx.check(method, &url)?;
        let req = self.signed(method, url, headers, body, SystemTime::now())?;
        let m = reqwest::Method::from_bytes(req.method.as_bytes()).map_err(|e| e.to_string())?;
        let mut rb = self.http.request(m, &req.url).timeout(timeout);
        for h in &req.headers {
            // reqwest sets Host from the URL (the same value that was signed).
            if h.key.eq_ignore_ascii_case("host") {
                continue;
            }
            rb = rb.header(&h.key, &h.value);
        }
        if let PreparedBody::Bytes(b) = req.body {
            rb = rb.body(b);
        }
        rb.send()
            .await
            .map_err(|e| format!("storage request failed: {e}"))
    }

    /// Run one `pm.storage` operation.
    pub async fn run(
        &self,
        ctx: &Context,
        arg: &Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let text = |k: &str| arg.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let op = text("op");
        let bucket = text("bucket");
        let key = text("key");
        if bucket.is_empty() {
            return Err("pm.storage: bucket is required".into());
        }
        if !self.valid_bucket(&bucket) {
            return Err(format!("pm.storage: {BAD_BUCKET}"));
        }
        if op != "list" {
            if key.is_empty() {
                return Err(format!("pm.storage.{op}: key is required"));
            }
            check_key(&op, &key)?;
        }
        let at = format!("s3://{bucket}/{key}");
        match op.as_str() {
            "get" => {
                let max = arg
                    .get("max_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(self.max_bytes)
                    .min(self.max_bytes.max(1));
                let mut res = self
                    .send(
                        ctx,
                        "GET",
                        self.url(&bucket, Some(&key), &[]),
                        vec![],
                        vec![],
                        timeout,
                    )
                    .await?;
                let status = res.status();
                let meta = meta_of(&res, &key);
                if !status.is_success() {
                    return Err(error_of("get", &at, status.as_u16(), res.text().await.ok()));
                }
                let mut body: Vec<u8> = Vec::new();
                let mut truncated = false;
                while let Some(chunk) = res.chunk().await.map_err(|e| e.to_string())? {
                    body.extend_from_slice(&chunk);
                    if body.len() as u64 > max {
                        body.truncate(max as usize);
                        truncated = true;
                        break;
                    }
                }
                let mut v = meta;
                v["text"] = json!(String::from_utf8_lossy(&body));
                v["base64"] = json!(B64.encode(&body));
                v["truncated"] = json!(truncated);
                v["summary"] = json!(format!("{} bytes", v["size"]));
                Ok(v)
            }
            "head" | "exists" => {
                let found = self.head(ctx, &bucket, &key, timeout).await?;
                if op == "exists" {
                    return Ok(json!(found.is_some()));
                }
                let mut v = found.ok_or_else(|| error_of("head", &at, 404, None))?;
                v["summary"] = json!(format!("{} bytes", v["size"]));
                Ok(v)
            }
            "list" => {
                let max_keys = arg.get("max_keys").and_then(Value::as_u64).unwrap_or(1000);
                let listing = self
                    .list_page(
                        ctx,
                        &bucket,
                        &text("prefix"),
                        max_keys,
                        &text("start_after"),
                        None,
                        timeout,
                    )
                    .await?;
                Ok(Value::Array(listing.entries))
            }
            "put" => {
                ctx.check_write(&format!("pm.storage.put {at}"), self.allow_writes)?;
                let data = text("body");
                let bytes = if arg.get("base64").and_then(Value::as_bool).unwrap_or(false) {
                    B64.decode(data.as_bytes())
                        .map_err(|e| format!("pm.storage.put: invalid base64 body: {e}"))?
                } else {
                    data.into_bytes()
                };
                let mut headers = vec![Header {
                    key: "Content-Type".into(),
                    value: arg
                        .get("content_type")
                        .and_then(Value::as_str)
                        .unwrap_or("application/octet-stream")
                        .to_owned(),
                }];
                if let Some(m) = arg.get("metadata").and_then(Value::as_object) {
                    for (k, v) in m {
                        headers.push(Header {
                            key: format!("x-amz-meta-{}", k.to_ascii_lowercase()),
                            value: v.as_str().map_or_else(|| v.to_string(), str::to_owned),
                        });
                    }
                }
                let len = bytes.len();
                let res = self
                    .send(
                        ctx,
                        "PUT",
                        self.url(&bucket, Some(&key), &[]),
                        headers,
                        bytes,
                        timeout,
                    )
                    .await?;
                let status = res.status();
                let etag = clean_etag(res.headers().get("etag"));
                if !status.is_success() {
                    return Err(error_of("put", &at, status.as_u16(), res.text().await.ok()));
                }
                Ok(json!({"etag": etag, "size": len, "summary": format!("{len} bytes written")}))
            }
            "delete" => {
                ctx.check_write(&format!("pm.storage.delete {at}"), self.allow_writes)?;
                let res = self
                    .send(
                        ctx,
                        "DELETE",
                        self.url(&bucket, Some(&key), &[]),
                        vec![],
                        vec![],
                        timeout,
                    )
                    .await?;
                let status = res.status();
                if !status.is_success() {
                    return Err(error_of(
                        "delete",
                        &at,
                        status.as_u16(),
                        res.text().await.ok(),
                    ));
                }
                Ok(json!({"deleted": true, "summary": "deleted"}))
            }
            other => Err(format!("pm.storage: unknown operation `{other}`")),
        }
    }
}

/// Why a bucket name was refused.
pub(crate) const BAD_BUCKET: &str = "the bucket name is not valid (letters, digits, `.` and `-`, \
     starting and ending with a letter or digit, without `..`; path style also allows capitals \
     and `_`)";

/// URL parsing resolves dot segments, which would address another object or bucket.
fn check_key(op: &str, key: &str) -> Result<(), String> {
    if key.split('/').any(|s| s == "." || s == "..") {
        return Err(format!(
            "pm.storage.{op}: keys with a `.` or `..` path segment cannot be addressed"
        ));
    }
    Ok(())
}

fn clean_etag(v: Option<&reqwest::header::HeaderValue>) -> String {
    v.and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim_matches('"')
        .to_owned()
}

fn meta_of(res: &reqwest::Response, key: &str) -> Value {
    let h = res.headers();
    let get = |n: &str| {
        h.get(n)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned()
    };
    let size = h
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let mut metadata = BTreeMap::new();
    for (k, v) in h {
        if let Some(name) = k.as_str().strip_prefix("x-amz-meta-")
            && let Ok(v) = v.to_str()
        {
            metadata.insert(name.to_owned(), v.to_owned());
        }
    }
    json!({
        "key": key,
        "size": size,
        "contentType": get("content-type"),
        "etag": clean_etag(h.get("etag")),
        "lastModified": get("last-modified"),
        "metadata": metadata,
    })
}

/// A readable error from an S3 error status and (optional) XML body.
fn error_of(op: &str, at: &str, status: u16, body: Option<String>) -> String {
    let (code, message) = body
        .as_deref()
        .map(|b| (tag(b, "Code"), tag(b, "Message")))
        .unwrap_or((None, None));
    if status == 404 {
        return format!(
            "pm.storage.{op}: {at} not found (404{})",
            code.map(|c| format!(" {c}")).unwrap_or_default()
        );
    }
    format!(
        "pm.storage.{op}: {at} failed with {status}{}{}",
        code.map(|c| format!(" {c}")).unwrap_or_default(),
        message.map(|m| format!(": {m}")).unwrap_or_default()
    )
}

/// Decode the predefined and numeric XML entities, once; anything else stays as written.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        // The longest entity is `&#x10FFFF;`.
        let decoded = rest
            .bytes()
            .take(12)
            .position(|b| b == b';')
            .and_then(|end| Some((entity(&rest[1..end])?, end)));
        match decoded {
            Some((c, end)) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn entity(name: &str) -> Option<char> {
    match name {
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "amp" => Some('&'),
        _ => {
            let n = name.strip_prefix('#')?;
            let (digits, radix) = n.strip_prefix('x').map_or((n, 10), |h| (h, 16));
            if !digits.chars().all(|c| c.is_digit(radix)) {
                return None;
            }
            char::from_u32(u32::from_str_radix(digits, radix).ok()?)
        }
    }
}

/// The text of the first `<name>...</name>` in `xml`.
fn tag(xml: &str, name: &str) -> Option<String> {
    let open = format!("<{name}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&format!("</{name}>"))? + start;
    Some(unescape(&xml[start..end]))
}

/// The `<Contents>` entries of a `ListObjectsV2` reply.
fn parse_list(xml: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find("<Contents>") {
        let Some(j) = rest[i..].find("</Contents>") else {
            break;
        };
        let item = &rest[i..i + j];
        out.push(json!({
            "key": tag(item, "Key").unwrap_or_default(),
            "size": tag(item, "Size").and_then(|s| s.parse::<u64>().ok()).unwrap_or(0),
            "etag": tag(item, "ETag").unwrap_or_default().trim_matches('"'),
            "lastModified": tag(item, "LastModified").unwrap_or_default(),
        }));
        rest = &rest[i + j..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    fn client(endpoint: Option<&str>, path_style: Option<bool>, region: &str) -> S3 {
        S3 {
            base: url::Url::parse(endpoint.unwrap_or("https://s3.amazonaws.com")).unwrap(),
            path_style: path_style.unwrap_or(endpoint.is_some()),
            sig: AwsSigV4Auth {
                access_key: "AKIAIOSFODNN7EXAMPLE".into(),
                secret_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
                region: region.into(),
                service: "s3".into(),
                session_token: None,
            },
            http: reqwest::Client::new(),
            allow_writes: true,
            max_bytes: 1 << 20,
        }
    }

    // AWS docs, "Signature Calculations for the Authorization Header", example "GET Object":
    // https://docs.aws.amazon.com/AmazonS3/latest/API/sig-v4-header-based-auth.html
    #[test]
    fn matches_the_published_aws_get_object_vector() {
        let c = client(None, Some(false), "us-east-1");
        let url = c.url("examplebucket", Some("test.txt"), &[]);
        assert_eq!(url, "https://examplebucket.s3.amazonaws.com/test.txt");
        let req = c
            .signed(
                "GET",
                url,
                vec![Header {
                    key: "Range".into(),
                    value: "bytes=0-9".into(),
                }],
                vec![],
                UNIX_EPOCH + Duration::from_secs(1_369_353_600), // 20130524T000000Z
            )
            .unwrap();
        let auth = req
            .headers
            .iter()
            .find(|h| h.key == "Authorization")
            .unwrap()
            .value
            .clone();
        assert_eq!(
            auth,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, \
             SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, \
             Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    // Same document, example "GET Bucket (List Objects)".
    #[test]
    fn matches_the_published_aws_list_vector() {
        let c = client(None, Some(false), "us-east-1");
        let url = c.url(
            "examplebucket",
            None,
            &[("max-keys", "2".into()), ("prefix", "J".into())],
        );
        assert_eq!(
            url,
            "https://examplebucket.s3.amazonaws.com/?max-keys=2&prefix=J"
        );
        let req = c
            .signed(
                "GET",
                url,
                vec![],
                vec![],
                UNIX_EPOCH + Duration::from_secs(1_369_353_600),
            )
            .unwrap();
        let auth = &req
            .headers
            .iter()
            .find(|h| h.key == "Authorization")
            .unwrap()
            .value;
        assert!(
            auth.ends_with(
                "Signature=34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"
            ),
            "{auth}"
        );
    }

    #[test]
    fn urls_follow_path_or_virtual_host_style() {
        let c = client(Some("http://localhost:9000"), None, "us-east-1");
        assert_eq!(
            c.url("b", Some("dir/a b.txt"), &[]),
            "http://localhost:9000/b/dir/a%20b.txt"
        );
        let v = client(None, Some(false), "us-east-1");
        assert_eq!(v.url("b", Some("k"), &[]), "https://b.s3.amazonaws.com/k");
    }

    #[test]
    fn parses_list_and_errors() {
        let xml = "<ListBucketResult><Contents><Key>a&amp;b.txt</Key><LastModified>2020-01-01T00:00:00.000Z</LastModified><ETag>&quot;abc&quot;</ETag><Size>12</Size></Contents><Contents><Key>c</Key><Size>3</Size></Contents></ListBucketResult>";
        let items = parse_list(xml);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["key"], "a&b.txt");
        assert_eq!(items[0]["size"], 12);
        assert_eq!(items[0]["etag"], "abc");
        let e = error_of(
            "get",
            "s3://b/k",
            403,
            Some("<Error><Code>AccessDenied</Code><Message>Access Denied</Message></Error>".into()),
        );
        assert!(e.contains("403 AccessDenied: Access Denied"), "{e}");
    }

    #[test]
    fn decodes_numeric_entities_once() {
        let xml = "<Contents><Key>a&#38;b&#x41;&#13;&amp;#38;&bogus;&#xD800;&</Key></Contents>";
        assert_eq!(parse_list(xml)[0]["key"], "a&bA\r&#38;&bogus;&#xD800;&");
    }
}
