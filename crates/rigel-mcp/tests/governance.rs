//! The project's governance policy (`.rigel/policy.toml`, trusted in these tests through
//! `RIGEL_TRUST_POLICY_FILES`) applies to an agent's runs and connection checks as it does
//! to `rigel run` (RIGEL-AUDIT-101): a run it refuses is refused before anything is sent.

mod common;

use common::{Fixture, TestClient};
use rigel_model::{Environment, Variable};
use serde_json::json;

fn no() -> TestClient {
    TestClient { elicit: None }
}

/// A governance policy allowing only `api.example.com`: the fixture's mock API (127.0.0.1)
/// is refused.
fn write_governance(f: &Fixture) {
    let p = f.root.join(".rigel/policy.toml");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(
        p,
        "version = 1\n[[rule]]\nid = \"hosts\"\nallow_hosts = [\"api.example.com\"]\n",
    )
    .unwrap();
}

fn dev(f: &Fixture, vars: &[(&str, &str)]) {
    f.add_env(Environment {
        name: "dev".into(),
        color: None,
        variables: vars
            .iter()
            .map(|(k, v)| Variable {
                key: (*k).into(),
                value: (*v).into(),
                secret: false,
                enabled: true,
                description: Default::default(),
            })
            .collect(),
        hosts: Default::default(),
    });
}

async fn sent(f: &Fixture) -> usize {
    f.api.received_requests().await.map_or(0, |r| r.len())
}

#[tokio::test]
async fn runs_follow_the_governance_policy() {
    let f = Fixture::new().await;
    dev(&f, &[]);
    let mut s = f.connect(no()).await;
    // No governance policy: the run goes through.
    let (t, err) = s
        .call(
            "run_request",
            json!({"path": "checks/status.req.toml", "env": "dev"}),
        )
        .await;
    assert!(!err, "{t}");
    let before = sent(&f).await;
    assert!(before > 0);

    write_governance(&f);
    for (tool, args) in [
        (
            "run_request",
            json!({"path": "checks/status.req.toml", "env": "dev"}),
        ),
        ("run_collection", json!({"folder": "checks", "env": "dev"})),
        ("run", json!({"env": "dev"})),
        (
            "send_request",
            json!({"method": "GET", "url": "{{base_url}}/small", "env": "dev"}),
        ),
    ] {
        let (t, err) = s.call(tool, args).await;
        assert!(err, "{tool}: {t}");
        assert!(
            t.contains("policy refused this run") || t.contains("refused by policy"),
            "{tool}: {t}"
        );
        assert!(t.contains("hosts"), "{tool}: {t}");
    }
    assert_eq!(sent(&f).await, before, "a refused run sent a request");
}

#[tokio::test]
async fn test_connection_follows_the_governance_policy() {
    let f = Fixture::new().await;
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    dev(&f, &[("mail_port", &port.to_string())]);
    let mut s = f.connect(no()).await;
    s.call_json(
        "create_connection",
        json!({"name": "mail", "kind": "smtp",
               "settings": {"host": "127.0.0.1", "port": "{{mail_port}}"}}),
    )
    .await;
    write_governance(&f);
    let (t, err) = s
        .call("test_connection", json!({"name": "mail", "env": "dev"}))
        .await;
    assert!(err, "{t}");
    assert!(t.contains("127.0.0.1"), "{t}");
}

fn write_policy_text(f: &Fixture, text: &str) {
    let p = f.root.join(".rigel/policy.toml");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A redirect hop to a host the governance policy refuses is not followed, even where the
/// agent policy allows it.
#[tokio::test]
async fn redirect_hops_follow_the_governance_policy() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let f = Fixture::new().await;
    dev(&f, &[]);
    let other = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("landed"))
        .mount(&other)
        .await;
    Mock::given(method("GET"))
        .and(path("/hop"))
        .respond_with(ResponseTemplate::new(302).insert_header(
            "location",
            format!("http://localhost:{}/x", other.address().port()),
        ))
        .mount(&f.api)
        .await;
    let r = rigel_model::Request::new("Hop", "GET", "{{base_url}}/hop");
    rigel_model::fs::save_request(&f.root.join("hop.req.toml"), &r).unwrap();
    f.write_policy("allowed_hosts = [\"127.0.0.1\", \"localhost\"]\n");
    write_policy_text(
        &f,
        "version = 1\n[[rule]]\nid = \"hosts\"\nallow_hosts = [\"127.0.0.1\"]\n",
    );
    let mut s = f.connect(no()).await;
    let (t, err) = s
        .call("run_request", json!({"path": "hop.req.toml", "env": "dev"}))
        .await;
    assert!(err, "{t}");
    assert!(t.contains("localhost"), "{t}");
    assert_eq!(
        other.received_requests().await.map_or(0, |r| r.len()),
        0,
        "the refused hop was sent"
    );
}

/// `forbid_insecure_tls` refuses a request that skips certificate checks.
#[tokio::test]
async fn insecure_requests_follow_forbid_insecure_tls() {
    let f = Fixture::new().await;
    dev(&f, &[]);
    let mut r = rigel_model::Request::new("Insecure", "GET", "{{base_url}}/small");
    r.settings.verify_tls = false;
    rigel_model::fs::save_request(&f.root.join("insecure.req.toml"), &r).unwrap();
    write_policy_text(
        &f,
        "version = 1\n[[rule]]\nid = \"tls\"\nforbid_insecure_tls = true\n",
    );
    let mut s = f.connect(no()).await;
    let before = sent(&f).await;
    let (t, err) = s
        .call(
            "run_request",
            json!({"path": "insecure.req.toml", "env": "dev"}),
        )
        .await;
    assert!(err, "{t}");
    assert!(t.contains("verify_tls = false is forbidden"), "{t}");
    assert_eq!(sent(&f).await, before);
}

/// Rules `rigel run` checks only before a run (here `max_timeout_ms`) apply to a request
/// sent on its own too.
#[tokio::test]
async fn run_request_follows_the_rules_checked_before_a_run() {
    let f = Fixture::new().await;
    dev(&f, &[]);
    let mut r = rigel_model::Request::new("Slow", "GET", "{{base_url}}/small");
    r.settings.timeout_ms = Some(600_000);
    rigel_model::fs::save_request(&f.root.join("slow.req.toml"), &r).unwrap();
    write_policy_text(
        &f,
        "version = 1\n[[rule]]\nid = \"timeouts\"\nmax_timeout_ms = 1000\n",
    );
    let mut s = f.connect(no()).await;
    let before = sent(&f).await;
    let (t, err) = s
        .call(
            "run_request",
            json!({"path": "slow.req.toml", "env": "dev"}),
        )
        .await;
    assert!(err, "{t}");
    assert!(t.contains("timeouts"), "{t}");
    assert_eq!(sent(&f).await, before);
}

/// A read-only environment allows a GET whose OAuth token is fetched with a POST, as
/// `rigel run` does (the token fetch is judged as the policy judges token fetches); and a
/// connection's reachability probe is not judged as an HTTP method.
#[tokio::test]
async fn read_only_policies_allow_token_fetches_and_probes() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};
    let f = Fixture::new().await;
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    dev(&f, &[("mail_port", &port.to_string())]);
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"access_token": "tok-123", "token_type": "Bearer", "expires_in": 3600}),
        ))
        .mount(&f.api)
        .await;
    let mut r = rigel_model::Request::new("Token", "GET", "{{base_url}}/small");
    r.auth = rigel_model::Auth::OAuth2(Box::new(rigel_model::OAuth2Auth {
        token_url: "{{base_url}}/token".into(),
        client_id: "id".into(),
        client_secret: "secret".into(),
        ..Default::default()
    }));
    rigel_model::fs::save_request(&f.root.join("token.req.toml"), &r).unwrap();
    let mut s = f.connect(no()).await;
    s.call_json(
        "create_connection",
        json!({"name": "mail", "kind": "smtp",
               "settings": {"host": "127.0.0.1", "port": "{{mail_port}}"}}),
    )
    .await;
    write_policy_text(&f, "version = 1\n[[rule]]\nid = \"ro\"\nread_only = true\n");
    let (t, err) = s
        .call(
            "run_request",
            json!({"path": "token.req.toml", "env": "dev"}),
        )
        .await;
    assert!(!err, "{t}");
    assert!(t.contains("\"status\":200"), "{t}");
    let (t, err) = s
        .call("test_connection", json!({"name": "mail", "env": "dev"}))
        .await;
    assert!(!err, "{t}");
}
