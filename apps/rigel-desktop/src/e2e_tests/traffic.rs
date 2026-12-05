//! Mock servers, proxy / interceptor, network checks and capture settings: each
//! window opens and does its main action against local servers. Pairs of
//! `_passes` / `_fails_correctly`.

use std::time::Duration;

use gpui::{Entity, TestAppContext, VisualTestContext};
use rigel_testkit::fixture::Fixture;

use super::{Collection, open_app, open_view, wait_until};
use crate::panels::host::Tool;
use crate::panels::inbox::InboxView;
use crate::panels::inbox::settings::CaptureSettings;
use crate::panels::traffic::mock::MockView;
use crate::panels::traffic::netcheck::{Check, NetCheckView};
use crate::panels::traffic::proxy::ProxyView;

const EXAMPLE: &str = "[[examples]]\nname = \"ok\"\nstatus = 200\nbody = '[1,2]'\ncontent_type = \"application/json\"\n";

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A finished raw HTTP exchange.
struct Reply {
    status: u16,
    body: String,
}

/// Send `GET target` to `via` over a plain socket (`target` is a path, or an absolute URL
/// when `via` is a proxy) and read the whole reply.
fn raw_get(via: &str, target: &str, host: &str) -> std::io::Result<Reply> {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(via)?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    write!(
        s,
        "GET {target} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )?;
    let mut buf = Vec::new();
    s.read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let body = text
        .split_once("\r\n\r\n")
        .map(|x| x.1.to_owned())
        .unwrap_or_default();
    Ok(Reply { status, body })
}

fn http_get(url: &str) -> std::io::Result<Reply> {
    let rest = url.trim_start_matches("http://");
    let (host, path) = rest
        .split_once('/')
        .map_or((rest, "/".to_owned()), |(h, p)| (h, format!("/{p}")));
    raw_get(host, &path, host)
}

// ------------------------------------------------------------------ mock servers

fn mock_collection(with_examples: bool) -> Collection {
    let mut c = Collection::new();
    c.request(
        "List orders",
        "GET",
        "/orders",
        if with_examples { EXAMPLE } else { "" },
        "",
    );
    c
}

fn open_mock<'a>(
    cx: &'a mut TestAppContext,
    dir: &std::path::Path,
) -> (Entity<crate::app::AppView>, &'a mut VisualTestContext) {
    let (app, vcx) = open_app(cx, dir);
    vcx.update(|window, a| app.update(a, |v, cx| v.toggle_tool(Tool::Mock, window, cx)));
    (app, vcx)
}

fn mock_of(c: &mut VisualTestContext, app: &Entity<crate::app::AppView>) -> Entity<MockView> {
    app.read_with(c, |v, _| v.tools.mock.clone())
}

fn start_mock(c: &mut VisualTestContext, m: &Entity<MockView>, port: u16) {
    wait_until(c, "the routes to load", |c| {
        m.read_with(c, |m, _| !m.routes().is_empty())
    });
    c.update(|window, a| {
        m.update(a, |m, cx| {
            m.set_port(port, window, cx);
            m.start(cx);
        })
    });
    wait_until(c, "the server to start", |c| {
        m.read_with(c, |m, _| m.running())
    });
}

#[gpui::test]
async fn mock_window_serves_and_logs_passes(cx: &mut TestAppContext) {
    let col = mock_collection(true);
    let (app, vcx) = open_mock(cx, &col.dir);
    assert_eq!(app.read_with(vcx, |v, _| v.tools.open), Some(Tool::Mock));
    let m = mock_of(vcx, &app);
    start_mock(vcx, &m, free_port());
    let base = m.read_with(vcx, |m, _| m.base_url().unwrap());
    let body = http_get(&format!("{base}/orders")).unwrap().body;
    assert_eq!(body, "[1,2]");
    wait_until(vcx, "the call in the log", |c| {
        m.read_with(c, |m, _| {
            m.calls()
                .iter()
                .any(|c| c.path == "/orders" && c.status == 200)
        })
    });
    // The route table lists the example.
    assert_eq!(
        m.read_with(vcx, |m, _| m.routes()[0].path.clone()),
        "/orders"
    );
}

#[gpui::test]
async fn mock_window_without_examples_fails_correctly(cx: &mut TestAppContext) {
    let col = mock_collection(false);
    let (app, vcx) = open_mock(cx, &col.dir);
    let m = mock_of(vcx, &app);
    wait_until(vcx, "the collection to load", |c| {
        m.read_with(c, |m, _| m.loaded())
    });
    vcx.update(|_, a| m.update(a, |m, cx| m.start(cx)));
    vcx.run_until_parked();
    let (running, status) = m.read_with(vcx, |m, _| (m.running(), m.status().map(str::to_owned)));
    assert!(!running, "a collection without examples must not start");
    assert!(status.unwrap().contains("no saved examples"));
}

#[gpui::test]
async fn mock_fault_injection_passes(cx: &mut TestAppContext) {
    let col = mock_collection(true);
    let (app, vcx) = open_mock(cx, &col.dir);
    let m = mock_of(vcx, &app);
    start_mock(vcx, &m, free_port());
    let base = m.read_with(vcx, |m, _| m.base_url().unwrap());
    vcx.update(|window, a| {
        m.update(a, |m, cx| {
            m.set_fault_form(1, "/orders", "503", window, cx);
            m.add_fault(cx);
        })
    });
    assert_eq!(m.read_with(vcx, |m, _| m.faults().len()), 1);
    assert_eq!(http_get(&format!("{base}/orders")).unwrap().status, 503);
    wait_until(vcx, "the faulted call", |c| {
        m.read_with(c, |m, _| {
            m.calls()
                .iter()
                .any(|c| c.status == 503 && c.fault.is_some())
        })
    });
}

#[gpui::test]
async fn mock_fault_with_a_bad_number_fails_correctly(cx: &mut TestAppContext) {
    let col = mock_collection(true);
    let (app, vcx) = open_mock(cx, &col.dir);
    let m = mock_of(vcx, &app);
    vcx.update(|window, a| {
        m.update(a, |m, cx| {
            m.set_fault_form(1, "/orders", "abc", window, cx);
            m.add_fault(cx);
        })
    });
    assert_eq!(m.read_with(vcx, |m, _| m.faults().len()), 0);
    let status = m.read_with(vcx, |m, _| m.status().unwrap().to_owned());
    assert!(status.contains("enter a number"), "{status}");
}

const SPEC: &str = r##"openapi: 3.0.3
info: {title: Orders, version: "1"}
paths:
  /orders:
    get:
      parameters:
        - {name: page, in: query, required: true, schema: {type: integer}}
      responses:
        "200":
          description: ok
          content:
            application/json:
              example: [{id: 1}]
"##;

#[gpui::test]
async fn mock_window_spec_validation_passes(cx: &mut TestAppContext) {
    let col = mock_collection(false);
    let spec = col.dir.join("openapi.yaml");
    std::fs::write(&spec, SPEC).unwrap();
    let (app, vcx) = open_mock(cx, &col.dir);
    let m = mock_of(vcx, &app);
    vcx.update(|_, a| m.update(a, |m, cx| m.open_file(spec, cx)));
    wait_until(vcx, "the spec to load", |c| {
        m.read_with(c, |m, _| m.can_validate() && !m.routes().is_empty())
    });
    vcx.update(|_, a| m.update(a, |m, cx| m.set_validate(true, cx)));
    assert!(m.read_with(vcx, |m, _| m.validating()));
    start_mock(vcx, &m, free_port());
    let base = m.read_with(vcx, |m, _| m.base_url().unwrap());
    let ok = http_get(&format!("{base}/orders?page=1")).unwrap();
    assert_eq!(ok.status, 200);
    assert!(ok.body.contains("\"id\": 1"), "{}", ok.body);
    let bad = http_get(&format!("{base}/orders")).unwrap();
    assert_eq!(bad.status, 400);
    assert!(bad.body.contains("\"page\""), "{}", bad.body);
}

#[gpui::test]
async fn mock_window_validate_without_spec_fails_correctly(cx: &mut TestAppContext) {
    let col = mock_collection(true);
    let (app, vcx) = open_mock(cx, &col.dir);
    let m = mock_of(vcx, &app);
    vcx.update(|_, a| m.update(a, |m, cx| m.set_validate(true, cx)));
    assert!(!m.read_with(vcx, |m, _| m.validating()));
    let status = m.read_with(vcx, |m, _| m.status().unwrap().to_owned());
    assert!(status.contains("Open a spec"), "{status}");
}

#[gpui::test]
async fn mock_window_record_passes(cx: &mut TestAppContext) {
    // The "real API": a mock of another collection on a free port.
    let upstream = mock_collection(true);
    let up = rigel_model::fs::load_collection(&upstream.dir).unwrap();
    // Start it and wait until it answers: a released free port can be taken by a parallel
    // test, and recording before the server listens records nothing.
    let port = (0..20)
        .find_map(|_| {
            let port = free_port();
            let mock = rigel_mock::Mock::new(&up, &upstream.dir);
            crate::exec::runtime().spawn(async move {
                let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
                let _ = rigel_mock::serve(mock, addr, |_| {}).await;
            });
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                if http_get(&format!("http://127.0.0.1:{port}/orders"))
                    .is_ok_and(|r| r.status == 200 && r.body.contains("[1,2]"))
                {
                    return Some(port);
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            None
        })
        .expect("the upstream mock to start");
    let mut col = Collection::new();
    col.request("List orders", "GET", "/orders", "", "");
    col.env("local", &[("base", &format!("http://127.0.0.1:{port}"))]);
    let (app, vcx) = open_mock(cx, &col.dir);
    let m = mock_of(vcx, &app);
    wait_until(vcx, "the collection to load", |c| {
        m.read_with(c, |m, _| m.loaded())
    });
    assert!(m.read_with(vcx, |m, _| m.routes().is_empty()));
    vcx.update(|_, a| {
        m.update(a, |m, cx| {
            m.set_record_env(Some("local".into()), cx);
            m.record(cx);
        })
    });
    wait_until(vcx, "the recording", |c| {
        m.read_with(c, |m, _| !m.recording() && !m.routes().is_empty())
    });
    let status = m.read_with(vcx, |m, _| m.status().unwrap().to_owned());
    assert!(status.contains("Recorded 1 example(s)"), "{status}");
    let route = m.read_with(vcx, |m, _| m.routes()[0].clone());
    assert_eq!(route.example, "Recorded 200");
    // Saved to disk, so the next load serves it too.
    let saved = rigel_model::fs::load_collection(&col.dir).unwrap();
    let (_, item) = saved.flatten().into_iter().next().unwrap();
    assert_eq!(item.request.examples[0].body, "[1,2]");
}

const POSTMAN: &str = r#"{"info":{"name":"Pets","schema":"https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
"item":[{"name":"List","request":{"method":"GET","url":"{{baseUrl}}/pets"},
"response":[{"name":"ok","code":200,"header":[{"key":"Content-Type","value":"application/json"}],"body":"[1]"}]},
{"name":"Create","request":{"method":"POST","url":"{{baseUrl}}/pets"}}]}"#;

#[gpui::test]
async fn mock_window_from_postman_file_passes(cx: &mut TestAppContext) {
    let col = mock_collection(false);
    let file = col.file("pets.postman.json", POSTMAN);
    let (app, vcx) = open_mock(cx, &col.dir);
    let m = mock_of(vcx, &app);
    vcx.update(|window, a| {
        m.update(a, |m, cx| {
            m.set_port(free_port(), window, cx);
            m.mock_from_file(file, cx);
        })
    });
    wait_until(vcx, "the server to start", |c| {
        m.read_with(c, |m, _| m.running())
    });
    let routes = m.read_with(vcx, |m, _| m.routes().to_vec());
    assert_eq!(routes.len(), 2);
    assert!(routes.iter().any(|r| r.example == "Generated 200"));
    let base = m.read_with(vcx, |m, _| m.base_url().unwrap());
    let r = http_get(&format!("{base}/pets")).unwrap();
    assert_eq!((r.status, r.body.as_str()), (200, "[1]"));
}

#[gpui::test]
async fn mock_window_from_unknown_file_fails_correctly(cx: &mut TestAppContext) {
    let col = mock_collection(false);
    let file = col.file("notes.txt", "hello");
    let (app, vcx) = open_mock(cx, &col.dir);
    let m = mock_of(vcx, &app);
    vcx.update(|_, a| m.update(a, |m, cx| m.mock_from_file(file, cx)));
    wait_until(vcx, "the error", |c| {
        m.read_with(c, |m, _| {
            m.status()
                .is_some_and(|s| s.contains("Cannot open the file"))
        })
    });
    assert!(!m.read_with(vcx, |m, _| m.running()));
}

#[gpui::test]
async fn mock_window_record_while_running_fails_correctly(cx: &mut TestAppContext) {
    let col = mock_collection(true);
    let (app, vcx) = open_mock(cx, &col.dir);
    let m = mock_of(vcx, &app);
    start_mock(vcx, &m, free_port());
    vcx.update(|_, a| m.update(a, |m, cx| m.record(cx)));
    assert!(!m.read_with(vcx, |m, _| m.recording()));
    let status = m.read_with(vcx, |m, _| m.status().unwrap().to_owned());
    assert!(status.contains("stop it first"), "{status}");
}

// ------------------------------------------------------------------ proxy

fn started_proxy(cx: &mut TestAppContext) -> (Entity<ProxyView>, &mut VisualTestContext) {
    let (view, vcx) = open_view(cx, |w, cx| ProxyView::new(0, w, cx));
    let port = free_port();
    view.update_in(vcx, |v, w, cx| {
        v.set_port(port, w, cx);
        v.start(cx);
    });
    wait_until(vcx, "the proxy to start", |c| {
        view.read_with(c, |v, _| v.running())
    });
    (view, vcx)
}

fn via_proxy(addr: std::net::SocketAddr, url: &str) -> std::io::Result<Reply> {
    let host = url
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or("")
        .to_owned();
    raw_get(&addr.to_string(), url, &host)
}

#[gpui::test]
async fn proxy_records_and_saves_a_request_passes(cx: &mut TestAppContext) {
    let app_under_test = Fixture::start();
    let (view, vcx) = started_proxy(cx);
    let addr = view.read_with(vcx, |v, _| v.addr().unwrap());
    let url = format!("{}/status/200?x=1", app_under_test.url());
    assert_eq!(via_proxy(addr, &url).unwrap().status, 200);
    wait_until(vcx, "the exchange in the table", |c| {
        view.read_with(c, |v, _| {
            v.entries()
                .iter()
                .any(|e| e.url.contains("/status/200") && e.status == 200)
        })
    });
    let id = view.read_with(vcx, |v, _| v.entries()[0].id);
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let s2 = seen.clone();
    let _sub = vcx.update(|_, a| {
        a.subscribe(
            &view,
            move |_, ev: &crate::panels::traffic::proxy::ProxyEvent, _| {
                let crate::panels::traffic::proxy::ProxyEvent::SaveRequest(r) = ev;
                s2.borrow_mut().push(r.clone());
            },
        )
    });
    view.update(vcx, |v, cx| {
        v.select(id, cx);
        v.save_selected(cx);
    });
    vcx.run_until_parked();
    let saved = seen.borrow();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].method, "GET");
    assert!(saved[0].url.ends_with("/status/200"), "{}", saved[0].url);
    assert_eq!(saved[0].params[0].key, "x");
}

#[gpui::test]
async fn proxy_auto_port_shows_the_bound_port_passes(cx: &mut TestAppContext) {
    let (view, vcx) = open_view(cx, |w, cx| ProxyView::new(0, w, cx));
    view.update_in(vcx, |v, w, cx| {
        v.set_port(0, w, cx);
        v.start(cx);
    });
    wait_until(vcx, "the proxy to start", |c| {
        view.read_with(c, |v, _| v.running())
    });
    let bound = view.read_with(vcx, |v, _| v.addr().unwrap().port());
    assert_ne!(bound, 0);
    wait_until(vcx, "the PORT field to show the bound port", |c| {
        view.read_with(c, |v, cx| v.port_text(cx) == bound.to_string())
    });
}

#[gpui::test]
async fn proxy_block_rule_fails_correctly(cx: &mut TestAppContext) {
    let app_under_test = Fixture::start();
    let (view, vcx) = started_proxy(cx);
    view.update_in(vcx, |v, w, cx| {
        v.set_rule_form(1, "127.0.0.1", "451", w, cx);
        v.add_rule(cx);
    });
    assert_eq!(view.read_with(vcx, |v, _| v.rules().len()), 1);
    let addr = view.read_with(vcx, |v, _| v.addr().unwrap());
    let r = via_proxy(addr, &format!("{}/status/200", app_under_test.url())).unwrap();
    assert_eq!(r.status, 451, "the rule must answer instead of the app");
    wait_until(vcx, "the blocked exchange", |c| {
        view.read_with(c, |v, _| {
            v.entries()
                .iter()
                .any(|e| e.status == 451 && e.rule.is_some())
        })
    });
}

#[gpui::test]
async fn proxy_opens_from_the_app_and_saves_to_a_tab_passes(cx: &mut TestAppContext) {
    let app_under_test = Fixture::start();
    let col = Collection::new();
    let (app, vcx) = open_app(cx, &col.dir);
    vcx.update(|window, a| app.update(a, |v, cx| v.toggle_tool(Tool::Proxy, window, cx)));
    assert_eq!(app.read_with(vcx, |v, _| v.tools.open), Some(Tool::Proxy));
    let proxy = app.read_with(vcx, |v, _| v.tools.proxy.clone());
    let port = free_port();
    proxy.update_in(vcx, |v, w, cx| {
        v.set_port(port, w, cx);
        v.start(cx);
    });
    wait_until(vcx, "the proxy to start", |c| {
        proxy.read_with(c, |v, _| v.running())
    });
    let addr = proxy.read_with(vcx, |v, _| v.addr().unwrap());
    via_proxy(addr, &format!("{}/status/200", app_under_test.url())).unwrap();
    wait_until(vcx, "the exchange", |c| {
        proxy.read_with(c, |v, _| v.entries().iter().any(|e| !e.pending))
    });
    let tabs_before = app.read_with(vcx, |v, _| v.tabs.len());
    proxy.update(vcx, |v, cx| {
        let id = v.entries()[0].id;
        v.select(id, cx);
        v.save_selected(cx);
    });
    vcx.run_until_parked();
    assert_eq!(app.read_with(vcx, |v, _| v.tabs.len()), tabs_before + 1);
    assert_eq!(
        app.read_with(vcx, |v, _| v.tools.open),
        None,
        "the window closes to show the new tab"
    );
}

// ------------------------------------------------------------------ network checks

fn run_checks(
    cx: &mut TestAppContext,
    target: String,
) -> (Entity<NetCheckView>, &mut VisualTestContext) {
    let (view, vcx) = open_view(cx, NetCheckView::new);
    view.update_in(vcx, |v, w, cx| {
        v.set_target(&target, w, cx);
        v.run(cx);
    });
    wait_until(vcx, "the checks to finish", |c| {
        view.read_with(c, |v, _| !v.busy())
    });
    (view, vcx)
}

#[gpui::test]
async fn netcheck_reachable_host_passes(cx: &mut TestAppContext) {
    let app_under_test = Fixture::start();
    let (view, vcx) = run_checks(cx, format!("{}/status/200", app_under_test.url()));
    view.read_with(vcx, |v, _| {
        assert!(
            matches!(v.tcp(), Check::Done(t) if t.open),
            "tcp should be open"
        );
        assert!(
            matches!(v.http(), Check::Done(h) if h.ok && h.status == Some(200)),
            "http should be healthy"
        );
        // A plain-HTTP port does not speak TLS, and an IP needs no DNS.
        assert!(matches!(v.tls(), Check::Failed(_)));
        assert!(matches!(v.dns(), Check::Skipped(_)));
    });
}

#[gpui::test]
async fn netcheck_closed_port_fails_correctly(cx: &mut TestAppContext) {
    let port = free_port();
    let (view, vcx) = run_checks(cx, format!("127.0.0.1:{port}"));
    view.read_with(vcx, |v, _| {
        assert!(
            matches!(v.tcp(), Check::Done(t) if !t.open),
            "nothing listens on the port"
        );
        assert!(matches!(v.http(), Check::Done(h) if !h.ok));
    });
}

#[gpui::test]
async fn netcheck_bad_target_fails_correctly(cx: &mut TestAppContext) {
    let (view, vcx) = open_view(cx, NetCheckView::new);
    view.update_in(vcx, |v, w, cx| {
        v.set_target("host:notaport", w, cx);
        v.run(cx);
    });
    view.read_with(vcx, |v, _| {
        assert!(v.status().unwrap().contains("not a port"));
        assert!(matches!(v.tcp(), Check::Idle));
    });
}

// ------------------------------------------------------------------ capture settings

fn inbox(
    cx: &mut TestAppContext,
) -> (
    Entity<InboxView>,
    &mut VisualTestContext,
    std::path::PathBuf,
) {
    let dir = tempfile::tempdir().unwrap().keep();
    let path = dir.join("capture.toml");
    let p2 = path.clone();
    let (view, vcx) = open_view(cx, move |w, cx| {
        let mut v = InboxView::new(0, w, cx);
        v.set_settings_path(p2);
        v
    });
    (view, vcx, path)
}

#[gpui::test]
async fn inbox_settings_persist_and_apply_passes(cx: &mut TestAppContext) {
    let (view, vcx, path) = inbox(cx);
    let form = CaptureSettings {
        smtp_port: free_port().to_string(),
        http_port: free_port().to_string(),
        fail_rcpt: "^bounce@".into(),
        tempfail_first: "1".into(),
        hook_routes: "/hooks/*=202".into(),
        ..CaptureSettings::default()
    };
    view.update_in(vcx, |v, w, cx| {
        v.set_form(&form, w, cx);
        v.toggle_settings(cx);
        v.save_settings(cx);
    });
    assert_eq!(
        CaptureSettings::load(&path),
        form,
        "the form must be saved to disk"
    );
    view.update(vcx, |v, cx| v.start(cx));
    wait_until(vcx, "the servers to start", |c| {
        view.read_with(c, |v, _| v.running())
    });
    // Send and protocol tabs ask for the script service on the UI thread (no tokio
    // context): that must not panic (beta.1 crash "there is no reactor running").
    let svc = view.read_with(vcx, |v, _| v.service());
    assert!(svc.is_some(), "the capture service while running");
    // The configured webhook answer is live: 202 instead of the default 200.
    let http = form.http_port.clone();
    let r = http_get(&format!("http://127.0.0.1:{http}/hooks/x")).unwrap();
    assert_eq!(r.status, 202);
}

#[gpui::test]
async fn inbox_settings_with_a_bad_pattern_fail_correctly(cx: &mut TestAppContext) {
    let (view, vcx, path) = inbox(cx);
    let form = CaptureSettings {
        fail_rcpt: "(".into(),
        ..CaptureSettings::default()
    };
    view.update_in(vcx, |v, w, cx| {
        v.set_form(&form, w, cx);
        v.start(cx);
    });
    vcx.run_until_parked();
    let (running, status) = view.read_with(vcx, |v, _| {
        (v.running(), v.status_text().map(str::to_owned))
    });
    assert!(!running, "a bad pattern must not start the servers");
    assert!(status.unwrap().contains("invalid pattern"));
    assert!(!path.exists(), "nothing is saved for an invalid form");
}
