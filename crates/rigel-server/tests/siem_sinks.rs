//! Each SIEM sink against a local fake: wiremock for HTTP sinks (webhook, Splunk HEC, OTLP,
//! S3 with SigV4 re-verification) and an in-process rustls server for syslog over TLS.
//! No Docker, no network.

use std::io::Read;
use std::net::TcpListener;
use std::sync::Arc;

use rigel_server::audit::sinks::mac::{self, AwsCreds, SignInput};
use rigel_server::audit::sinks::{self, Kind, SinkSpec};
use serde_json::{Value, json};
use uuid::Uuid;
use wiremock::matchers::{header_exists, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client() -> openidconnect::reqwest::Client {
    openidconnect::reqwest::ClientBuilder::new()
        .redirect(openidconnect::reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

fn events(n: i64) -> Vec<Value> {
    (1..=n)
        .map(|seq| {
            json!({
                "event_id": format!("org:{seq}"), "org_id": "11111111-1111-1111-1111-111111111111",
                "seq": seq, "ts_micros": 1_700_000_000_000_000i64 + seq, "event": "team.create",
                "category": "membership", "outcome": "success", "actor": "a@x.example",
                "actor_id": null, "target": "teams", "ip": "10.0.0.1", "user_agent": "ua",
                "request_id": "rid", "method": "POST", "path": "/p", "status": 201,
                "detail": {}, "hash": "ab"
            })
        })
        .collect()
}

fn spec(kind: Kind, config: Value, secret: Option<&str>) -> SinkSpec {
    SinkSpec {
        kind,
        org_id: Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap(),
        config,
        secret: secret.map(String::from),
    }
}

#[tokio::test]
async fn webhook_is_hmac_signed_and_retries_with_backoff() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(2)
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&srv)
        .await;
    let key = "0123456789abcdef-signing-key";
    let s = spec(
        Kind::Webhook,
        json!({"url": format!("{}/hook", srv.uri()), "retries": 3, "retry_base_ms": 1}),
        Some(key),
    );
    sinks::deliver(&client(), &s, &events(2)).await.unwrap();
    let reqs = srv.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 3, "two 503s then success");
    // Re-verify the signature the receiver would compute.
    let r = reqs.last().unwrap();
    let ts = r
        .headers
        .get("x-rigel-timestamp")
        .unwrap()
        .to_str()
        .unwrap();
    let sig = r
        .headers
        .get("x-rigel-signature")
        .unwrap()
        .to_str()
        .unwrap();
    let body = std::str::from_utf8(&r.body).unwrap();
    let want = hex::encode(mac::hmac_sha256(
        key.as_bytes(),
        format!("{ts}.{body}").as_bytes(),
    ));
    assert_eq!(sig, format!("sha256={want}"));
    let v: Value = serde_json::from_str(body).unwrap();
    assert_eq!(v["events"].as_array().unwrap().len(), 2);
    assert_eq!(v["events"][0]["event_id"], "org:1");
    assert!(!body.contains(key), "the key never travels");
}

#[tokio::test]
async fn webhook_does_not_retry_client_errors() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(400))
        .mount(&srv)
        .await;
    let s = spec(
        Kind::Webhook,
        json!({"url": format!("{}/h", srv.uri()), "retries": 3, "retry_base_ms": 1}),
        Some("0123456789abcdef"),
    );
    let e = sinks::deliver(&client(), &s, &events(1)).await.unwrap_err();
    assert!(e.contains("400"), "{e}");
    assert_eq!(srv.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn splunk_hec_envelopes() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/services/collector/event"))
        .and(wiremock::matchers::header(
            "authorization",
            "Splunk hec-token-1",
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"text": "Success", "code": 0})),
        )
        .mount(&srv)
        .await;
    let s = spec(
        Kind::Splunk,
        json!({"url": srv.uri(), "index": "audit", "sourcetype": "rigel:audit"}),
        Some("hec-token-1"),
    );
    sinks::deliver(&client(), &s, &events(2)).await.unwrap();
    let body = String::from_utf8(srv.received_requests().await.unwrap()[0].body.clone()).unwrap();
    let docs: Vec<Value> = serde_json::Deserializer::from_str(&body)
        .into_iter::<Value>()
        .map(Result::unwrap)
        .collect();
    assert_eq!(docs.len(), 2);
    assert_eq!(docs[0]["index"], "audit");
    assert_eq!(docs[0]["event"]["event_id"], "org:1");
    assert!(docs[0]["time"].as_f64().unwrap() > 1.6e9);
    assert!(!body.contains("hec-token-1"));
}

#[tokio::test]
async fn splunk_rejection_is_an_error() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&srv)
        .await;
    let s = spec(Kind::Splunk, json!({"url": srv.uri()}), Some("bad"));
    assert!(sinks::deliver(&client(), &s, &events(1)).await.is_err());
}

#[tokio::test]
async fn otlp_http_json_logs() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/logs"))
        .and(header_exists("authorization"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&srv)
        .await;
    let s = spec(Kind::Otlp, json!({"url": srv.uri()}), Some("otel-bearer"));
    let mut ev = events(2);
    ev[1]["outcome"] = json!("denied");
    sinks::deliver(&client(), &s, &ev).await.unwrap();
    let req = &srv.received_requests().await.unwrap()[0];
    assert_eq!(
        req.headers.get("authorization").unwrap(),
        "Bearer otel-bearer"
    );
    let v: Value = serde_json::from_slice(&req.body).unwrap();
    let recs = &v["resourceLogs"][0]["scopeLogs"][0]["logRecords"];
    assert_eq!(recs.as_array().unwrap().len(), 2);
    assert_eq!(recs[0]["severityText"], "INFO");
    assert_eq!(recs[1]["severityText"], "WARN");
    assert_eq!(recs[0]["timeUnixNano"], "1700000000000001000");
    assert_eq!(recs[0]["body"]["stringValue"], "team.create");
    let attrs = recs[0]["attributes"].as_array().unwrap();
    assert!(
        attrs
            .iter()
            .any(|a| a["key"] == "rigel.audit.event_id" && a["value"]["stringValue"] == "org:1")
    );
    let res = &v["resourceLogs"][0]["resource"]["attributes"];
    assert!(
        res.as_array()
            .unwrap()
            .iter()
            .any(|a| a["key"] == "service.name")
    );
}

#[tokio::test]
async fn s3_put_is_sigv4_signed_and_reverifies() {
    let srv = MockServer::start().await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&srv)
        .await;
    let creds = json!({"access_key_id": "AKIDEXAMPLE", "secret_access_key": "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"});
    let s = spec(
        Kind::S3,
        json!({"endpoint": srv.uri(), "region": "eu-west-1", "bucket": "audit-logs", "prefix": "siem/"}),
        Some(&creds.to_string()),
    );
    sinks::deliver(&client(), &s, &events(3)).await.unwrap();
    let req = &srv.received_requests().await.unwrap()[0];

    // Object key: <prefix>/<org>/<yyyy>/<mm>/<dd>/<first>-<last>.ndjson, path-style.
    let p = req.url.path();
    assert!(
        p.starts_with("/audit-logs/siem/11111111-1111-1111-1111-111111111111/")
            && p.ends_with("00000000000000000001-00000000000000000003.ndjson"),
        "{p}"
    );
    let body = std::str::from_utf8(&req.body).unwrap();
    assert_eq!(body.lines().count(), 3);

    // Re-verify: an independent receiver recomputes the signature from what it received.
    let h = |n: &str| req.headers.get(n).map(|v| v.to_str().unwrap().to_string());
    assert_eq!(
        h("x-amz-content-sha256").unwrap(),
        mac::sha256_hex(&req.body)
    );
    let amz_date = h("x-amz-date").unwrap();
    let host = h("host").unwrap();
    let headers = vec![
        ("host".to_string(), host),
        (
            "x-amz-content-sha256".to_string(),
            h("x-amz-content-sha256").unwrap(),
        ),
        ("x-amz-date".to_string(), amz_date.clone()),
        ("content-type".to_string(), h("content-type").unwrap()),
    ];
    let want = mac::authorization(
        &AwsCreds {
            access_key_id: "AKIDEXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
            session_token: None,
        },
        &SignInput {
            method: "PUT",
            canonical_uri: p,
            canonical_query: "",
            headers: &headers,
            payload_hash: &mac::sha256_hex(&req.body),
            amz_date: &amz_date,
            region: "eu-west-1",
            service: "s3",
        },
    );
    assert_eq!(h("authorization").unwrap(), want);
    assert!(want.contains("/eu-west-1/s3/aws4_request"));
    assert!(
        !req.headers
            .iter()
            .any(|(_, v)| v.to_str().unwrap_or("").contains("wJalrXUtnFEMI"))
    );
}

fn tls_fixture() -> (String, Arc<rustls::ServerConfig>) {
    let ck = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let cert = ck.cert.der().clone();
    let key = rustls::pki_types::PrivateKeyDer::try_from(ck.signing_key.serialize_der()).unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    (ck.cert.pem(), Arc::new(cfg))
}

/// One-shot TLS syslog receiver: returns everything the client sent.
fn syslog_receiver(cfg: Arc<rustls::ServerConfig>) -> (u16, std::thread::JoinHandle<Vec<u8>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        let (tcp, _) = l.accept().unwrap();
        tcp.set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let conn = rustls::ServerConnection::new(cfg).unwrap();
        let mut s = rustls::StreamOwned::new(conn, tcp);
        let mut got = Vec::new();
        let _ = s.read_to_end(&mut got);
        got
    });
    (port, h)
}

#[tokio::test]
async fn syslog_rfc5424_over_tls_with_octet_counting() {
    let (ca_pem, cfg) = tls_fixture();
    let (port, rx) = syslog_receiver(cfg);
    let s = spec(
        Kind::Syslog,
        json!({"host": "localhost", "port": port, "ca_pem": ca_pem, "hostname": "rigel-1"}),
        None,
    );
    sinks::deliver(&client(), &s, &events(2)).await.unwrap();
    let got = tokio::task::spawn_blocking(move || rx.join().unwrap())
        .await
        .unwrap();
    let text = String::from_utf8(got).unwrap();
    // Parse the octet-counted frames.
    let mut rest = text.as_str();
    let mut msgs = Vec::new();
    while !rest.is_empty() {
        let (len, tail) = rest.split_once(' ').unwrap();
        let n: usize = len.parse().unwrap();
        msgs.push(&tail[..n]);
        rest = &tail[n..];
    }
    assert_eq!(msgs.len(), 2);
    assert!(
        msgs[0].starts_with(
            "<110>1 2023-11-14T22:13:20.000001Z rigel-1 rigel-server - team.create [rigel@32473 "
        ),
        "{}",
        msgs[0]
    );
    assert!(msgs[0].contains("event_id=\"org:1\""));
    assert!(
        msgs[0].ends_with('}'),
        "JSON body follows the structured data"
    );
}

#[tokio::test]
async fn syslog_refuses_an_untrusted_server_certificate() {
    let (_good, cfg) = tls_fixture();
    let (other_ca, _) = tls_fixture();
    let (port, rx) = syslog_receiver(cfg);
    let s = spec(
        Kind::Syslog,
        json!({"host": "localhost", "port": port, "ca_pem": other_ca}),
        None,
    );
    assert!(sinks::deliver(&client(), &s, &events(1)).await.is_err());
    let got = tokio::task::spawn_blocking(move || rx.join().unwrap())
        .await
        .unwrap();
    assert!(
        got.is_empty(),
        "nothing is sent before the certificate is trusted"
    );
}
