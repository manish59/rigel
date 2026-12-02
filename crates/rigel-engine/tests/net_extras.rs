//! Resolve-time address policy and PAC proxy files, against in-process servers.

use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rigel_engine::net::DenyPrivateAddresses;
use rigel_engine::{HttpClient, PreparedBody, PreparedRequest};
use rigel_model::{NetworkSettings, ProxyMode, ProxySettings, RequestSettings};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Answers every request (also absolute-URI proxy requests) with `ok:<host>`.
async fn plain_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let mut head = Vec::new();
                loop {
                    let Ok(n) = s.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    head.extend_from_slice(&buf[..n]);
                    if head.windows(4).any(|w| w == b"\r\n\r\n") {
                        let body = "ok";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        );
                        if s.write_all(resp.as_bytes()).await.is_err() {
                            return;
                        }
                        head.clear();
                    }
                }
            });
        }
    });
    port
}

fn get(url: &str) -> PreparedRequest {
    PreparedRequest {
        method: "GET".into(),
        url: url.into(),
        headers: vec![],
        body: PreparedBody::None,
    }
}

fn settings(net: Option<NetworkSettings>) -> RequestSettings {
    RequestSettings {
        timeout_ms: Some(10_000),
        network: net,
        ..RequestSettings::default()
    }
}

fn pac_net(url: &str) -> NetworkSettings {
    NetworkSettings {
        proxy: ProxySettings {
            mode: ProxyMode::Custom,
            url: url.into(),
            ..ProxySettings::default()
        },
        ..NetworkSettings::default()
    }
}

/// A client that resolves `public.example.test` to `ip`, counting lookups.
fn client_resolving(ip: &'static str) -> (HttpClient, Arc<AtomicUsize>) {
    let lookups = Arc::new(AtomicUsize::new(0));
    let l = lookups.clone();
    let http = HttpClient::default().with_host_override(Arc::new(move |host| {
        (host == "public.example.test").then(|| {
            l.fetch_add(1, Ordering::SeqCst);
            vec![ip.parse::<IpAddr>().unwrap()]
        })
    }));
    (http, lookups)
}

// ---------------------------------------------------------------------------
// Address filter
// ---------------------------------------------------------------------------

#[tokio::test]
async fn public_name_resolving_to_loopback_is_refused() {
    let port = plain_server().await;
    let url = format!("http://public.example.test:{port}/");

    // Without a filter the override works and the request goes through.
    let (open, _) = client_resolving("127.0.0.1");
    assert_eq!(
        open.send(&get(&url), &settings(None)).await.unwrap().status,
        200
    );

    let (http, _) = client_resolving("127.0.0.1");
    let http = http.with_address_filter(Arc::new(DenyPrivateAddresses));
    let err = http.send(&get(&url), &settings(None)).await.unwrap_err();
    assert!(
        err.to_string().contains("address policy") && err.to_string().contains("127.0.0.1"),
        "{err}"
    );
}

#[tokio::test]
async fn per_request_filter_does_not_share_connections_with_unfiltered_sends() {
    let port = plain_server().await;
    let url = format!("http://public.example.test:{port}/");
    let (http, _) = client_resolving("127.0.0.1");
    // An unfiltered request first leaves a pooled connection to 127.0.0.1.
    http.send(&get(&url), &settings(None)).await.unwrap();
    let err = http
        .send_filtered(
            &get(&url),
            &settings(None),
            &|_, _, _| Ok(()),
            Some(Arc::new(DenyPrivateAddresses)),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("address policy"), "{err}");
}

#[tokio::test]
async fn ip_literals_are_checked_too() {
    let port = plain_server().await;
    let http = HttpClient::default().with_address_filter(Arc::new(DenyPrivateAddresses));
    for url in [
        format!("http://127.0.0.1:{port}/"),
        format!("http://[::1]:{port}/"),
        "http://169.254.169.254/latest/meta-data".to_owned(),
    ] {
        let err = http.send(&get(&url), &settings(None)).await.unwrap_err();
        assert!(err.to_string().contains("address policy"), "{url}: {err}");
    }
}

#[tokio::test]
async fn allowed_addresses_pass_and_the_checked_address_is_the_one_used() {
    // A filter that only allows loopback: the name resolves exactly once per
    // connection and the connection goes to that address.
    #[derive(Debug)]
    struct OnlyLoopback;
    impl rigel_engine::net::AddressFilter for OnlyLoopback {
        fn check(&self, host: &str, ip: IpAddr) -> Result<(), String> {
            ip.is_loopback()
                .then_some(())
                .ok_or_else(|| format!("{host} -> {ip}"))
        }
    }
    let port = plain_server().await;
    let (http, lookups) = client_resolving("127.0.0.1");
    let http = http.with_address_filter(Arc::new(OnlyLoopback));
    let r = http
        .send(
            &get(&format!("http://public.example.test:{port}/")),
            &settings(None),
        )
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(lookups.load(Ordering::SeqCst), 1, "no second resolution");
}

// ---------------------------------------------------------------------------
// PAC
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pac_file_fails_over_to_the_next_proxy() {
    // First proxy refuses connections, the second answers.
    let dead = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    };
    let alive = plain_server().await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("proxy.pac"),
        format!(
            "function FindProxyForURL(url, host) {{\n\
             if (shExpMatch(host, \"*.corp.test\")) return \"DIRECT\";\n\
             return \"PROXY 127.0.0.1:{dead}; PROXY 127.0.0.1:{alive}\"; }}"
        ),
    )
    .unwrap();
    let http = HttpClient::default();
    http.set_base_dir(dir.path().to_owned());
    let net = pac_net("pac:proxy.pac");

    // `target.invalid` cannot resolve: success proves the proxy carried it.
    let r = http
        .send(
            &get("http://target.invalid/x"),
            &settings(Some(net.clone())),
        )
        .await
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&r.body), "ok");
    // The dead proxy is remembered: a second request still works.
    let r = http
        .send(
            &get("http://target.invalid/y"),
            &settings(Some(net.clone())),
        )
        .await
        .unwrap();
    assert_eq!(r.status, 200);

    // A DIRECT answer bypasses the proxies (and so fails to resolve).
    let err = http
        .send(&get("http://app.corp.test/"), &settings(Some(net)))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("failed to connect"), "{err}");
}

#[tokio::test]
async fn pac_downloaded_over_http() {
    let alive = plain_server().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/proxy.pac"))
        .respond_with(ResponseTemplate::new(200).set_body_string(format!(
            "function FindProxyForURL(u, h) {{ return 'PROXY 127.0.0.1:{alive}'; }}"
        )))
        .expect(1)
        .mount(&server)
        .await;
    let http = HttpClient::default();
    let net = pac_net(&format!("pac+{}/proxy.pac", server.uri()));
    for p in ["a", "b"] {
        let r = http
            .send(
                &get(&format!("http://target.invalid/{p}")),
                &settings(Some(net.clone())),
            )
            .await
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&r.body), "ok");
    }
}

#[tokio::test]
async fn broken_pac_is_an_error_not_a_silent_direct() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("bad.pac"),
        "function FindProxyForURL() { oops(); }",
    )
    .unwrap();
    let http = HttpClient::default();
    http.set_base_dir(dir.path().to_owned());
    let err = http
        .send(
            &get("http://127.0.0.1:1/"),
            &settings(Some(pac_net("pac:bad.pac"))),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("proxy auto-config"), "{err}");

    let err = http
        .send(
            &get("http://127.0.0.1:1/"),
            &settings(Some(pac_net("pac:missing.pac"))),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("cannot read"), "{err}");
}
