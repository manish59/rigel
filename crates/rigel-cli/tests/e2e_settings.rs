//! Request and collection settings end to end: timeouts, redirects, TLS
//! verification, custom CAs, TLS version floor, client certificates, proxies,
//! HTTP version. TLS and proxies are local (generated certs, in-process proxy).

mod common;

use common::{Coll, request};
use rigel_testkit::fixture::Fixture;
use rigel_testkit::proxy::Proxy;
use rigel_testkit::tls::Pki;

const TLS_OK: &str = "pm.test('served over TLS', () => { pm.response.to.have.status(200); pm.expect(pm.response.json().tls).to.equal(true); });";

fn path_str(p: &std::path::Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

#[test]
fn request_timeout_fails_a_slow_response_and_allows_a_fast_one() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "fast enough",
        &request(
            "GET",
            "/delay/50",
            "[settings]\ntimeout_ms = 5000\n",
            "pm.test('ok', () => pm.response.to.have.status(200));",
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();

    let c = Coll::new();
    c.req(
        "too slow",
        &request(
            "GET",
            "/delay/3000",
            "[settings]\ntimeout_ms = 300\n",
            "pm.test('should never run', () => pm.response.to.have.status(200));",
        ),
    );
    let run = c.run_at(&app.url(), &[]);
    assert_eq!(run.code(), 1, "{}", run.text());
    let r = run.result("too slow");
    let err = r["error"].as_str().unwrap_or_default().to_lowercase();
    assert!(
        err.contains("time"),
        "the report must say the request timed out: {r}"
    );
}

#[test]
fn cli_default_timeout_applies_when_the_request_has_none() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "slow",
        &request(
            "GET",
            "/delay/3000",
            "",
            "pm.test('x', () => pm.response.to.have.status(200));",
        ),
    );
    let run = c.run_at(&app.url(), &["--timeout-request", "300"]);
    assert_eq!(run.code(), 1, "{}", run.text());
    assert!(
        run.result("slow")["error"]
            .as_str()
            .unwrap_or_default()
            .to_lowercase()
            .contains("time")
    );
}

#[test]
fn tls_verification_rejects_untrusted_certificates_unless_disabled() {
    let pki = Pki::new();
    let app = Fixture::start_tls(pki.acceptor_self_signed());

    let c = Coll::new();
    c.req(
        "verify on",
        &request(
            "GET",
            "/tls-info",
            "",
            "pm.test('x', () => pm.response.to.have.status(200));",
        ),
    );
    let run = c.run_at(&app.url(), &[]);
    assert_eq!(
        run.code(),
        1,
        "an untrusted certificate must fail the request: {}",
        run.text()
    );
    assert!(
        app.requests().is_empty(),
        "no HTTP request may be sent over a failed handshake"
    );

    let c = Coll::new();
    c.req(
        "verify off",
        &request(
            "GET",
            "/tls-info",
            "[settings]\nverify_tls = false\n",
            TLS_OK,
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();
}

#[test]
fn a_custom_ca_bundle_makes_a_private_ca_trusted() {
    let pki = Pki::new();
    let app = Fixture::start_tls(pki.acceptor());
    let ca = path_str(&pki.file("ca.pem"));
    let c = Coll::new();
    c.req(
        "with ca",
        &request(
            "GET",
            "/tls-info",
            &format!("[settings.network.tls]\nca_bundles = [\"{ca}\"]\n"),
            TLS_OK,
        ),
    );
    c.req(
        "only our ca",
        &request(
            "GET",
            "/tls-info",
            &format!(
                "[settings.network.tls]\nca_bundles = [\"{ca}\"]\nreplace_system_roots = true\n"
            ),
            TLS_OK,
        ),
    );
    c.run_at(&app.url(), &["--allow-files-outside-collection"])
        .assert_green();

    // The wrong CA does not help.
    let c = Coll::new();
    let other = path_str(&pki.file("other-ca.pem"));
    c.req(
        "wrong ca",
        &request(
            "GET",
            "/tls-info",
            &format!("[settings.network.tls]\nca_bundles = [\"{other}\"]\n"),
            "pm.test('x', () => pm.response.to.have.status(200));",
        ),
    );
    assert_eq!(
        c.run_at(&app.url(), &["--allow-files-outside-collection"])
            .code(),
        1
    );
}

#[test]
#[ignore = "BUG: CollectionMeta.network ([network] in rigel.toml) is never applied by `rigel run`: RunOptions.network stays None (crates/rigel-cli/src/main.rs:624)"]
fn collection_level_network_settings_apply_to_every_request() {
    let pki = Pki::new();
    let app = Fixture::start_tls(pki.acceptor());
    let ca = path_str(&pki.file("ca.pem"));
    let c = Coll::with_meta(&format!("\n[network.tls]\nca_bundles = [\"{ca}\"]\n"));
    c.req("one", &request("GET", "/tls-info", "", TLS_OK));
    c.req("two", &request("GET", "/tls-info", "", TLS_OK));
    c.run_at(&app.url(), &["--allow-files-outside-collection"])
        .assert_green();
}

#[test]
fn minimum_tls_version_is_enforced() {
    let pki = Pki::new();
    let old = Fixture::start_tls(pki.acceptor_tls12_only());
    let c = Coll::new();
    let net = String::from(
        "[settings]\nverify_tls = false\n[settings.network.tls]\nmin_version = \"1.3\"\n",
    );
    c.req(
        "require 1.3",
        &request(
            "GET",
            "/tls-info",
            &net,
            "pm.test('x', () => pm.response.to.have.status(200));",
        ),
    );
    assert_eq!(
        c.run_at(&old.url(), &[]).code(),
        1,
        "a TLS 1.2-only server must be refused when 1.3 is required"
    );

    let c = Coll::new();
    c.req(
        "allow 1.2",
        &request(
            "GET",
            "/tls-info",
            "[settings]\nverify_tls = false\n[settings.network.tls]\nmin_version = \"1.2\"\n",
            TLS_OK,
        ),
    );
    c.run_at(&old.url(), &[]).assert_green();

    let modern = Fixture::start_tls(pki.acceptor());
    let c = Coll::new();
    c.req("1.3 ok", &request("GET", "/tls-info", &net, TLS_OK));
    c.run_at(&modern.url(), &[]).assert_green();
}

#[test]
fn client_certificates_authenticate_to_an_mtls_endpoint() {
    let pki = Pki::new();
    let app = Fixture::start_tls(pki.acceptor_mtls());
    let ca = path_str(&pki.file("ca.pem"));
    let tls = |cert: &str, key: &str| {
        format!(
            "[settings.network.tls]\nca_bundles = [\"{ca}\"]\n[[settings.network.tls.client_certs]]\nhost = \"127.0.0.1\"\ncert_path = \"{}\"\nkey_path = \"{}\"\n",
            path_str(&pki.file(cert)),
            path_str(&pki.file(key))
        )
    };
    let c = Coll::new();
    c.req("with client cert", &request("GET", "/tls-info", &tls("client.pem", "client.key"), "pm.test('server saw the client certificate', () => { pm.response.to.have.status(200); pm.expect(pm.response.json().client_cert).to.equal(true); });"));
    c.run_at(&app.url(), &["--allow-files-outside-collection"])
        .assert_green();

    // No certificate: the handshake is refused.
    let c = Coll::new();
    c.req(
        "no client cert",
        &request(
            "GET",
            "/tls-info",
            &format!("[settings.network.tls]\nca_bundles = [\"{ca}\"]\n"),
            "pm.test('x', () => pm.response.to.have.status(200));",
        ),
    );
    assert_eq!(
        c.run_at(&app.url(), &["--allow-files-outside-collection"])
            .code(),
        1
    );

    // A certificate from an unrelated CA: refused.
    let c = Coll::new();
    c.req(
        "stranger cert",
        &request(
            "GET",
            "/tls-info",
            &tls("stranger.pem", "stranger.key"),
            "pm.test('x', () => pm.response.to.have.status(200));",
        ),
    );
    assert_eq!(
        c.run_at(&app.url(), &["--allow-files-outside-collection"])
            .code(),
        1
    );

    // A host pattern that does not match leaves the certificate unsent.
    let c = Coll::new();
    let nomatch =
        tls("client.pem", "client.key").replace("host = \"127.0.0.1\"", "host = \"other.example\"");
    c.req(
        "host mismatch",
        &request(
            "GET",
            "/tls-info",
            &nomatch,
            "pm.test('x', () => pm.response.to.have.status(200));",
        ),
    );
    assert_eq!(
        c.run_at(&app.url(), &["--allow-files-outside-collection"])
            .code(),
        1
    );
}

#[test]
fn custom_proxy_carries_http_requests_and_no_proxy_bypasses_it() {
    let app = Fixture::start();
    let proxy = Proxy::start(None);
    let c = Coll::new();
    c.req(
        "through proxy",
        &request("GET", "/echo?via=proxy", &format!("[settings.network.proxy]\nmode = \"custom\"\nurl = \"{}\"\n", proxy.url()), "pm.test('proxy forwarded it', () => pm.expect(pm.response.json().headers['x-forwarded-by']).to.equal('rigel-testkit-proxy'));"),
    );
    c.req(
        "bypass",
        &request("GET", "/echo?via=direct", &format!("[settings.network.proxy]\nmode = \"custom\"\nurl = \"{}\"\nno_proxy = \"127.0.0.1\"\n", proxy.url()), "pm.test('not proxied', () => pm.expect(pm.response.json().headers['x-forwarded-by']).to.equal(undefined));"),
    );
    c.run_at(&app.url(), &[]).assert_green();
    let seen = proxy.requests();
    assert_eq!(
        seen.len(),
        1,
        "only the first request goes through the proxy: {seen:?}"
    );
    assert!(
        seen[0].target.starts_with("http://127.0.0.1:")
            && seen[0].target.ends_with("/echo?via=proxy"),
        "absolute-form target: {}",
        seen[0].target
    );
}

#[test]
fn proxy_credentials_are_sent_and_wrong_ones_get_407() {
    let app = Fixture::start();
    let proxy = Proxy::start(Some("pu:pp"));
    let c = Coll::new();
    c.req("good creds", &request("GET", "/echo", &format!("[settings.network.proxy]\nmode = \"custom\"\nurl = \"{}\"\nusername = \"pu\"\npassword = \"pp\"\n", proxy.url()), "pm.test('ok', () => pm.response.to.have.status(200));"));
    c.run_at(&app.url(), &[]).assert_green();
    assert!(
        proxy.requests()[0]
            .header("proxy-authorization")
            .unwrap()
            .starts_with("Basic ")
    );

    let c = Coll::new();
    c.req(
        "no creds",
        &request(
            "GET",
            "/echo",
            &format!(
                "[settings.network.proxy]\nmode = \"custom\"\nurl = \"{}\"\n",
                proxy.url()
            ),
            "pm.test('proxy auth required', () => pm.response.to.have.status(407));",
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();
}

#[test]
fn https_requests_tunnel_through_a_proxy_with_connect() {
    let pki = Pki::new();
    let app = Fixture::start_tls(pki.acceptor());
    let proxy = Proxy::start(None);
    let ca = path_str(&pki.file("ca.pem"));
    let c = Coll::new();
    c.req("https via proxy", &request("GET", "/tls-info", &format!("[settings.network.proxy]\nmode = \"custom\"\nurl = \"{}\"\n[settings.network.tls]\nca_bundles = [\"{ca}\"]\n", proxy.url()), TLS_OK));
    c.run_at(&app.url(), &["--allow-files-outside-collection"])
        .assert_green();
    let seen = proxy.requests();
    assert_eq!(seen[0].method, "CONNECT", "{seen:?}");
}

#[test]
fn system_proxy_mode_reads_the_environment_and_none_ignores_it() {
    let app = Fixture::start();
    let proxy = Proxy::start(None);
    let envs = [("HTTP_PROXY", proxy.url()), ("NO_PROXY", String::new())];
    let envs: Vec<(&str, &str)> = envs.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let kv = format!("base={}", app.url());

    let c = Coll::new();
    c.req(
        "system",
        &request(
            "GET",
            "/echo",
            "",
            "pm.test('ok', () => pm.response.to.have.status(200));",
        ),
    );
    c.run_with(&["--env-var", &kv], &envs).assert_green();
    assert_eq!(
        proxy.requests().len(),
        1,
        "HTTP_PROXY is honoured by default"
    );

    let c = Coll::new();
    c.req(
        "none",
        &request(
            "GET",
            "/echo",
            "[settings.network.proxy]\nmode = \"none\"\n",
            "pm.test('ok', () => pm.response.to.have.status(200));",
        ),
    );
    c.run_with(&["--env-var", &kv], &envs).assert_green();
    assert_eq!(
        proxy.requests().len(),
        1,
        "mode = none must bypass HTTP_PROXY"
    );
}

#[test]
fn http_version_policy_http1_works_and_prior_knowledge_h2_fails_against_an_http1_server() {
    let app = Fixture::start();
    let c = Coll::new();
    c.req(
        "http1",
        &request(
            "GET",
            "/echo",
            "[settings.network]\nhttp_version = \"http1\"\n",
            "pm.test('ok', () => pm.response.to.have.status(200));",
        ),
    );
    c.run_at(&app.url(), &[]).assert_green();
    let c = Coll::new();
    c.req(
        "h2 prior knowledge",
        &request(
            "GET",
            "/echo",
            "[settings.network]\nhttp_version = \"http2_prior_knowledge\"\n",
            "pm.test('x', () => pm.response.to.have.status(200));",
        ),
    );
    assert_eq!(
        c.run_at(&app.url(), &[]).code(),
        1,
        "an HTTP/1.1-only server cannot speak h2 prior knowledge"
    );
}
