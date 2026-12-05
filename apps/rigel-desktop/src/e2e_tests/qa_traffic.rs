//! QA suites L2–L4 (docs/qa/cases/L.md): Mock servers, Proxy and Network checks driven by
//! clicks. Loopback only: the app under test is `rigel_testkit::fixture::Fixture`.

use std::io::{Read, Write};
use std::time::Duration;

use gpui::TestAppContext;
use rigel_testkit::fixture::Fixture;

use super::qa_ui::{click, closed_port, palette, type_into};
use super::{Collection, open_app, open_view, wait_until};
use crate::panels::traffic::netcheck::{Check, NetCheckView};
use crate::panels::traffic::proxy::ProxyView;

fn get(addr: &str, target: &str, host: &str) -> (u16, String) {
    let mut s = std::net::TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    write!(
        s,
        "GET {target} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    let status = out
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let body = out
        .split_once("\r\n\r\n")
        .map(|x| x.1.to_owned())
        .unwrap_or_default();
    (status, body)
}

/// L2.1 Mock from the collection's examples: Start, a call is served and logged;
/// L2.2 a "Status" fault on the path answers 503; L2.3 Stop closes the port.
#[gpui::test]
async fn qa_l2_mock_serve_fault_stop(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    c.request(
        "List orders",
        "GET",
        "/orders",
        "[[examples]]\nname = \"ok\"\nstatus = 200\nbody = '[1,2]'\ncontent_type = \"application/json\"\n",
        "",
    );
    let (app, vcx) = open_app(cx, &c.dir);
    palette(&app, vcx, "Mock: open servers");
    let m = app.read_with(vcx, |v, _| v.tools.mock.clone());
    wait_until(vcx, "the routes", |c| {
        m.read_with(c, |m, _| !m.routes().is_empty())
    });
    let port = closed_port();
    type_into(vcx, "mock-port", &port.to_string());
    click(vcx, "mock-start");
    wait_until(vcx, "the mock server", |c| {
        m.read_with(c, |m, _| m.running())
    });
    let addr = format!("127.0.0.1:{port}");
    assert_eq!(
        get(&addr, "/orders", "localhost"),
        (200, "[1,2]".to_owned())
    );
    wait_until(vcx, "the call in the log", |c| {
        m.read_with(c, |m, _| m.calls().iter().any(|c| c.path == "/orders"))
    });

    // Tabs: Calls, Routes, Faults. Fault kinds: Latency, Status, Dropped connection,
    // Slow body, Garbage body.
    click(vcx, "mock-tab-2");
    click(vcx, "mock-fault-kind-1");
    type_into(vcx, "mock-fault-path", "/orders");
    type_into(vcx, "mock-fault-arg", "503");
    click(vcx, "mock-fault-add");
    assert_eq!(m.read_with(vcx, |m, _| m.faults().len()), 1);
    assert_eq!(get(&addr, "/orders", "localhost").0, 503);

    click(vcx, "mock-stop");
    wait_until(vcx, "stopped", |c| m.read_with(c, |m, _| !m.running()));
    assert!(std::net::TcpStream::connect(&addr).is_err());
}

/// L2.4 A Status fault with a code out of range is refused with a message.
#[gpui::test]
async fn qa_l2_mock_bad_fault_fails_correctly(cx: &mut TestAppContext) {
    let c = Collection::new();
    let (app, vcx) = open_app(cx, &c.dir);
    palette(&app, vcx, "Mock: open servers");
    let m = app.read_with(vcx, |v, _| v.tools.mock.clone());
    click(vcx, "mock-tab-2");
    click(vcx, "mock-fault-kind-1");
    type_into(vcx, "mock-fault-arg", "999");
    click(vcx, "mock-fault-add");
    assert!(m.read_with(vcx, |m, _| m.faults().is_empty()));
}

/// L3.1 Proxy: Start on a port, a request through it is listed; L3.2 a Block rule
/// refuses the host.
#[gpui::test]
async fn qa_l3_proxy_records_and_blocks(cx: &mut TestAppContext) {
    let app_under_test = Fixture::start();
    let (view, vcx) = open_view(cx, |w, cx| ProxyView::new(0, w, cx));
    let port = closed_port();
    type_into(vcx, "proxy-port", &port.to_string());
    click(vcx, "proxy-start");
    wait_until(vcx, "the proxy", |c| view.read_with(c, |v, _| v.running()));
    let url = format!("{}/status/200", app_under_test.url());
    let host = url
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap()
        .to_owned();
    let proxy = format!("127.0.0.1:{port}");
    assert_eq!(get(&proxy, &url, &host).0, 200);
    wait_until(vcx, "the row", |c| {
        view.read_with(c, |v, _| v.entries().iter().any(|e| e.status == 200))
    });
    let id = view.read_with(vcx, |v, _| v.entries()[0].id);
    click(vcx, &format!("proxy-row-{id}"));

    // Rules tab; Block rule (kind 1) on the app's host.
    click(vcx, "proxy-tab-1");
    click(vcx, "proxy-rule-kind-1");
    let h = host.split(':').next().unwrap().to_owned();
    type_into(vcx, "proxy-rule-host", &h);
    click(vcx, "proxy-rule-add");
    let (status, _) = get(&proxy, &url, &host);
    assert_ne!(status, 200, "a blocked host is not reached");
}

fn netcheck<'a>(
    cx: &'a mut TestAppContext,
    target: &str,
) -> (gpui::Entity<NetCheckView>, &'a mut gpui::VisualTestContext) {
    let (view, vcx) = open_view(cx, NetCheckView::new);
    type_into(vcx, "net-target", target);
    click(vcx, "net-run");
    wait_until(vcx, "the checks", |c| view.read_with(c, |v, _| !v.busy()));
    (view, vcx)
}

/// L4.1 A healthy HTTP target: TCP open, HTTP healthy.
#[gpui::test]
async fn qa_l4_netcheck_healthy(cx: &mut TestAppContext) {
    let f = Fixture::start();
    let (view, vcx) = netcheck(cx, &format!("{}/status/200", f.url()));
    view.read_with(vcx, |v, _| {
        assert!(matches!(v.tcp(), Check::Done(t) if t.open));
        assert!(matches!(v.http(), Check::Done(h) if h.ok));
    });
}

/// L4.2 TLS: a self-signed certificate is read and reported as not trusted.
#[gpui::test]
async fn qa_l4_netcheck_tls_self_signed(cx: &mut TestAppContext) {
    let pki = rigel_testkit::tls::Pki::new();
    let f = Fixture::start_tls(pki.acceptor_self_signed());
    let (view, vcx) = netcheck(cx, &format!("https://{}/status/200", f.http.hostport()));
    view.read_with(vcx, |v, _| match v.tls() {
        Check::Done(t) => assert!(!t.trusted, "a self-signed chain is not trusted"),
        other => panic!("TLS check: {}", matches!(other, Check::Failed(_))),
    });
}

/// L4.3 A closed port: TCP closed, HTTP unhealthy.
#[gpui::test]
async fn qa_l4_netcheck_closed_port_fails_correctly(cx: &mut TestAppContext) {
    let (view, vcx) = netcheck(cx, &format!("127.0.0.1:{}", closed_port()));
    view.read_with(vcx, |v, _| {
        assert!(matches!(v.tcp(), Check::Done(t) if !t.open));
        assert!(matches!(v.http(), Check::Done(h) if !h.ok));
    });
}
