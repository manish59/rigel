//! The Test services panel driven by clicks: switches save `services/services.toml`,
//! Start brings up mail and the fake identity provider in the Inbox's servers, the
//! `.env` block follows the live ports, a switch while running restarts the set,
//! Stop ends it. Then the Inbox mail detail: HTML / Raw tabs, attachments, run chips.
//! Loopback only.

use std::io::{Read, Write};
use std::net::TcpStream;

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use rigel_capture::services::ServicesConfig;

use super::qa_inbox::smtp_send;
use super::qa_ui::{click, closed_port, visible};
use super::{open_view, wait_until};
use crate::panels::inbox::InboxView;
use crate::panels::services::ServicesView;
use crate::panels::traffic::mock::MockView;

struct Fx {
    view: Entity<ServicesView>,
    inbox: Entity<InboxView>,
    root: std::path::PathBuf,
}

fn panel(cx: &mut TestAppContext) -> (Fx, &mut VisualTestContext) {
    let root = tempfile::tempdir().unwrap().keep();
    std::fs::create_dir_all(root.join("services")).unwrap();
    std::fs::write(
        root.join("services/services.toml"),
        format!(
            "[mail]\nport = {}\n[http]\nport = {}\n[oidc]\nport = {}\n",
            closed_port(),
            closed_port(),
            closed_port()
        ),
    )
    .unwrap();
    let cfg_path = root.join("capture.toml");
    let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<InboxView>>>> = Default::default();
    let s2 = slot.clone();
    let r2 = root.clone();
    let (view, vcx) = open_view(cx, move |w, cx| {
        let inbox = cx.new(|cx| {
            let mut v = InboxView::new(0, w, cx);
            v.set_settings_path(cfg_path);
            v
        });
        *s2.borrow_mut() = Some(inbox.clone());
        let mock = cx.new(|cx| MockView::new(0, w, cx));
        let mut v = ServicesView::new(inbox, mock, w, cx);
        v.set_project(Some(r2), None, "qa-services".into(), w, cx);
        v
    });
    let inbox = slot.borrow().clone().unwrap();
    (Fx { view, inbox, root }, vcx)
}

fn get(addr: std::net::SocketAddr, path: &str) -> String {
    let mut s = TcpStream::connect(addr).unwrap();
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    out
}

#[gpui::test]
async fn qa_services_switches_start_env_block_restart_stop(cx: &mut TestAppContext) {
    let (fx, vcx) = panel(cx);
    visible(vcx, "svc-switch-mail");
    // OIDC starts off; turning it on saves the project file.
    click(vcx, "svc-switch-oidc");
    assert!(ServicesConfig::load(&fx.root).unwrap().oidc.enabled);

    click(vcx, "svc-start");
    wait_until(vcx, "mail and the identity provider", |c| {
        let (smtp, _, oidc) = fx.inbox.read_with(c, |i, _| i.addrs());
        smtp.is_some() && oidc.is_some()
    });
    let (smtp, http, oidc) = fx.inbox.read_with(vcx, |i, _| i.addrs());
    let (smtp, oidc) = (smtp.unwrap(), oidc.unwrap());
    assert!(http.is_some(), "SMS and webhooks are on by default");

    let block = fx.view.read_with(vcx, |v, cx| v.env_block(cx));
    assert!(
        block.contains(&format!("SMTP_PORT={}", smtp.port())),
        "{block}"
    );
    let issuer = format!("http://{oidc}/google");
    assert!(block.contains(&format!("OIDC_ISSUER={issuer}")), "{block}");
    assert!(block.contains("OIDC_CLIENT_ID=rigel-dev-client"), "{block}");
    let disc = get(oidc, "/google/.well-known/openid-configuration");
    assert!(disc.contains(&format!("\"issuer\":\"{issuer}\"")), "{disc}");
    // The key is the project's, kept in the per-user config.
    assert!(
        crate::panels::services::model::key_file("qa-services").is_file(),
        "signing key in the config folder"
    );

    click(vcx, "svc-copy-env");
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()),
        Some(block.clone())
    );

    // A switch while running restarts the set without mail.
    click(vcx, "svc-switch-mail");
    wait_until(vcx, "the restart without mail", |c| {
        let (smtp, _, oidc) = fx.inbox.read_with(c, |i, _| i.addrs());
        smtp.is_none() && oidc.is_some()
    });
    let block = fx.view.read_with(vcx, |v, cx| v.env_block(cx));
    assert!(!block.contains("SMTP_HOST"), "{block}");

    click(vcx, "svc-stop");
    wait_until(vcx, "everything stopped", |c| {
        !fx.inbox.read_with(c, |i, _| i.running())
    });
}

#[gpui::test]
async fn qa_inbox_mail_tabs_attachments_and_runs(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap().keep();
    let (inbox, vcx) = open_view(cx, move |w, cx| {
        let mut v = InboxView::new(0, w, cx);
        v.set_settings_path(dir.join("capture.toml"));
        v
    });
    inbox.update(vcx, |i, cx| {
        i.start_with(
            rigel_capture::CaptureOptions {
                smtp: Some("127.0.0.1:0".parse().unwrap()),
                http: None,
                ..Default::default()
            },
            cx,
        )
    });
    wait_until(vcx, "mail up", |c| {
        inbox.read_with(c, |i, _| i.addrs().0.is_some())
    });
    let smtp = inbox.read_with(vcx, |i, _| i.addrs().0.unwrap());
    let mail = "From: App <app@example.test>\r\nTo: run-r7+a@example.test\r\nSubject: Invoice\r\n\
                MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
                --b\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
                <p>Pay <b>now</b></p><script>steal()</script><img src=\"https://t.test/x.gif\">\r\n\
                --b\r\nContent-Type: application/pdf; name=\"inv.pdf\"\r\n\
                Content-Disposition: attachment; filename=\"inv.pdf\"\r\n\
                Content-Transfer-Encoding: base64\r\n\r\nSGVsbG8=\r\n--b--";
    assert_eq!(smtp_send(smtp.port(), "run-r7+a@example.test", mail), 250);
    smtp_send(
        smtp.port(),
        "plain@example.test",
        "Subject: other\r\n\r\nhi",
    );
    wait_until(vcx, "two mails", |c| {
        inbox.read_with(c, |i, _| i.e2e_rows()) == 2
    });

    // Per-run inbox: the run chip shows only run r7's mail.
    click(vcx, "inbox-run-1");
    assert_eq!(inbox.read_with(vcx, |i, _| i.e2e_rows()), 1);
    click(vcx, "inbox-row-0");
    visible(vcx, "inbox-att-save-0");
    click(vcx, "inbox-tab-1");
    visible(vcx, "inbox-preview");
    visible(vcx, "inbox-remote");
    click(vcx, "inbox-tab-2");
    visible(vcx, "inbox-mail-body");
    click(vcx, "inbox-run-0");
    assert_eq!(inbox.read_with(vcx, |i, _| i.e2e_rows()), 2);
    inbox.update(vcx, |i, cx| i.stop(cx));
}
