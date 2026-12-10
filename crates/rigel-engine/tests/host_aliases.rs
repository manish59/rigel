//! Environment `[hosts]` aliases on HTTP: the name connects to the mapped address while the
//! `Host` header keeps the name, and a connection made under one alias set is never reused
//! under another. No real DNS: the fallback resolver is a counting host override.

use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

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

/// A client whose fallback resolver counts lookups and answers 127.0.0.1.
fn client() -> (HttpClient, Arc<AtomicUsize>) {
    let lookups = Arc::new(AtomicUsize::new(0));
    let l = lookups.clone();
    let http = HttpClient::default().with_host_override(Arc::new(move |_| {
        l.fetch_add(1, Ordering::SeqCst);
        Some(vec!["127.0.0.1".parse::<IpAddr>().unwrap()])
    }));
    (http, lookups)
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

    let (http, lookups) = client();
    let url = format!("http://api.myapp.test:{port}/ping");
    // Exact and wildcard aliases both answer before the fallback resolver is asked.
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
    assert_eq!(lookups.load(Ordering::SeqCst), 0, "the alias answered");
}

#[tokio::test]
async fn switching_aliases_off_does_not_reuse_the_aliased_connection() {
    let server = MockServer::start().await;
    let port = server.address().port();
    Mock::given(method("GET"))
        .and(path("/ping"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let (http, lookups) = client();
    let url = format!("http://api.myapp.test:{port}/ping");

    http.set_host_aliases(aliases(&[("api.myapp.test", "127.0.0.1")]));
    http.send(&get(&url), &RequestSettings::default())
        .await
        .unwrap();
    assert_eq!(lookups.load(Ordering::SeqCst), 0);

    // Aliases off: a kept-alive connection from the first request must not be reused; the
    // name is resolved again, by the fallback resolver.
    http.set_host_aliases(HostAliases::default());
    http.send(&get(&url), &RequestSettings::default())
        .await
        .unwrap();
    assert_eq!(lookups.load(Ordering::SeqCst), 1, "resolved afresh");
}
