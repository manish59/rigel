//! Environment `[hosts]` aliases on HTTP: the name connects to the mapped address while the
//! `Host` header keeps the name.

use rigel_engine::{HttpClient, PreparedBody, PreparedRequest};
use rigel_model::RequestSettings;
use rigel_model::hosts::HostAliases;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn aliases(pairs: &[(&str, &str)]) -> HostAliases {
    let t = pairs
        .iter()
        .map(|(h, ip)| ((*h).to_owned(), ip.parse().unwrap()))
        .collect();
    HostAliases::new(&t)
}

fn get(url: &str) -> PreparedRequest {
    PreparedRequest {
        method: "GET".into(),
        url: url.into(),
        headers: vec![],
        body: PreparedBody::None,
    }
}

#[tokio::test]
async fn an_aliased_name_reaches_the_local_server_and_keeps_its_host_header() {
    let server = MockServer::start().await;
    let port = server.address().port();
    let host = format!("api.myapp.test:{port}");
    Mock::given(method("GET"))
        .and(path("/ping"))
        .and(header("host", host.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_string("pong"))
        .mount(&server)
        .await;

    let http = HttpClient::default();
    let url = format!("http://api.myapp.test:{port}/ping");
    // No alias: the name does not resolve.
    assert!(
        http.send(&get(&url), &RequestSettings::default())
            .await
            .is_err()
    );
    // With the alias (wildcard form too) it connects, and the Host header is unchanged.
    for table in [
        aliases(&[("api.myapp.test", "127.0.0.1")]),
        aliases(&[("*.myapp.test", "127.0.0.1")]),
    ] {
        http.set_host_aliases(table);
        let r = http
            .send(&get(&url), &RequestSettings::default())
            .await
            .unwrap();
        assert_eq!(r.status, 200);
    }
}
