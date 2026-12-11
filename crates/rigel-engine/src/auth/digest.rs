//! HTTP Digest access authentication (RFC 7616, plus RFC 2617 compatibility).
//!
//! SPEC: docs/tasks/auth-digest.md

use md5::{Digest, Md5};
use rigel_model::DigestAuth;
use rigel_script::Header;
use sha2::Sha256;

use super::AuthError;
use crate::http::{HttpResponse, PreparedRequest};

/// A parsed `Digest` challenge from a `WWW-Authenticate` header.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Challenge {
    pub realm: String,
    pub nonce: String,
    pub opaque: Option<String>,
    /// Offered `qop` values, lowercased, in server order.
    pub qop: Vec<String>,
    /// Algorithm exactly as the server sent it; `None` means MD5.
    pub algorithm: Option<String>,
    pub stale: bool,
    pub userhash: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hash {
    Md5,
    Sha256,
}

impl Hash {
    fn hex(self, data: &str) -> String {
        match self {
            Hash::Md5 => hex::encode(Md5::digest(data.as_bytes())),
            Hash::Sha256 => hex::encode(Sha256::digest(data.as_bytes())),
        }
    }
}

/// Returns `(hash, is_session_variant)` for a known algorithm name.
fn parse_algorithm(name: &str) -> Option<(Hash, bool)> {
    match name.to_ascii_uppercase().as_str() {
        "MD5" => Some((Hash::Md5, false)),
        "MD5-SESS" => Some((Hash::Md5, true)),
        "SHA-256" => Some((Hash::Sha256, false)),
        "SHA-256-SESS" => Some((Hash::Sha256, true)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

type Params = Vec<(String, String)>;

/// Parse one `WWW-Authenticate` value into `(scheme, params)` challenges.
/// Scheme and param names are lowercased.
fn parse_challenges(value: &str) -> Vec<(String, Params)> {
    let b = value.as_bytes();
    let mut i = 0;
    let mut out: Vec<(String, Params)> = Vec::new();

    let skip = |i: &mut usize, f: &dyn Fn(u8) -> bool| {
        while *i < b.len() && f(b[*i]) {
            *i += 1;
        }
    };
    let is_sep = |c: u8| c == b',' || c.is_ascii_whitespace();
    let is_tok = |c: u8| !(c == b',' || c == b'=' || c == b'"' || c.is_ascii_whitespace());

    while i < b.len() {
        skip(&mut i, &is_sep);
        if i >= b.len() {
            break;
        }
        let start = i;
        skip(&mut i, &is_tok);
        if start == i {
            // Stray `=` or `"`: skip it to guarantee progress.
            i += 1;
            continue;
        }
        let token = &value[start..i];
        let mut j = i;
        skip(&mut j, &|c| c.is_ascii_whitespace());
        if j < b.len() && b[j] == b'=' {
            // A `name=value` param of the current challenge.
            j += 1;
            skip(&mut j, &|c| c.is_ascii_whitespace());
            let mut val = String::new();
            if j < b.len() && b[j] == b'"' {
                j += 1;
                let mut raw = Vec::new();
                while j < b.len() && b[j] != b'"' {
                    if b[j] == b'\\' && j + 1 < b.len() {
                        j += 1;
                    }
                    raw.push(b[j]);
                    j += 1;
                }
                j += 1; // closing quote
                val.push_str(&String::from_utf8_lossy(&raw));
            } else {
                let s = j;
                skip(&mut j, &|c| c != b',' && !c.is_ascii_whitespace());
                val.push_str(&value[s..j]);
            }
            i = j.min(b.len());
            if let Some((_, params)) = out.last_mut() {
                params.push((token.to_ascii_lowercase(), val));
            }
        } else {
            out.push((token.to_ascii_lowercase(), Vec::new()));
        }
    }
    out
}

/// All `Digest` challenges across every `WWW-Authenticate` header.
pub fn parse_digest_challenges(resp: &HttpResponse) -> Vec<Challenge> {
    let mut found = Vec::new();
    for h in resp
        .headers
        .iter()
        .filter(|h| h.key.eq_ignore_ascii_case("www-authenticate"))
    {
        for (scheme, params) in parse_challenges(&h.value) {
            if scheme != "digest" {
                continue;
            }
            let mut c = Challenge::default();
            for (k, v) in params {
                match k.as_str() {
                    "realm" => c.realm = v,
                    "nonce" => c.nonce = v,
                    "opaque" => c.opaque = Some(v),
                    "qop" => {
                        c.qop = v
                            .split(',')
                            .map(|q| q.trim().to_ascii_lowercase())
                            .filter(|q| !q.is_empty())
                            .collect()
                    }
                    "algorithm" => c.algorithm = Some(v),
                    "stale" => c.stale = v.eq_ignore_ascii_case("true"),
                    "userhash" => c.userhash = v.eq_ignore_ascii_case("true"),
                    _ => {}
                }
            }
            found.push(c);
        }
    }
    found
}

// ---------------------------------------------------------------------------
// Computation
// ---------------------------------------------------------------------------

fn quote(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        if c == '"' || c == '\\' {
            o.push('\\');
        }
        o.push(c);
    }
    o.push('"');
    o
}

/// Build the value of the `Authorization` header (`Digest ...`).
pub fn authorization(
    cfg: &DigestAuth,
    method: &str,
    uri: &str,
    challenge: &Challenge,
    cnonce: &str,
    nc: u32,
) -> Result<String, AuthError> {
    let alg_name = challenge.algorithm.as_deref().unwrap_or("MD5");
    let (hash, sess) = parse_algorithm(alg_name)
        .ok_or_else(|| AuthError::Config(format!("unsupported digest algorithm {alg_name}")))?;

    let use_auth = challenge.qop.iter().any(|q| q == "auth");
    if !challenge.qop.is_empty() && !use_auth {
        return Err(AuthError::Config("qop auth-int not supported".into()));
    }

    let nc = format!("{nc:08x}");
    let realm = &challenge.realm;
    let nonce = &challenge.nonce;

    let mut ha1 = hash.hex(&format!("{}:{realm}:{}", cfg.username, cfg.password));
    if sess {
        ha1 = hash.hex(&format!("{ha1}:{nonce}:{cnonce}"));
    }
    let ha2 = hash.hex(&format!("{method}:{uri}"));
    let response = if use_auth {
        hash.hex(&format!("{ha1}:{nonce}:{nc}:{cnonce}:auth:{ha2}"))
    } else {
        hash.hex(&format!("{ha1}:{nonce}:{ha2}"))
    };

    let username = if challenge.userhash {
        hash.hex(&format!("{}:{realm}", cfg.username))
    } else {
        cfg.username.clone()
    };

    let mut v = format!(
        "Digest username={}, realm={}, nonce={}, uri={}",
        quote(&username),
        quote(realm),
        quote(nonce),
        quote(uri)
    );
    if let Some(a) = &challenge.algorithm {
        v.push_str(&format!(", algorithm={a}"));
    }
    v.push_str(&format!(", response={}", quote(&response)));
    if let Some(o) = &challenge.opaque {
        v.push_str(&format!(", opaque={}", quote(o)));
    }
    if use_auth {
        v.push_str(&format!(", qop=auth, nc={nc}, cnonce={}", quote(cnonce)));
    }
    if challenge.userhash {
        v.push_str(", userhash=true");
    }
    Ok(v)
}

fn request_uri(url: &str) -> Result<String, AuthError> {
    let u = url::Url::parse(url).map_err(|e| AuthError::Config(format!("digest: bad url: {e}")))?;
    let mut uri = u.path().to_owned();
    if uri.is_empty() {
        uri.push('/');
    }
    if let Some(q) = u.query() {
        uri.push('?');
        uri.push_str(q);
    }
    Ok(uri)
}

/// Given a 401 response, build the retried request carrying an
/// `Authorization: Digest ...` header. Return `Ok(None)` when the response
/// has no Digest challenge.
pub fn challenge(
    cfg: &DigestAuth,
    req: &PreparedRequest,
    resp: &HttpResponse,
) -> Result<Option<PreparedRequest>, AuthError> {
    let challenges = parse_digest_challenges(resp);
    if challenges.is_empty() {
        return Ok(None);
    }
    // Prefer SHA-256 over MD5; ignore challenges with unknown algorithms.
    let chosen = challenges
        .iter()
        .filter_map(|c| {
            let name = c.algorithm.as_deref().unwrap_or("MD5");
            parse_algorithm(name).map(|(h, _)| (u8::from(h == Hash::Sha256), c))
        })
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, c)| c);
    let Some(chosen) = chosen else {
        let name = challenges[0].algorithm.as_deref().unwrap_or("MD5");
        return Err(AuthError::Config(format!(
            "unsupported digest algorithm {name}"
        )));
    };

    let uri = request_uri(&req.url)?;
    let cnonce = uuid::Uuid::new_v4().simple().to_string();
    let value = authorization(cfg, &req.method, &uri, chosen, &cnonce, 1)?;

    let mut retry = req.clone();
    retry
        .headers
        .retain(|h| !h.key.eq_ignore_ascii_case("authorization"));
    retry.headers.push(Header {
        key: "Authorization".into(),
        value,
    });
    Ok(Some(retry))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{PreparedBody, Timing};
    use bytes::Bytes;

    fn cfg(user: &str, pass: &str) -> DigestAuth {
        DigestAuth {
            username: user.into(),
            password: pass.into(),
        }
    }

    fn resp(headers: &[(&str, &str)]) -> HttpResponse {
        HttpResponse {
            status: 401,
            status_text: "Unauthorized".into(),
            http_version: "HTTP/1.1".into(),
            final_url: "http://x/".into(),
            headers: headers
                .iter()
                .map(|(k, v)| Header {
                    key: (*k).into(),
                    value: (*v).into(),
                })
                .collect(),
            body: Bytes::new(),
            spool: None,
            request: None,
            timing: Timing {
                headers_ms: 0,
                total_ms: 0,
                ..Timing::default()
            },
        }
    }

    fn req(url: &str) -> PreparedRequest {
        PreparedRequest {
            method: "GET".into(),
            url: url.into(),
            headers: vec![],
            body: PreparedBody::None,
        }
    }

    fn field<'a>(h: &'a str, name: &str) -> &'a str {
        let pat = format!("{name}=\"");
        let s = h.find(&pat).unwrap() + pat.len();
        &h[s..s + h[s..].find('"').unwrap()]
    }

    fn md5(s: &str) -> String {
        Hash::Md5.hex(s)
    }

    #[test]
    fn rfc2617_vector() {
        let c = Challenge {
            realm: "testrealm@host.com".into(),
            nonce: "dcd98b7102dd2f0e8b11d0f600bfb0c093".into(),
            opaque: Some("5ccc069c403ebaf9f0171e9517f40e41".into()),
            qop: vec!["auth".into(), "auth-int".into()],
            ..Default::default()
        };
        let h = authorization(
            &cfg("Mufasa", "Circle Of Life"),
            "GET",
            "/dir/index.html",
            &c,
            "0a4f113b",
            1,
        )
        .unwrap();
        assert_eq!(field(&h, "response"), "6629fae49393a05397450978507c4ef1");
        assert!(h.contains("qop=auth, nc=00000001"));
        assert!(h.contains(r#"opaque="5ccc069c403ebaf9f0171e9517f40e41""#));
    }

    fn rfc7616(alg: &str) -> String {
        let c = Challenge {
            realm: "http-auth@example.org".into(),
            nonce: "7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v".into(),
            opaque: Some("FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS".into()),
            qop: vec!["auth".into()],
            algorithm: Some(alg.into()),
            ..Default::default()
        };
        authorization(
            &cfg("Mufasa", "Circle of Life"),
            "GET",
            "/dir/index.html",
            &c,
            "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ",
            1,
        )
        .unwrap()
    }

    #[test]
    fn rfc7616_sha256_vector() {
        let h = rfc7616("SHA-256");
        assert_eq!(
            field(&h, "response"),
            "753927fa0e85d155564e2e272a28d1802ca10daf4496794697cf8db5856cb6c1"
        );
        assert!(h.contains("algorithm=SHA-256,"));
    }

    #[test]
    fn rfc7616_md5_vector() {
        let h = rfc7616("MD5");
        assert_eq!(field(&h, "response"), "8ca523f5e9506fed4657c9700eebdbec");
    }

    #[test]
    fn rfc2069_form_has_no_qop() {
        let c = Challenge {
            realm: "r".into(),
            nonce: "n".into(),
            ..Default::default()
        };
        let h = authorization(&cfg("u", "p"), "GET", "/", &c, "cn", 1).unwrap();
        assert!(!h.contains("qop") && !h.contains("nc=") && !h.contains("cnonce"));
        let ha1 = md5("u:r:p");
        let ha2 = md5("GET:/");
        assert_eq!(field(&h, "response"), md5(&format!("{ha1}:n:{ha2}")));
    }

    #[test]
    fn sess_variant_computes() {
        let c = Challenge {
            realm: "r".into(),
            nonce: "n".into(),
            qop: vec!["auth".into()],
            algorithm: Some("MD5-sess".into()),
            ..Default::default()
        };
        let h = authorization(&cfg("u", "p"), "GET", "/", &c, "cn", 1).unwrap();
        let ha1 = md5(&format!("{}:n:cn", md5("u:r:p")));
        let ha2 = md5("GET:/");
        assert_eq!(
            field(&h, "response"),
            md5(&format!("{ha1}:n:00000001:cn:auth:{ha2}"))
        );
        assert!(h.contains("algorithm=MD5-sess,"));
    }

    #[test]
    fn userhash_hashes_username() {
        let c = Challenge {
            realm: "r".into(),
            nonce: "n".into(),
            qop: vec!["auth".into()],
            userhash: true,
            ..Default::default()
        };
        let h = authorization(&cfg("u", "p"), "GET", "/", &c, "cn", 1).unwrap();
        assert_eq!(field(&h, "username"), md5("u:r"));
        assert!(h.ends_with("userhash=true"));
    }

    #[test]
    fn auth_int_only_and_unknown_algorithm_error() {
        let c = Challenge {
            qop: vec!["auth-int".into()],
            ..Default::default()
        };
        assert_eq!(
            authorization(&cfg("u", "p"), "GET", "/", &c, "c", 1),
            Err(AuthError::Config("qop auth-int not supported".into()))
        );
        let c = Challenge {
            algorithm: Some("SHA-512".into()),
            ..Default::default()
        };
        assert!(matches!(
            authorization(&cfg("u", "p"), "GET", "/", &c, "c", 1),
            Err(AuthError::Config(_))
        ));
    }

    #[test]
    fn parses_multiple_challenges_in_one_header() {
        let r = resp(&[(
            "WWW-Authenticate",
            r#"Basic realm="x", Digest realm="y", nonce="abc", qop="auth, auth-int", algorithm=SHA-256, stale=TRUE"#,
        )]);
        let cs = parse_digest_challenges(&r);
        assert_eq!(cs.len(), 1);
        assert_eq!(cs[0].realm, "y");
        assert_eq!(cs[0].nonce, "abc");
        assert_eq!(cs[0].qop, vec!["auth", "auth-int"]);
        assert_eq!(cs[0].algorithm.as_deref(), Some("SHA-256"));
        assert!(cs[0].stale);
    }

    #[test]
    fn parses_quoted_commas_escapes_and_case() {
        let r = resp(&[(
            "www-authenticate",
            r#"DIGEST REALM="a, \"b\" c", NONCE="n1", Opaque="o""#,
        )]);
        let cs = parse_digest_challenges(&r);
        assert_eq!(cs[0].realm, r#"a, "b" c"#);
        assert_eq!(cs[0].nonce, "n1");
        assert_eq!(cs[0].opaque.as_deref(), Some("o"));
    }

    #[test]
    fn no_digest_returns_none() {
        let r = resp(&[("WWW-Authenticate", r#"Basic realm="x""#)]);
        assert_eq!(challenge(&cfg("u", "p"), &req("http://h/"), &r), Ok(None));
        let r = resp(&[]);
        assert_eq!(challenge(&cfg("u", "p"), &req("http://h/"), &r), Ok(None));
    }

    #[test]
    fn prefers_sha256_across_headers_and_replaces_authorization() {
        let r = resp(&[
            (
                "WWW-Authenticate",
                r#"Digest realm="r", nonce="n", qop="auth""#,
            ),
            (
                "WWW-Authenticate",
                r#"Digest realm="r", nonce="n", qop="auth", algorithm=SHA-256"#,
            ),
        ]);
        let mut q = req("http://h/a/b?x=1");
        q.headers.push(Header {
            key: "authorization".into(),
            value: "old".into(),
        });
        let out = challenge(&cfg("u", "p"), &q, &r).unwrap().unwrap();
        let auths: Vec<_> = out
            .headers
            .iter()
            .filter(|h| h.key.eq_ignore_ascii_case("authorization"))
            .collect();
        assert_eq!(auths.len(), 1);
        assert!(auths[0].value.starts_with("Digest "));
        assert!(auths[0].value.contains("algorithm=SHA-256"));
        assert!(auths[0].value.contains(r#"uri="/a/b?x=1""#));
        assert_eq!(field(&auths[0].value, "cnonce").len(), 32);
    }

    #[test]
    fn empty_path_becomes_slash() {
        assert_eq!(request_uri("http://h").unwrap(), "/");
        assert_eq!(request_uri("http://h/p?q=1").unwrap(), "/p?q=1");
    }
}
