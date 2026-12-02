//! OAuth 1.0a, Hawk and Akamai EdgeGrid signing against published vectors
//! (RFC 5849 base string, Twitter docs, hawk README) and independently
//! computed (python hmac/hashlib) expected values where noted.

use bytes::Bytes;
use rigel_engine::auth::{akamai, hawk, oauth1};
use rigel_engine::{PreparedBody, PreparedRequest};
use rigel_model::{
    AkamaiAuth, HawkAlgorithm, HawkAuth, OAuth1Auth, OAuth1Placement, OAuth1SignatureMethod,
};
use rigel_script::Header;
use url::Url;

fn h(k: &str, v: &str) -> Header {
    Header {
        key: k.into(),
        value: v.into(),
    }
}

fn req(method: &str, url: &str, headers: Vec<Header>, body: PreparedBody) -> PreparedRequest {
    PreparedRequest {
        method: method.into(),
        url: url.into(),
        headers,
        body,
    }
}

fn auth_header(r: &PreparedRequest) -> String {
    r.headers
        .iter()
        .find(|x| x.key == "Authorization")
        .unwrap()
        .value
        .clone()
}

// ---- OAuth 1.0a ----

fn rfc_params() -> Vec<(String, String)> {
    [
        ("b5", "=%3D"),
        ("a3", "a"),
        ("c@", ""),
        ("a2", "r b"),
        ("oauth_consumer_key", "9djdj82h48djs9d2"),
        ("oauth_token", "kkk9d7dh3k39sjv7"),
        ("oauth_signature_method", "HMAC-SHA1"),
        ("oauth_timestamp", "137131201"),
        ("oauth_nonce", "7d8f3e4a"),
        ("c2", ""),
        ("a3", "2 q"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

const RFC_BASE: &str = "POST&http%3A%2F%2Fexample.com%2Frequest&a2%3Dr%2520b%26a3%3D2%2520q%26a3%3Da%26b5%3D%253D%25253D%26c%2540%3D%26c2%3D%26oauth_consumer_key%3D9djdj82h48djs9d2%26oauth_nonce%3D7d8f3e4a%26oauth_signature_method%3DHMAC-SHA1%26oauth_timestamp%3D137131201%26oauth_token%3Dkkk9d7dh3k39sjv7";

#[test]
fn oauth1_rfc5849_base_string() {
    // RFC 5849 §3.4.1.1 (published).
    let url = Url::parse("http://EXAMPLE.com:80/request?b5=%3D%253D&a3=a&c%40=&a2=r%20b").unwrap();
    assert_eq!(base_of(&url), RFC_BASE);
}

fn base_of(url: &Url) -> String {
    oauth1::base_string("post", url, &rfc_params())
}

fn secrets(method: OAuth1SignatureMethod) -> OAuth1Auth {
    OAuth1Auth {
        signature_method: method,
        consumer_key: "k".into(),
        consumer_secret: "csecret".into(),
        token_secret: "tsecret".into(),
        ..Default::default()
    }
}

#[test]
fn oauth1_hmac_signatures_over_rfc_base_string() {
    // Expected values: python hmac over the RFC base string, key "csecret&tsecret".
    for (m, want) in [
        (
            OAuth1SignatureMethod::HmacSha1,
            "DpkMQCdyUWbFklTxnSH74WmShzI=",
        ),
        (
            OAuth1SignatureMethod::HmacSha256,
            "6mLK+9S48iuinlazUIqVmU5/A9C0yHzrmUhXTcs5Q9c=",
        ),
        (
            OAuth1SignatureMethod::HmacSha512,
            "itoiK6knZ8N0PxQ/elCumHCocw7g8tLZ/BREKGTyd4V2bD3iWS1RZu+uw/nL07cZEP8oX+VJgy16rYknVGkuXA==",
        ),
    ] {
        assert_eq!(oauth1::signature(&secrets(m), RFC_BASE).unwrap(), want);
    }
    assert_eq!(
        oauth1::signature(&secrets(OAuth1SignatureMethod::Plaintext), RFC_BASE).unwrap(),
        "csecret&tsecret"
    );
}

#[test]
fn oauth1_twitter_example() {
    // Twitter "Creating a signature" example (published signature).
    let cfg = OAuth1Auth {
        consumer_key: "xvz1evFS4wEEPTGEFPHBog".into(),
        consumer_secret: "kAcSOqF21Fu85e7zjz7ZN2U4ZRhfV3WpwPAoE3Z7kBw".into(),
        token: "370773112-GmHxMAgYyLbNEtIKZeRNFsMKPR9EyMZeS9weJAEb".into(),
        token_secret: "LswwdoUaIvS8ltyTt5jkRh4J50vUPVVHtR2YPi5kE".into(),
        timestamp: Some("1318622958".into()),
        nonce: Some("kYjzVBB8Y0ZFabxSWbWovY3uYSQ2pTgmZeNu2VS4cg".into()),
        ..Default::default()
    };
    let mut r = req(
        "POST",
        "https://api.twitter.com/1.1/statuses/update.json?include_entities=true",
        vec![h("Content-Type", "application/x-www-form-urlencoded")],
        PreparedBody::Bytes(Bytes::from_static(
            b"status=Hello%20Ladies%20%2B%20Gentlemen%2C%20a%20signed%20OAuth%20request%21",
        )),
    );
    oauth1::apply(&cfg, &mut r).unwrap();
    let a = auth_header(&r);
    assert!(a.starts_with("OAuth oauth_consumer_key=\"xvz1evFS4wEEPTGEFPHBog\""));
    assert!(
        a.contains("oauth_signature=\"hCtSmYh%2BiHYCEqBWrE7C7hYmtUk%3D\""),
        "{a}"
    );
}

fn simple_cfg(placement: OAuth1Placement) -> OAuth1Auth {
    OAuth1Auth {
        consumer_key: "ck".into(),
        consumer_secret: "cs".into(),
        timestamp: Some("1".into()),
        nonce: Some("n".into()),
        placement,
        realm: Some("Example".into()),
        ..Default::default()
    }
}

#[test]
fn oauth1_placements_realm_and_body_hash() {
    let mut r = req("GET", "http://a.test/p?x=1", vec![], PreparedBody::None);
    oauth1::apply(&simple_cfg(OAuth1Placement::Header), &mut r).unwrap();
    let a = auth_header(&r);
    assert!(a.starts_with("OAuth realm=\"Example\", oauth_consumer_key=\"ck\""));
    // realm is not part of the signature: same signature without it.
    let mut cfg2 = simple_cfg(OAuth1Placement::Header);
    cfg2.realm = None;
    let mut r2 = req("GET", "http://a.test/p?x=1", vec![], PreparedBody::None);
    oauth1::apply(&cfg2, &mut r2).unwrap();
    let sig = |s: &str| s.split("oauth_signature=").nth(1).unwrap().to_owned();
    assert_eq!(sig(&a), sig(&auth_header(&r2)));

    let mut r = req("GET", "http://a.test/p?x=1", vec![], PreparedBody::None);
    oauth1::apply(&simple_cfg(OAuth1Placement::Query), &mut r).unwrap();
    assert!(
        r.url
            .starts_with("http://a.test/p?x=1&oauth_consumer_key=ck")
    );
    assert!(r.url.contains("oauth_signature="));
    assert!(r.headers.is_empty());

    let mut r = req("POST", "http://a.test/p", vec![], PreparedBody::None);
    oauth1::apply(&simple_cfg(OAuth1Placement::Body), &mut r).unwrap();
    let PreparedBody::Bytes(b) = &r.body else {
        panic!("body")
    };
    assert!(
        std::str::from_utf8(b)
            .unwrap()
            .starts_with("oauth_consumer_key=ck&")
    );
    assert!(r.headers.iter().any(|x| x.key == "Content-Type"));

    // oauth_body_hash of "hello" with SHA-1 (python: b64(sha1(b"hello"))).
    let mut cfg = simple_cfg(OAuth1Placement::Header);
    cfg.include_body_hash = true;
    let mut r = req(
        "POST",
        "http://a.test/p",
        vec![h("Content-Type", "text/plain")],
        PreparedBody::Bytes(Bytes::from_static(b"hello")),
    );
    oauth1::apply(&cfg, &mut r).unwrap();
    assert!(auth_header(&r).contains("oauth_body_hash=\"qvTGHdzF6KLavt4PO0gs2a6pQ00%3D\""));
}

#[test]
fn oauth1_json_body_placement_rejected() {
    use rigel_engine::auth::AuthError;
    let mut r = req(
        "POST",
        "http://a.test/",
        vec![h("Content-Type", "application/json")],
        PreparedBody::Bytes(Bytes::from_static(b"{}")),
    );
    assert!(matches!(
        oauth1::apply(&simple_cfg(OAuth1Placement::Body), &mut r),
        Err(AuthError::Config(_))
    ));
}

// ---- Hawk ----

fn hawk_cfg() -> HawkAuth {
    HawkAuth {
        id: "dh37fgj492je".into(),
        key: "werxhqb98rpaxn39848xrunpaw3489ruxnpa98w4rxn".into(),
        timestamp: Some("1353832234".into()),
        nonce: Some("j4h3g2".into()),
        ..Default::default()
    }
}

#[test]
fn hawk_readme_vector() {
    // hapijs/hawk published vector (ext "some-app-ext-data").
    let mut cfg = hawk_cfg();
    cfg.ext = Some("some-app-ext-data".into());
    let mut r = req(
        "GET",
        "http://example.com:8000/resource/1?b=1&a=2",
        vec![],
        PreparedBody::None,
    );
    hawk::apply(&cfg, &mut r).unwrap();
    assert_eq!(
        auth_header(&r),
        "Hawk id=\"dh37fgj492je\", ts=\"1353832234\", nonce=\"j4h3g2\", ext=\"some-app-ext-data\", mac=\"6R4rV5iE+NPoym+WwjeHzjAGXUtLNIxmo1vpMofpLAE=\""
    );
}

#[test]
fn hawk_payload_hash_vector_and_mac() {
    // Payload hash: published hawk vector. MACs: python hmac (key 2983d45yun89q).
    assert_eq!(
        hawk::payload_hash(
            HawkAlgorithm::Sha256,
            "text/plain; charset=utf-8",
            b"Thank you for flying Hawk"
        ),
        "Yi9LfIIFRtBEPt74PVmbTF/xVAwPn7ub15ePICfgnuY="
    );
    let mut cfg = hawk_cfg();
    cfg.key = "2983d45yun89q".into();
    cfg.include_payload_hash = true;
    let mut r = req(
        "POST",
        "http://example.com:8000/resource/1?b=1&a=2",
        vec![h("Content-Type", "text/plain")],
        PreparedBody::Bytes(Bytes::from_static(b"Thank you for flying Hawk")),
    );
    hawk::apply(&cfg, &mut r).unwrap();
    let a = auth_header(&r);
    assert!(a.contains("hash=\"Yi9LfIIFRtBEPt74PVmbTF/xVAwPn7ub15ePICfgnuY=\""));
    assert!(
        a.ends_with("mac=\"110tNVI5sIqqUxPA9O8iVXQQxMbB3N9j2snP6ydr7ws=\""),
        "{a}"
    );
}

#[test]
fn hawk_app_dlg_and_sha1() {
    // python hmac; ext "x", app "appid", dlg "dlgid".
    let mut cfg = hawk_cfg();
    cfg.key = "2983d45yun89q".into();
    cfg.ext = Some("x".into());
    cfg.app = Some("appid".into());
    cfg.dlg = Some("dlgid".into());
    let url = "http://example.com:8000/resource/1?b=1&a=2";
    let mut r = req("GET", url, vec![], PreparedBody::None);
    hawk::apply(&cfg, &mut r).unwrap();
    let a = auth_header(&r);
    assert!(
        a.contains(
            "mac=\"G0xeMf/HlViuxGx5bzNv1EmEshy20Hg+HU0tVuwU1SY=\", app=\"appid\", dlg=\"dlgid\""
        ),
        "{a}"
    );
    cfg.algorithm = HawkAlgorithm::Sha1;
    let mut r = req("GET", url, vec![], PreparedBody::None);
    hawk::apply(&cfg, &mut r).unwrap();
    assert!(auth_header(&r).contains("mac=\"wKp6FSYCTkJwoZdlp+BByJVmRqo=\""));
}

// ---- Akamai EdgeGrid ----

fn eg_cfg(headers: &[&str]) -> AkamaiAuth {
    AkamaiAuth {
        access_token: "akab-access-token-xxx-xxxxxxxxxxxxxxxx".into(),
        client_token: "akab-client-token-xxx-xxxxxxxxxxxxxxxx".into(),
        client_secret: "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx=".into(),
        headers_to_sign: headers.iter().map(|s| s.to_string()).collect(),
        max_body: Some(2048),
        nonce: Some("nonce-xx-xxxx-xxxx-xxxx-xxxxxxxxxxxx".into()),
        timestamp: Some("20140321T19:34:21+0000".into()),
    }
}

const EG_BASE: &str = "https://akab-baseurl-xxx-xxxxxxxxxxxxxxxx.luna.akamaiapis.net";
const EG_PREFIX: &str = "EG1-HMAC-SHA256 client_token=akab-client-token-xxx-xxxxxxxxxxxxxxxx;access_token=akab-access-token-xxx-xxxxxxxxxxxxxxxx;timestamp=20140321T19:34:21+0000;nonce=nonce-xx-xxxx-xxxx-xxxx-xxxxxxxxxxxx;signature=";

// Inputs follow akamai/AkamaiOPEN-edgegrid-python testdata.json; expected
// signatures were computed independently with python hmac/hashlib.
#[test]
fn edgegrid_vectors() {
    let cases: Vec<(&str, &str, Vec<Header>, PreparedBody, &str)> = vec![
        (
            "GET",
            "/testapi/v1/t1",
            vec![],
            PreparedBody::None,
            "60dN1yJaKSyWmouuoyFh7s9KLc/pTwOPT7Lf0z0mC6s=",
        ),
        (
            "GET",
            "/testapi/v1/t3?p=1",
            vec![
                h("X-Test1", "v1"),
                h("X-Test2", "  v2   a b "),
                h("X-Other", "z"),
            ],
            PreparedBody::None,
            "NB8h1901iH24cKmwAGib3qYcaCJI2oV5PIv+zeAhk5Y=",
        ),
        (
            "POST",
            "/testapi/v1/t3",
            vec![],
            PreparedBody::Bytes(Bytes::from_static(b"datadatadatadatadatadatadatadata")),
            "7G1uJ965ug5WTKSr/uKwH0l3b/LEZKOyyLATME1xuEY=",
        ),
        (
            "POST",
            "/testapi/v1/t3",
            vec![],
            PreparedBody::Bytes(Bytes::from(vec![b'd'; 3000])),
            "nUpTXJibqmtRUbg+hz9rPr15DqAHhyMCvSbCKRatf38=",
        ),
    ];
    for (m, path, hs, body, sig) in cases {
        let mut r = req(m, &format!("{EG_BASE}{path}"), hs, body);
        akamai::apply(&eg_cfg(&["X-Test1", "X-Test2", "X-Test3"]), &mut r).unwrap();
        assert_eq!(auth_header(&r), format!("{EG_PREFIX}{sig}"), "{m} {path}");
    }
}

#[test]
fn edgegrid_generates_timestamp_and_nonce() {
    let mut cfg = eg_cfg(&[]);
    cfg.timestamp = None;
    cfg.nonce = None;
    let mut r = req("GET", &format!("{EG_BASE}/x"), vec![], PreparedBody::None);
    akamai::apply(&cfg, &mut r).unwrap();
    let a = auth_header(&r);
    assert!(
        a.contains(";timestamp=20") && a.contains("+0000;nonce="),
        "{a}"
    );
}

#[test]
fn oauth1_rsa_signatures_verify_with_public_key() {
    use base64::Engine as _;
    use rsa::pkcs8::DecodePrivateKey;
    use rsa::signature::Verifier;

    // Throwaway 2048-bit test key (generated with openssl; not a secret).
    let pem = include_str!("fixtures/oauth1_rsa_test_key.pem").to_owned();
    let public = rsa::PrivateKey::from_pkcs8_pem(&pem)
        .unwrap()
        .to_public_key();
    let base = "POST&http%3A%2F%2Fexample.com%2Frequest&a%3D1";
    let sig_of = |m| {
        let mut cfg = secrets(m);
        cfg.consumer_secret = pem.clone();
        let sig = oauth1::signature(&cfg, base).unwrap();
        base64::engine::general_purpose::STANDARD
            .decode(sig)
            .unwrap()
    };

    let s = sig_of(OAuth1SignatureMethod::RsaSha1);
    let sig = rsa::pkcs1v15::Signature::try_from(s.as_slice()).unwrap();
    rsa::pkcs1v15::VerifyingKey::<sha1::Sha1>::new(public.clone())
        .verify(base.as_bytes(), &sig)
        .unwrap();

    let s = sig_of(OAuth1SignatureMethod::RsaSha256);
    let sig = rsa::pkcs1v15::Signature::try_from(s.as_slice()).unwrap();
    rsa::pkcs1v15::VerifyingKey::<rsa::sha2::Sha256>::new(public.clone())
        .verify(base.as_bytes(), &sig)
        .unwrap();

    let s = sig_of(OAuth1SignatureMethod::RsaSha512);
    let sig = rsa::pkcs1v15::Signature::try_from(s.as_slice()).unwrap();
    rsa::pkcs1v15::VerifyingKey::<rsa::sha2::Sha512>::new(public)
        .verify(base.as_bytes(), &sig)
        .unwrap();

    // Full `apply` puts the signature in the header; a non-PEM key is a config error.
    let mut cfg = simple_cfg(OAuth1Placement::Header);
    cfg.signature_method = OAuth1SignatureMethod::RsaSha1;
    cfg.consumer_secret = pem;
    let mut r = req("GET", "http://a.test/", vec![], PreparedBody::None);
    oauth1::apply(&cfg, &mut r).unwrap();
    assert!(auth_header(&r).contains("oauth_signature_method=\"RSA-SHA1\""));
    cfg.consumer_secret = "not a key".into();
    let mut r = req("GET", "http://a.test/", vec![], PreparedBody::None);
    assert!(oauth1::apply(&cfg, &mut r).is_err());
}
