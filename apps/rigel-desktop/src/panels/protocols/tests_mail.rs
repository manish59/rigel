//! Window-level tests of the Email (SMTP) screen against the in-process capture server.

use rigel_capture::{CaptureStore, Filter, Payload, SmtpConfig, StoreConfig};
use rigel_model::{KeyValue, MailSpec, Request, RequestKind};

use super::connections::Scope;
use super::mail::MailView;
use super::model::Dir;
use super::tests::{open_view, wait_for};
use crate::exec::runtime;

fn item() -> Request {
    let mut r = Request::of_kind("welcome", RequestKind::Mail);
    r.mail = Some(MailSpec {
        connection: "smtp".into(),
        from: "App <app@{{domain}}>".into(),
        to: vec!["qa@{{domain}}".into(), "ann@{{domain}}".into()],
        cc: vec!["cc@{{domain}}".into()],
        bcc: vec![],
        subject: "Welcome {{name}}".into(),
        body: "<p>hi {{name}}</p>".into(),
        html: true,
        headers: vec![KeyValue::new("X-Run", "{{name}}")],
        attachments: vec!["files/a.txt".into()],
    });
    r
}

fn project(port: u16) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let conn = dir.path().join("connections/messaging");
    std::fs::create_dir_all(&conn).unwrap();
    std::fs::write(
        conn.join("smtp.toml"),
        format!("kind = \"smtp\"\nhost = \"127.0.0.1\"\nport = {port}\nsecurity = \"none\"\n"),
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("files")).unwrap();
    std::fs::write(dir.path().join("files/a.txt"), b"attached").unwrap();
    dir
}

fn scope(root: &std::path::Path, production: bool) -> Scope {
    let mut s = Scope {
        root: Some(root.to_path_buf()),
        env: Some(if production { "production" } else { "dev" }.into()),
        production,
        trusted: true,
        ..Default::default()
    };
    s.scopes
        .environment
        .insert("domain".into(), "example.test".into());
    s.scopes.environment.insert("name".into(), "ada".into());
    s
}

fn serve() -> (
    std::sync::Arc<CaptureStore>,
    rigel_capture::ServerHandle,
    u16,
) {
    let store = CaptureStore::new(StoreConfig::default());
    let h = runtime()
        .block_on(rigel_capture::serve_smtp(
            "127.0.0.1:0".parse().unwrap(),
            store.clone(),
            SmtpConfig::default(),
        ))
        .unwrap();
    let port = h.local_addr.port();
    (store, h, port)
}

#[gpui::test]
fn a_saved_item_round_trips_through_the_screen(cx: &mut gpui::TestAppContext) {
    let (view, vcx) = open_view(cx, |w, cx| MailView::new(0, w, cx));
    let req = item();
    view.update_in(vcx, |v, w, cx| v.load_request(&req, w, cx));
    let back = view.read_with(vcx, |v, cx| v.to_request(&req, cx));
    assert_eq!(back, req);
}

#[gpui::test]
fn send_resolves_variables_and_shows_the_servers_reply(cx: &mut gpui::TestAppContext) {
    let (store, _srv, port) = serve();
    let dir = project(port);
    let (view, vcx) = open_view(cx, |w, cx| MailView::new(0, w, cx));
    let req = item();
    view.update_in(vcx, |v, w, cx| {
        v.set_scope(scope(dir.path(), false), cx);
        v.load_request(&req, w, cx);
        v.send(cx);
    });
    wait_for(vcx, "the server's reply", |c| {
        view.read_with(c, |v, cx| v.sent_pane().read(cx).log().count(Dir::Info) > 0)
    });
    let items = store.list(&Filter::default());
    let Payload::Mail(m) = &items[0].payload else {
        panic!("not mail")
    };
    assert_eq!(m.subject, "Welcome ada");
    assert_eq!(m.from[0].address, "app@example.test");
    assert_eq!(m.to.len(), 2);
    assert!(m.html.as_deref().unwrap().contains("hi ada"));
    assert_eq!(m.attachments[0].data, b"attached");
    assert!(m.headers.iter().any(|(k, v)| k == "X-Run" && v == "ada"));
    let reply = view
        .read_with(vcx, |v, cx| {
            v.sent_pane()
                .read(cx)
                .log()
                .iter()
                .find(|l| l.dir == Dir::Info)
                .map(|l| l.body.to_string())
        })
        .unwrap();
    assert!(
        reply.contains("250") && reply.contains("Message-ID: <"),
        "{reply}"
    );
    assert!(reply.contains("qa@example.test"), "{reply}");
}

#[gpui::test]
fn production_asks_for_the_environment_name_first(cx: &mut gpui::TestAppContext) {
    let (store, _srv, port) = serve();
    let dir = project(port);
    let (view, vcx) = open_view(cx, |w, cx| MailView::new(0, w, cx));
    let req = item();
    view.update_in(vcx, |v, w, cx| {
        v.set_scope(scope(dir.path(), true), cx);
        v.load_request(&req, w, cx);
        v.send(cx);
    });
    vcx.run_until_parked();
    let n = view.read_with(vcx, |v, _| v.notice()).unwrap();
    assert!(n.contains("type production"), "{n}");
    assert!(store.is_empty(), "nothing is sent before the confirmation");
    view.update_in(vcx, |v, w, cx| v.type_confirmation("prod", w, cx));
    vcx.run_until_parked();
    assert!(store.is_empty(), "a wrong name does not confirm");
    view.update_in(vcx, |v, w, cx| v.type_confirmation("production", w, cx));
    wait_for(vcx, "the confirmed send", |_| !store.is_empty());
}

#[gpui::test]
fn missing_variables_and_restricted_workspaces_block_the_send(cx: &mut gpui::TestAppContext) {
    let (view, vcx) = open_view(cx, |w, cx| MailView::new(0, w, cx));
    let req = item();
    let dir = project(1);
    let mut s = scope(dir.path(), false);
    s.scopes.environment.shift_remove("name");
    view.update_in(vcx, |v, w, cx| {
        v.set_scope(s.clone(), cx);
        v.load_request(&req, w, cx);
        v.send(cx);
    });
    let n = view.read_with(vcx, |v, _| v.notice()).unwrap();
    assert!(n.contains("name"), "{n}");
    s.trusted = false;
    view.update(vcx, |v, cx| {
        v.set_scope(s, cx);
        v.send(cx);
    });
    let n = view.read_with(vcx, |v, _| v.notice()).unwrap();
    assert!(n.contains("Restricted"), "{n}");
}
