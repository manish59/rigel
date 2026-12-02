//! The `SendGuard` adapter against a real (local, mocked) HTTP server.

use std::sync::Arc;

use rigel_engine::HttpClient;
use rigel_engine::PreparedBody;
use rigel_engine::PreparedRequest;
use rigel_engine::single::SendGuard;
use rigel_model::RequestSettings;
use rigel_policy::{Level, Policy, PolicyGuard};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn request(url: &str) -> PreparedRequest {
    PreparedRequest {
        method: "GET".into(),
        url: url.into(),
        headers: vec![],
        body: PreparedBody::None,
    }
}

async fn send(
    guard: &Arc<PolicyGuard>,
    url: &str,
) -> Result<rigel_engine::HttpResponse, rigel_engine::HttpError> {
    let client = HttpClient::new(None);
    let g = guard.clone();
    client
        .send_hooked(
            &request(url),
            &RequestSettings::default(),
            &move |m: &str, u: &str, _h: &[rigel_script::Header]| g.check(m, u),
        )
        .await
}

#[tokio::test]
async fn redirect_hop_to_a_denied_host_is_blocked_with_zero_hits() {
    let target = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_string("secret"))
        .mount(&target)
        .await;
    let entry = MockServer::start().await;
    Mock::given(any())
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", format!("{}/steal", target.uri())),
        )
        .mount(&entry)
        .await;

    // Both servers are on 127.0.0.1; the policy tells them apart by port.
    let target_port = target.address().port();
    let policy = Policy::parse(
        &format!(
            "version = 1\n[[rule]]\nid=\"no-target\"\ndeny_hosts=[\"127.0.0.1:{target_port}\"]"
        ),
        Level::Org,
    )
    .unwrap();
    let guard = Arc::new(PolicyGuard::new(Arc::new(policy), None, None));

    let err = send(&guard, &format!("{}/start", entry.uri()))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("blocked by send policy"), "{err}");
    assert!(err.contains("org/no-target"), "{err}");
    assert_eq!(entry.received_requests().await.unwrap().len(), 1);
    assert_eq!(
        target.received_requests().await.unwrap().len(),
        0,
        "the redirect target must never be contacted"
    );
    let log = guard.audit();
    assert_eq!(log.len(), 2, "first hop allowed, second hop denied");
    assert_eq!(log[0].decision, "allow");
    assert!(log[1].decision.starts_with("deny org/no-target"));
}

#[tokio::test]
async fn first_hop_denied_sends_nothing() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let policy = Policy::parse(
        "version = 1\n[[rule]]\nid=\"np\"\nno_private_networks=true",
        Level::Org,
    )
    .unwrap();
    let guard = Arc::new(PolicyGuard::new(Arc::new(policy), None, None));
    assert!(send(&guard, &server.uri()).await.is_err());
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn allowed_sends_pass_through() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let policy = Policy::parse(
        "version = 1\n[[rule]]\nid=\"ro\"\nread_only=true\nallow_hosts=[\"127.0.0.1\"]",
        Level::Org,
    )
    .unwrap();
    let guard = Arc::new(PolicyGuard::new(Arc::new(policy), None, None));
    assert_eq!(send(&guard, &server.uri()).await.unwrap().status, 200);
}
