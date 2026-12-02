//! AWS Signature Version 4 request signing.
//!
//! SPEC: docs/tasks/auth-sigv4.md

use std::fmt::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, KeyInit, Mac};
use rigel_model::AwsSigV4Auth;
use rigel_script::Header;
use sha2::{Digest, Sha256};
use url::Url;

use super::AuthError;
use crate::http::{PreparedBody, PreparedRequest};

type HmacSha256 = Hmac<Sha256>;

const ALGORITHM: &str = "AWS4-HMAC-SHA256";

/// Sign `req` in place using the current time.
pub fn apply(cfg: &AwsSigV4Auth, req: &mut PreparedRequest) -> Result<(), AuthError> {
    sign(cfg, req, SystemTime::now())
}

/// Sign `req` in place as of `now` (injectable for test vectors).
pub fn sign(
    cfg: &AwsSigV4Auth,
    req: &mut PreparedRequest,
    now: SystemTime,
) -> Result<(), AuthError> {
    for (name, v) in [
        ("access_key", &cfg.access_key),
        ("secret_key", &cfg.secret_key),
        ("region", &cfg.region),
        ("service", &cfg.service),
    ] {
        if v.is_empty() {
            return Err(AuthError::Config(format!("AWS SigV4: {name} is empty")));
        }
    }
    let url = Url::parse(&req.url)
        .map_err(|e| AuthError::Config(format!("AWS SigV4: invalid URL: {e}")))?;
    let host = url
        .host_str()
        .ok_or_else(|| AuthError::Config("AWS SigV4: URL has no host".into()))?;
    let host = match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_owned(),
    };
    let is_s3 = cfg.service == "s3";

    let secs = now
        .duration_since(UNIX_EPOCH)
        .map_err(|_| AuthError::Config("AWS SigV4: time is before 1970".into()))?
        .as_secs();
    let amz_date = format_amz_date(secs);
    let date = &amz_date[..8];

    let payload_hash = match &req.body {
        PreparedBody::None => hex::encode(Sha256::digest(b"")),
        PreparedBody::Bytes(b) => hex::encode(Sha256::digest(b)),
        PreparedBody::Multipart(_) | PreparedBody::File { .. } => "UNSIGNED-PAYLOAD".to_owned(),
    };

    let mut managed = vec![
        "authorization",
        "host",
        "x-amz-date",
        "x-amz-security-token",
    ];
    if is_s3 {
        managed.push("x-amz-content-sha256");
    }
    req.headers
        .retain(|h| !managed.iter().any(|m| h.key.eq_ignore_ascii_case(m)));
    let mut add = |k: &str, v: String| {
        req.headers.push(Header {
            key: k.to_owned(),
            value: v,
        })
    };
    add("Host", host);
    add("X-Amz-Date", amz_date.clone());
    if let Some(t) = cfg.session_token.as_deref().filter(|t| !t.is_empty()) {
        add("X-Amz-Security-Token", t.to_owned());
    }
    if is_s3 {
        add("X-Amz-Content-Sha256", payload_hash.clone());
    }

    let (canonical, signed_headers) =
        canonical_request(&req.method, &url, &req.headers, &payload_hash, is_s3);
    let scope = format!("{date}/{}/{}/aws4_request", cfg.region, cfg.service);
    let sts = string_to_sign(&amz_date, &scope, &canonical);
    let key = signing_key(&cfg.secret_key, date, &cfg.region, &cfg.service);
    let signature = hex::encode(hmac(&key, sts.as_bytes()));

    req.headers.push(Header {
        key: "Authorization".to_owned(),
        value: format!(
            "{ALGORITHM} Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
            cfg.access_key
        ),
    });
    Ok(())
}

/// Build the canonical request; returns it with the signed-headers list.
pub(crate) fn canonical_request(
    method: &str,
    url: &Url,
    headers: &[Header],
    payload_hash: &str,
    is_s3: bool,
) -> (String, String) {
    let mut hs: Vec<(String, String)> = headers
        .iter()
        .map(|h| {
            (
                h.key.to_ascii_lowercase(),
                h.value.split_whitespace().collect::<Vec<_>>().join(" "),
            )
        })
        .collect();
    hs.sort_by(|a, b| a.0.cmp(&b.0)); // stable: duplicates keep request order
    let mut canon_headers = String::new();
    let mut names: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < hs.len() {
        let mut j = i;
        let mut vals: Vec<&str> = Vec::new();
        while j < hs.len() && hs[j].0 == hs[i].0 {
            vals.push(&hs[j].1);
            j += 1;
        }
        let _ = writeln!(canon_headers, "{}:{}", hs[i].0, vals.join(","));
        names.push(&hs[i].0);
        i = j;
    }
    let signed = names.join(";");
    let canonical = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        method.to_ascii_uppercase(),
        canonical_uri(url.path(), is_s3),
        canonical_query(url.query().unwrap_or("")),
        canon_headers,
        signed,
        payload_hash
    );
    (canonical, signed)
}

/// Build the string to sign.
pub(crate) fn string_to_sign(amz_date: &str, scope: &str, canonical_request: &str) -> String {
    format!(
        "{ALGORITHM}\n{amz_date}\n{scope}\n{}",
        hex::encode(Sha256::digest(canonical_request.as_bytes()))
    )
}

fn signing_key(secret: &str, date: &str, region: &str, service: &str) -> Vec<u8> {
    let k = hmac(format!("AWS4{secret}").as_bytes(), date.as_bytes());
    let k = hmac(&k, region.as_bytes());
    let k = hmac(&k, service.as_bytes());
    hmac(&k, b"aws4_request")
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    // HMAC accepts keys of any length, so construction cannot fail.
    let mut mac = HmacSha256::new_from_slice(key).unwrap_or_else(|_| unreachable!());
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// Canonical URI. The URL's path is already percent-encoded once on the
/// wire; non-S3 services encode each segment a second time.
fn canonical_uri(path: &str, is_s3: bool) -> String {
    if path.is_empty() || path == "/" {
        return "/".to_owned();
    }
    let enc = |seg: &str| {
        let once = uri_encode(&percent_decode(seg));
        if is_s3 {
            once
        } else {
            uri_encode(once.as_bytes())
        }
    };
    if is_s3 {
        // Keep the path shape exactly, including empty segments.
        return path.split('/').map(enc).collect::<Vec<_>>().join("/");
    }
    let mut segs: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segs.pop();
            }
            s => segs.push(s),
        }
    }
    let mut out = String::from("/");
    out.push_str(&segs.iter().map(|s| enc(s)).collect::<Vec<_>>().join("/"));
    if path.ends_with('/') && !segs.is_empty() {
        out.push('/');
    }
    out
}

fn canonical_query(q: &str) -> String {
    let mut pairs: Vec<(String, String)> = q
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (
                uri_encode(&percent_decode(k)),
                uri_encode(&percent_decode(v)),
            )
        })
        .collect();
    pairs.sort();
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// Percent-decode bytes; `+` stays a literal plus.
fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let (Some(h), Some(l)) = (
                b.get(i + 1).and_then(|c| (*c as char).to_digit(16)),
                b.get(i + 2).and_then(|c| (*c as char).to_digit(16)),
            )
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

fn uri_encode(s: &[u8]) -> String {
    let mut out = String::with_capacity(s.len());
    for &c in s {
        if c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'~') {
            out.push(c as char);
        } else {
            let _ = write!(out, "%{c:02X}");
        }
    }
    out
}

/// `YYYYMMDDTHHMMSSZ` for a Unix timestamp (UTC).
fn format_amz_date(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Howard Hinnant's civil-from-days algorithm.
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
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::PreparedPart;
    use std::time::Duration;

    fn cfg(service: &str) -> AwsSigV4Auth {
        AwsSigV4Auth {
            access_key: "AKIDEXAMPLE".into(),
            secret_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
            region: "us-east-1".into(),
            service: service.into(),
            session_token: None,
        }
    }

    fn t() -> SystemTime {
        // 2015-08-30T12:36:00Z
        UNIX_EPOCH + Duration::from_secs(1_440_938_160)
    }

    fn req(method: &str, url: &str, headers: &[(&str, &str)]) -> PreparedRequest {
        PreparedRequest {
            method: method.into(),
            url: url.into(),
            headers: headers
                .iter()
                .map(|(k, v)| Header {
                    key: (*k).into(),
                    value: (*v).into(),
                })
                .collect(),
            body: PreparedBody::None,
        }
    }

    fn header<'a>(r: &'a PreparedRequest, name: &str) -> Option<&'a str> {
        r.headers
            .iter()
            .find(|h| h.key.eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str())
    }

    fn auth_of(r: &PreparedRequest) -> &str {
        header(r, "Authorization").unwrap()
    }

    #[test]
    fn amz_date_format() {
        assert_eq!(format_amz_date(1_440_938_160), "20150830T123600Z");
        assert_eq!(format_amz_date(0), "19700101T000000Z");
        assert_eq!(format_amz_date(951_782_400), "20000229T000000Z");
    }

    #[test]
    fn get_vanilla() {
        let mut r = req("GET", "https://example.amazonaws.com/", &[]);
        sign(&cfg("service"), &mut r, t()).unwrap();
        assert_eq!(
            auth_of(&r),
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-date, Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
        );
        assert_eq!(header(&r, "X-Amz-Date"), Some("20150830T123600Z"));
        assert_eq!(header(&r, "Host"), Some("example.amazonaws.com"));
    }

    #[test]
    fn get_vanilla_intermediates() {
        let url = Url::parse("https://example.amazonaws.com/").unwrap();
        let hs = [
            Header {
                key: "Host".into(),
                value: "example.amazonaws.com".into(),
            },
            Header {
                key: "X-Amz-Date".into(),
                value: "20150830T123600Z".into(),
            },
        ];
        let empty = hex::encode(Sha256::digest(b""));
        let (c, signed) = canonical_request("GET", &url, &hs, &empty, false);
        assert_eq!(
            c,
            "GET\n/\n\nhost:example.amazonaws.com\nx-amz-date:20150830T123600Z\n\nhost;x-amz-date\ne3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(signed, "host;x-amz-date");
        assert_eq!(
            string_to_sign(
                "20150830T123600Z",
                "20150830/us-east-1/service/aws4_request",
                &c
            ),
            "AWS4-HMAC-SHA256\n20150830T123600Z\n20150830/us-east-1/service/aws4_request\nbb579772317eb040ac9ed261061d46c1f17a8133879d6129b6e1c25292927e63"
        );
    }

    #[test]
    fn get_vanilla_query_order_key_case() {
        let mut r = req(
            "GET",
            "https://example.amazonaws.com/?Param2=value2&Param1=value1",
            &[],
        );
        sign(&cfg("service"), &mut r, t()).unwrap();
        assert!(auth_of(&r).ends_with(
            "Signature=b97d918cfa904a5beff61c982a1b6f458b799221646efd99d3219ec94cdf2500"
        ));
    }

    #[test]
    fn post_vanilla() {
        let mut r = req("POST", "https://example.amazonaws.com/", &[]);
        sign(&cfg("service"), &mut r, t()).unwrap();
        assert!(auth_of(&r).ends_with(
            "Signature=5da7c1a2acd57cee7505fc6676e4e544621c30862966e37dddb68e92efbe5d6b"
        ));
    }

    #[test]
    fn iam_docs_example() {
        let mut r = req(
            "GET",
            "https://iam.amazonaws.com/?Action=ListUsers&Version=2010-05-08",
            &[(
                "Content-Type",
                "application/x-www-form-urlencoded; charset=utf-8",
            )],
        );
        sign(&cfg("iam"), &mut r, t()).unwrap();
        assert_eq!(
            auth_of(&r),
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/iam/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=5d672d79c15b13162d9279b0855cfba6789a8edb4c82c400e06b5924a6f2b5d7"
        );
    }

    #[test]
    fn session_token_is_signed() {
        let mut c = cfg("service");
        c.session_token = Some("TOKEN".into());
        let mut r = req("GET", "https://example.amazonaws.com/", &[]);
        sign(&c, &mut r, t()).unwrap();
        assert_eq!(header(&r, "x-amz-security-token"), Some("TOKEN"));
        assert!(auth_of(&r).contains("SignedHeaders=host;x-amz-date;x-amz-security-token,"));
    }

    #[test]
    fn s3_adds_content_sha256() {
        let mut r = req("PUT", "https://bucket.s3.amazonaws.com/key", &[]);
        r.body = PreparedBody::Bytes(b"hello".as_slice().into());
        sign(&cfg("s3"), &mut r, t()).unwrap();
        assert_eq!(
            header(&r, "x-amz-content-sha256"),
            Some("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824")
        );
        assert!(auth_of(&r).contains("host;x-amz-content-sha256;x-amz-date"));
    }

    #[test]
    fn non_s3_has_no_content_sha256() {
        let mut r = req("GET", "https://example.amazonaws.com/", &[]);
        sign(&cfg("service"), &mut r, t()).unwrap();
        assert!(header(&r, "x-amz-content-sha256").is_none());
    }

    #[test]
    fn path_encoding_spaces_and_unicode() {
        let url = Url::parse("https://h.example.com/a b/é").unwrap();
        let canon = |s3| canonical_request("GET", &url, &[], "x", s3).0;
        assert!(canon(false).starts_with("GET\n/a%2520b/%25C3%25A9\n"));
        assert!(canon(true).starts_with("GET\n/a%20b/%C3%A9\n"));
    }

    #[test]
    fn path_normalisation() {
        let url = Url::parse("https://h.example.com/a//b/./c/../d/").unwrap();
        let (c, _) = canonical_request("GET", &url, &[], "x", false);
        assert!(c.starts_with("GET\n/a/b/d/\n"), "{c}");
    }

    #[test]
    fn query_encoding() {
        assert_eq!(
            canonical_query("b=2&a=x+y&a=%20z&flag&c=%7e"),
            "a=%20z&a=x%2By&b=2&c=~&flag="
        );
    }

    #[test]
    fn multipart_is_unsigned_payload() {
        let mut r = req("POST", "https://example.amazonaws.com/", &[]);
        r.body = PreparedBody::Multipart(vec![PreparedPart {
            key: "f".into(),
            value: b"x".as_slice().into(),
            ..PreparedPart::default()
        }]);
        sign(&cfg("s3"), &mut r, t()).unwrap();
        assert_eq!(header(&r, "x-amz-content-sha256"), Some("UNSIGNED-PAYLOAD"));
    }

    #[test]
    fn port_in_host_and_header_replacement() {
        let mut r = req(
            "GET",
            "http://localhost:9000/",
            &[
                ("host", "old"),
                ("x-amz-date", "old"),
                ("Authorization", "old"),
            ],
        );
        sign(&cfg("service"), &mut r, t()).unwrap();
        assert_eq!(header(&r, "host"), Some("localhost:9000"));
        assert_eq!(header(&r, "x-amz-date"), Some("20150830T123600Z"));
        assert_eq!(r.headers.len(), 3);
    }

    #[test]
    fn header_values_trimmed_and_duplicates_combined() {
        let url = Url::parse("https://h.example.com/").unwrap();
        let hs = [
            Header {
                key: "X-A".into(),
                value: "  a   b ".into(),
            },
            Header {
                key: "x-a".into(),
                value: "c".into(),
            },
        ];
        let (c, signed) = canonical_request("GET", &url, &hs, "x", false);
        assert!(c.contains("\nx-a:a b,c\n"));
        assert_eq!(signed, "x-a");
    }

    #[test]
    fn missing_fields_are_config_errors() {
        for f in 0..4 {
            let mut c = cfg("service");
            match f {
                0 => c.access_key.clear(),
                1 => c.secret_key.clear(),
                2 => c.region.clear(),
                _ => c.service.clear(),
            }
            let mut r = req("GET", "https://example.amazonaws.com/", &[]);
            assert!(matches!(sign(&c, &mut r, t()), Err(AuthError::Config(_))));
        }
    }
}
