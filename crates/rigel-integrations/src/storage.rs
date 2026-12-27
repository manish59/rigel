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

impl S3 {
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
        if op != "list" && key.is_empty() {
            return Err(format!("pm.storage.{op}: key is required"));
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
                let res = self
                    .send(
                        ctx,
                        "HEAD",
                        self.url(&bucket, Some(&key), &[]),
                        vec![],
                        vec![],
                        timeout,
                    )
                    .await?;
                let status = res.status().as_u16();
                if status == 404 {
                    return if op == "exists" {
                        Ok(json!(false))
                    } else {
                        Err(error_of("head", &at, 404, None))
                    };
                }
                if !res.status().is_success() {
                    return Err(error_of("head", &at, status, None));
                }
                if op == "exists" {
                    return Ok(json!(true));
                }
                let mut v = meta_of(&res, &key);
                v["summary"] = json!(format!("{} bytes", v["size"]));
                Ok(v)
            }
            "list" => {
                let mut q: Vec<(&str, String)> = vec![("list-type", "2".into())];
                let max_keys = arg.get("max_keys").and_then(Value::as_u64).unwrap_or(1000);
                q.push(("max-keys", max_keys.to_string()));
                if let Some(p) = arg
                    .get("prefix")
                    .and_then(Value::as_str)
                    .filter(|p| !p.is_empty())
                {
                    q.push(("prefix", p.to_owned()));
                }
                if let Some(after) = arg
                    .get("start_after")
                    .and_then(Value::as_str)
                    .filter(|p| !p.is_empty())
                {
                    q.push(("start-after", after.to_owned()));
                }
                q.sort_by(|a, b| a.0.cmp(b.0));
                let res = self
                    .send(
                        ctx,
                        "GET",
                        self.url(&bucket, None, &q),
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
                Ok(Value::Array(parse_list(&body)))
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

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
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
}
