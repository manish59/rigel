//! Resolve-time SSRF guard: a public-looking hostname that resolves to a
//! private address is denied even though the URL check alone allows it.

use std::net::IpAddr;
use std::sync::Arc;

use rigel_engine::single::SendGuard;
use rigel_engine::{HttpClient, PreparedBody, PreparedRequest};
use rigel_model::RequestSettings;
use rigel_policy::{Level, Policy, PolicyGuard};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn guard(body: &str) -> Arc<PolicyGuard> {
    let policy = Policy::parse(&format!("version = 1\n{body}"), Level::Org).unwrap();
    Arc::new(PolicyGuard::new(Arc::new(policy), None, None))
}

/// A client whose DNS says `public.example.test` is `ip`.
fn client(ip: &'static str) -> HttpClient {
    HttpClient::new(None).with_host_override(Arc::new(move |h| {
        (h == "public.example.test").then(|| vec![ip.parse::<IpAddr>().unwrap()])
    }))
}

async fn send(
    http: &HttpClient,
    g: &Arc<PolicyGuard>,
    url: &str,
) -> Result<rigel_engine::HttpResponse, rigel_engine::HttpError> {
    let req = PreparedRequest {
        method: "GET".into(),
        url: url.into(),
        headers: vec![],
        body: PreparedBody::None,
    };
    let gg = g.clone();
    http.send_filtered(
        &req,
        &RequestSettings::default(),
        &move |m: &str, u: &str, _h: &[rigel_script::Header]| gg.check(m, u),
        g.address_filter("GET"),
    )
    .await
}

#[tokio::test]
async fn public_name_resolving_to_loopback_is_denied_with_zero_hits() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let port = server.address().port();
    let g = guard("[[rule]]\nid=\"ssrf\"\nno_private_networks=true");
    let url = format!("http://public.example.test:{port}/");

    // The URL alone passes the policy...
    assert!(g.check("GET", &url).is_ok());
    // ...but the resolved address does not.
    let err = send(&client("127.0.0.1"), &g, &url).await.unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("private network address 127.0.0.1") && msg.contains("ssrf"),
        "{msg}"
    );
    assert!(
        g.denials()
            .iter()
            .any(|d| d.decision == "deny (resolved address)"),
        "{:?}",
        g.audit()
    );
}

#[tokio::test]
async fn deny_cidrs_apply_to_resolved_addresses() {
    let server = MockServer::start().await;
    let port = server.address().port();
    let g = guard("[[rule]]\nid=\"net\"\ndeny_cidrs=[\"127.0.0.0/8\"]");
    let err = send(
        &client("127.0.0.1"),
        &g,
        &format!("http://public.example.test:{port}/"),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("denied network"), "{err}");
}

#[tokio::test]
async fn without_address_rules_nothing_changes() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let port = server.address().port();
    let g = guard("[[rule]]\nid=\"m\"\ndeny_methods=[\"DELETE\"]");
    assert!(g.address_filter("GET").is_none());
    let r = send(
        &client("127.0.0.1"),
        &g,
        &format!("http://public.example.test:{port}/"),
    )
    .await
    .unwrap();
    assert_eq!(r.status, 200);
}
